//! Scales a capture texture on the GPU and reads back only the small result.
//!
//! The draw is recorded on the capture context before the program fence is signaled, so the
//! renderer never samples the texture while this pass still reads it. The readback itself waits
//! for nothing: if the previous small copy is not finished, the new frame is skipped.

use std::time::Instant;

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_BIND_RENDER_TARGET, D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_READ,
    D3D11_FENCE_FLAG_NONE, D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_QUERY_DATA_TIMESTAMP_DISJOINT, D3D11_QUERY_DESC, D3D11_QUERY_TIMESTAMP, D3D11_QUERY_TIMESTAMP_DISJOINT,
    D3D11_SAMPLER_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    D3D11_VIEWPORT, ID3D11Device, ID3D11Device5, ID3D11DeviceContext, ID3D11DeviceContext4, ID3D11Fence,
    ID3D11PixelShader, ID3D11Query, ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::core::{Interface, PCSTR, s};

use crate::clock::MediaClock;
use crate::preview::{PreviewPace, PreviewPath, PreviewPicture, preview_size};

const SCALE_SHADER: &str = r"
struct VsOut { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
VsOut vs_main(uint id : SV_VertexID) {
    float2 corner = float2(float((id << 1) & 2), float(id & 2));
    VsOut output;
    output.pos = float4(corner * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    // The triangle reaches uv 2 outside the viewport, so uv is exactly 0..1 across the picture.
    // `corner * 0.5` here showed only the top-left quarter of the screen.
    output.uv = corner;
    return output;
}
Texture2D picture : register(t0);
SamplerState picture_sampler : register(s0);
float4 ps_main(VsOut input) : SV_Target {
    // Four bilinear taps spread over the source footprint of this pixel: a 4x4 texel box at a
    // quarter of the size, so text does not shimmer the way one tap per pixel does.
    float2 step = float2(ddx(input.uv.x), ddy(input.uv.y)) * 0.25;
    float4 sum = picture.Sample(picture_sampler, input.uv + float2(-step.x, -step.y));
    sum += picture.Sample(picture_sampler, input.uv + float2(step.x, -step.y));
    sum += picture.Sample(picture_sampler, input.uv + float2(-step.x, step.y));
    sum += picture.Sample(picture_sampler, input.uv + float2(step.x, step.y));
    return float4((sum * 0.25).rgb, 1.0);
}
";

struct Targets {
    width: u32,
    height: u32,
    color: ID3D11Texture2D,
    view: ID3D11RenderTargetView,
    staging: ID3D11Texture2D,
}

struct Flight {
    fence_value: u64,
    seq: u64,
    captured_ns: u64,
    width: u32,
    height: u32,
    staging: ID3D11Texture2D,
    /// Held until this flight is dropped, so the GPU can finish sampling the capture texture.
    #[expect(dead_code)]
    source_view: ID3D11ShaderResourceView,
    disjoint: ID3D11Query,
    started: ID3D11Query,
    finished: ID3D11Query,
}

/// One session's preview resizer. It keeps a single small target: a second resize waits.
pub(crate) struct PreviewGpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext4,
    vertex: ID3D11VertexShader,
    pixel: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    fence: ID3D11Fence,
    fence_value: u64,
    targets: Option<Targets>,
    flight: Option<Flight>,
    pace: PreviewPace,
}

/// One resize the capture thread asks for.
pub(crate) struct PreviewJob<'a> {
    /// Texture capture just copied into. Sampled, not read back.
    pub source: &'a ID3D11Texture2D,
    /// Width of `source`.
    pub source_width: u32,
    /// Height of `source`.
    pub source_height: u32,
    /// Widest picture a client asked for.
    pub max_width: u32,
    /// Fastest rate a client asked for.
    pub fps: u32,
    /// Capture sequence this picture belongs to.
    pub seq: u64,
    /// Capture time on the media clock.
    pub captured_ns: u64,
    /// When the capture thread is making the decision.
    pub now: Instant,
}

/// What one attempt did. A picture is the previous resize, already finished on the GPU.
pub(crate) struct PreviewOutcome {
    /// The small picture, when a readback was ready.
    pub picture: Option<PreviewPicture>,
    /// The new resize was not started, because the previous readback is still running.
    pub skipped: bool,
}

impl PreviewGpu {
    pub(crate) fn new(device: &ID3D11Device, context: &ID3D11DeviceContext) -> windows::core::Result<Self> {
        let vertex = shader(SCALE_SHADER, s!("vs_main"), s!("vs_5_0"))?;
        let pixel = shader(SCALE_SHADER, s!("ps_main"), s!("ps_5_0"))?;
        let mut vertex_shader = None;
        let mut pixel_shader = None;
        // SAFETY: the bytecode is a compiled shader and the output pointers are valid.
        unsafe {
            device.CreateVertexShader(&vertex, None, Some(&raw mut vertex_shader))?;
            device.CreatePixelShader(&pixel, None, Some(&raw mut pixel_shader))?;
        }
        let sampler_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MipLOADBias: 0.0,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            BorderColor: [0.0; 4],
            MinLOAD: 0.0,
            MaxLOAD: f32::MAX,
        };
        let mut sampler = None;
        // SAFETY: `sampler_desc` is a full description and `sampler` is valid for writes.
        unsafe { device.CreateSamplerState(&raw const sampler_desc, Some(&raw mut sampler))? };
        let device5: ID3D11Device5 = device.cast()?;
        let mut fence = None;
        // SAFETY: `fence` is valid for writes.
        unsafe { device5.CreateFence(0, D3D11_FENCE_FLAG_NONE, &raw mut fence)? };
        Ok(Self {
            device: device.clone(),
            context: context.cast()?,
            vertex: vertex_shader.ok_or_else(windows::core::Error::empty)?,
            pixel: pixel_shader.ok_or_else(windows::core::Error::empty)?,
            sampler: sampler.ok_or_else(windows::core::Error::empty)?,
            fence: fence.ok_or_else(windows::core::Error::empty)?,
            fence_value: 0,
            targets: None,
            flight: None,
            pace: PreviewPace::new(),
        })
    }

    /// Collects a finished picture and, when it is time and the slot is free, records the next resize.
    pub(crate) fn pump(&mut self, job: &PreviewJob<'_>) -> windows::core::Result<PreviewOutcome> {
        let picture = self.collect()?;
        if self.flight.is_some() {
            // The slot is busy. Do not take a pace slot: the next frame may still make this one.
            let skipped = self.pace.due(job.now, job.fps);
            return Ok(PreviewOutcome { picture, skipped });
        }
        if !self.pace.take(job.now, job.fps) {
            return Ok(PreviewOutcome {
                picture,
                skipped: false,
            });
        }
        self.submit(job)?;
        Ok(PreviewOutcome {
            picture,
            skipped: false,
        })
    }

    /// Reads a finished resize without starting another. Used when the last client has gone.
    pub(crate) fn take_ready(&mut self) -> windows::core::Result<Option<PreviewPicture>> {
        self.collect()
    }

    fn collect(&mut self) -> windows::core::Result<Option<PreviewPicture>> {
        let Some(flight) = self.flight.as_ref() else {
            return Ok(None);
        };
        // SAFETY: the fence belongs to this device.
        let completed = unsafe { self.fence.GetCompletedValue() };
        if completed < flight.fence_value {
            return Ok(None);
        }
        let Some(flight) = self.flight.take() else {
            return Ok(None);
        };
        let gpu_resize_ns = gpu_elapsed(&self.context, &flight);
        let started = Instant::now();
        let rgba = map_rgba(&self.context, &flight.staging, flight.width, flight.height)?;
        let readback_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        Ok(Some(PreviewPicture {
            seq: flight.seq,
            captured_ns: flight.captured_ns,
            ready_ns: MediaClock::now_ns(),
            width: flight.width,
            height: flight.height,
            rgba,
            gpu_resize_ns,
            readback_ns,
            path: PreviewPath::Gpu,
        }))
    }

    fn submit(&mut self, job: &PreviewJob<'_>) -> windows::core::Result<()> {
        let (width, height) = preview_size(job.source_width, job.source_height, job.max_width);
        self.ensure_targets(width, height)?;
        let Some(targets) = self.targets.as_ref() else {
            return Err(windows::core::Error::empty());
        };
        let mut source_view = None;
        // SAFETY: `source` is a 2D texture on this device. The default view matches its format.
        unsafe {
            self.device
                .CreateShaderResourceView(job.source, None, Some(&raw mut source_view))?;
        }
        let source_view = source_view.ok_or_else(windows::core::Error::empty)?;
        let (disjoint, started, finished) = queries(&self.device)?;
        #[expect(clippy::cast_precision_loss, reason = "preview sizes stay far below 2^24")]
        let (view_width, view_height) = (width as f32, height as f32);
        let viewport = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: view_width,
            Height: view_height,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        // SAFETY: every object is on this device, and the immediate context is used only under
        // the capture lock. The draw is ordered before the fences below.
        unsafe {
            self.context.Begin(&disjoint);
            self.context.End(&started);
            self.context
                .OMSetRenderTargets(Some(&[Some(targets.view.clone())]), None);
            self.context.RSSetViewports(Some(&[viewport]));
            self.context.IASetInputLayout(None);
            self.context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.VSSetShader(&self.vertex, None);
            self.context.PSSetShader(&self.pixel, None);
            self.context.PSSetShaderResources(0, Some(&[Some(source_view.clone())]));
            self.context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.context.Draw(3, 0);
            self.context.PSSetShaderResources(0, Some(&[None]));
            self.context.End(&finished);
            self.context.End(&disjoint);
            self.context.CopyResource(&targets.staging, &targets.color);
            self.fence_value += 1;
            self.context.Signal(&self.fence, self.fence_value)?;
        }
        self.flight = Some(Flight {
            fence_value: self.fence_value,
            seq: job.seq,
            captured_ns: job.captured_ns,
            width,
            height,
            staging: targets.staging.clone(),
            source_view,
            disjoint,
            started,
            finished,
        });
        Ok(())
    }

    fn ensure_targets(&mut self, width: u32, height: u32) -> windows::core::Result<()> {
        if self
            .targets
            .as_ref()
            .is_some_and(|targets| targets.width == width && targets.height == height)
        {
            return Ok(());
        }
        let color = texture(
            &self.device,
            width,
            height,
            D3D11_USAGE_DEFAULT,
            D3D11_BIND_RENDER_TARGET.0 as u32,
            0,
        )?;
        let mut view = None;
        // SAFETY: `color` is a render-target texture and `view` is valid for writes.
        unsafe { self.device.CreateRenderTargetView(&color, None, Some(&raw mut view))? };
        let staging = texture(
            &self.device,
            width,
            height,
            D3D11_USAGE_STAGING,
            0,
            D3D11_CPU_ACCESS_READ.0 as u32,
        )?;
        self.targets = Some(Targets {
            width,
            height,
            color,
            view: view.ok_or_else(windows::core::Error::empty)?,
            staging,
        });
        Ok(())
    }
}

fn shader(source: &str, entry: PCSTR, target: PCSTR) -> windows::core::Result<Vec<u8>> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: `source` is valid for the call, and both blobs are valid for writes.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            None,
            None,
            None::<&windows::Win32::Graphics::Direct3D::ID3DInclude>,
            entry,
            target,
            0,
            0,
            &raw mut code,
            Some(&raw mut errors),
        )
    };
    if let Err(error) = compiled {
        let message = errors
            .as_ref()
            .map(|blob| {
                // SAFETY: a compiler error blob stays alive for this read.
                let bytes =
                    unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
                String::from_utf8_lossy(bytes).into_owned()
            })
            .unwrap_or_default();
        tracing::warn!(%error, message, "preview shader failed to compile");
        return Err(error);
    }
    let blob = code.ok_or_else(windows::core::Error::empty)?;
    // SAFETY: the blob stays alive while the bytes are copied.
    let bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
    Ok(bytes.to_vec())
}

fn queries(device: &ID3D11Device) -> windows::core::Result<(ID3D11Query, ID3D11Query, ID3D11Query)> {
    Ok((
        query(device, D3D11_QUERY_TIMESTAMP_DISJOINT)?,
        query(device, D3D11_QUERY_TIMESTAMP)?,
        query(device, D3D11_QUERY_TIMESTAMP)?,
    ))
}

fn query(
    device: &ID3D11Device,
    kind: windows::Win32::Graphics::Direct3D11::D3D11_QUERY,
) -> windows::core::Result<ID3D11Query> {
    let desc = D3D11_QUERY_DESC {
        Query: kind,
        MiscFlags: 0,
    };
    let mut created = None;
    // SAFETY: `desc` is a full description and `created` is valid for writes.
    unsafe { device.CreateQuery(&raw const desc, Some(&raw mut created))? };
    created.ok_or_else(windows::core::Error::empty)
}

fn texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    usage: windows::Win32::Graphics::Direct3D11::D3D11_USAGE,
    bind: u32,
    cpu: u32,
) -> windows::core::Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    };
    let mut texture = None;
    // SAFETY: `desc` is a full description and `texture` is valid for writes.
    unsafe { device.CreateTexture2D(&raw const desc, None, Some(&raw mut texture))? };
    texture.ok_or_else(windows::core::Error::empty)
}

fn gpu_elapsed(context: &ID3D11DeviceContext4, flight: &Flight) -> u64 {
    let mut disjoint = D3D11_QUERY_DATA_TIMESTAMP_DISJOINT::default();
    let flags = u32::try_from(D3D11_ASYNC_GETDATA_DONOTFLUSH.0).unwrap_or(1);
    let size = u32::try_from(std::mem::size_of_val(&disjoint)).unwrap_or(0);
    // SAFETY: `disjoint` is the right size for this query, and the query has been ended.
    let disjoint_ready = unsafe {
        context.GetData(
            &flight.disjoint,
            Some(std::ptr::from_mut(&mut disjoint).cast()),
            size,
            flags,
        )
    };
    if disjoint_ready.is_err() || disjoint.Frequency == 0 || disjoint.Disjoint.as_bool() {
        return 0;
    }
    let Some(started) = timestamp(context, &flight.started, flags) else {
        return 0;
    };
    let Some(finished) = timestamp(context, &flight.finished, flags) else {
        return 0;
    };
    finished.saturating_sub(started).saturating_mul(1_000_000_000) / disjoint.Frequency
}

fn timestamp(context: &ID3D11DeviceContext4, query: &ID3D11Query, flags: u32) -> Option<u64> {
    let mut ticks = 0_u64;
    // SAFETY: `ticks` is the right size for a timestamp query.
    let ready = unsafe {
        context.GetData(
            query,
            Some(std::ptr::from_mut(&mut ticks).cast()),
            u32::try_from(std::mem::size_of::<u64>()).unwrap_or(8),
            flags,
        )
    };
    ready.is_ok().then_some(ticks)
}

fn map_rgba(
    context: &ID3D11DeviceContext4,
    staging: &ID3D11Texture2D,
    width: u32,
    height: u32,
) -> windows::core::Result<Vec<u8>> {
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: `staging` was created for CPU reads. The context is used under the capture lock.
    unsafe { context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped))? };
    let stride = mapped.RowPitch as usize;
    let rows = height as usize;
    let columns = width as usize;
    // SAFETY: a mapped staging texture exposes `RowPitch * Height` readable bytes.
    let bytes = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), stride * rows) };
    let mut rgba = Vec::with_capacity(columns * rows * 4);
    for row in 0..rows {
        let line = &bytes[row * stride..row * stride + columns * 4];
        for pixel in line.as_chunks::<4>().0 {
            rgba.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
        }
    }
    // SAFETY: pairs the `Map` above.
    unsafe { context.Unmap(staging, 0) };
    Ok(rgba)
}
