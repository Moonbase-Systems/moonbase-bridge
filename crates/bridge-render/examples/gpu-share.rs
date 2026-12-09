//! Proof of concept for the GPU capture path (stage 8, D2): a texture written by Direct3D 11 is
//! shared with Direct3D 12 and read by wgpu, with a fence between the two.
//!
//! The source of frames is synthetic: every frame clears a texture to a color that depends on
//! its number, copies it into one of two shared textures, and signals a shared fence. wgpu waits
//! for that fence on its own queue, copies the center pixel back, and the example compares it
//! with the color of the frame. A wrong fence shows as a stale or torn pixel.
//!
//! `just gpu-share-win [seconds] [4k|1080]` runs it on Windows. The pass criteria are in
//! `docs/stage-8-devices.md` (D2).

#![allow(
    clippy::pedantic,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::undocumented_unsafe_blocks,
    unsafe_code
)]

#[cfg(not(windows))]
fn main() {
    eprintln!("gpu-share runs on Windows only");
}

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    imp::run()
}

#[cfg(windows)]
mod imp {
    use std::error::Error;
    use std::time::{Duration, Instant};

    use wgpu::hal::api::Dx12;
    use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE, HMODULE};
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_1};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_FENCE_FLAG_SHARED, D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device, ID3D11Device5, ID3D11DeviceContext,
        ID3D11DeviceContext4, ID3D11Fence, ID3D11RenderTargetView, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Direct3D12::{ID3D12Fence, ID3D12Resource};
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, DXGI_SHARED_RESOURCE_READ,
        DXGI_SHARED_RESOURCE_WRITE, IDXGIAdapter3, IDXGIFactory4, IDXGIResource1,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, GetProcessHandleCount, WaitForSingleObject,
    };
    use windows::core::Interface;

    type Result<T> = std::result::Result<T, Box<dyn Error>>;

    /// Color of frame `n`: all three channels move, so a stale frame is never close.
    fn color(n: u64) -> [u8; 4] {
        [(n * 7 % 251) as u8, (n * 13 % 241) as u8, (n * 29 % 239) as u8, 255]
    }

    /// The two shared textures of one size, as D3D11 and as wgpu see them.
    struct Pair {
        d3d11: [ID3D11Texture2D; 2],
        wgpu: [wgpu::Texture; 2],
        width: u32,
        height: u32,
    }

    struct Share {
        device11: ID3D11Device5,
        context11: ID3D11DeviceContext4,
        fence11: ID3D11Fence,
        fence12: ID3D12Fence,
        source: ID3D11Texture2D,
        source_view: ID3D11RenderTargetView,
        wgpu_device: wgpu::Device,
        wgpu_queue: wgpu::Queue,
        adapter3: IDXGIAdapter3,
        pair: Pair,
        value: u64,
        readback: wgpu::Buffer,
    }

    fn texture_desc(width: u32, height: u32, bind: u32, misc: u32) -> D3D11_TEXTURE2D_DESC {
        D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind,
            CPUAccessFlags: 0,
            MiscFlags: misc,
        }
    }

    pub(super) fn run() -> Result<()> {
        let mut args = std::env::args().skip(1);
        let seconds: u64 = args.next().and_then(|value| value.parse().ok()).unwrap_or(20);
        let (width, height) = match args.next().as_deref() {
            Some("1080") => (1920, 1080),
            _ => (3840, 2160),
        };
        println!("sharing {width}x{height} for {seconds} s at 60 frames per second");

        // wgpu on Direct3D 12, with the debug layer when the machine has it.
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::DX12;
        descriptor.flags = wgpu::InstanceFlags::debugging();
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..wgpu::RequestAdapterOptions::default()
        }))?;
        println!("adapter: {}", adapter.get_info().name);
        let (wgpu_device, wgpu_queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
        let adapter3: IDXGIAdapter3 = unsafe { adapter.as_hal::<Dx12>() }
            .ok_or("not a Direct3D 12 adapter")?
            .as_raw()
            .clone();
        let luid = unsafe { adapter3.GetDesc()? }.AdapterLuid;

        // Direct3D 11 on the same adapter, by LUID.
        let factory: IDXGIFactory4 = unsafe { CreateDXGIFactory1()? };
        let dxgi_adapter: windows::Win32::Graphics::Dxgi::IDXGIAdapter = unsafe { factory.EnumAdapterByLuid(luid)? };
        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(
                &dxgi_adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1]),
                D3D11_SDK_VERSION,
                Some(&raw mut device),
                None,
                Some(&raw mut context),
            )?;
        }
        let device11: ID3D11Device = device.ok_or("no D3D11 device")?;
        let _context: ID3D11DeviceContext = context.ok_or("no D3D11 context")?;
        let device5: ID3D11Device5 = device11.cast()?;
        let context4: ID3D11DeviceContext4 = unsafe { device5.GetImmediateContext3()? }.cast()?;

        // A fence both APIs can see.
        let fence11: ID3D11Fence = {
            let mut fence = None;
            unsafe { device5.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &raw mut fence)? };
            fence.ok_or("no D3D11 fence")?
        };
        let fence_handle = unsafe { fence11.CreateSharedHandle(None, GENERIC_ALL.0, None)? };
        let raw12 = unsafe { wgpu_device.as_hal::<Dx12>() }
            .ok_or("no D3D12 device")?
            .raw_device()
            .clone();
        let mut fence12: Option<ID3D12Fence> = None;
        unsafe { raw12.OpenSharedHandle(fence_handle, &raw mut fence12)? };
        unsafe { CloseHandle(fence_handle)? };
        let fence12 = fence12.ok_or("no D3D12 fence")?;

        // The frame source: one texture cleared to the color of each frame.
        let mut source = None;
        unsafe {
            device5.CreateTexture2D(
                &texture_desc(width, height, D3D11_BIND_RENDER_TARGET.0 as u32, 0),
                None,
                Some(&raw mut source),
            )?;
        }
        let source = source.ok_or("no source texture")?;
        let mut source_view = None;
        unsafe { device5.CreateRenderTargetView(&source, None, Some(&raw mut source_view))? };
        let source_view = source_view.ok_or("no render target view")?;

        let readback = wgpu_device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: 256,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let pair = make_pair(&device5, &raw12, &wgpu_device, width, height)?;
        let mut share = Share {
            device11: device5,
            context11: context4,
            fence11,
            fence12,
            source,
            source_view,
            wgpu_device,
            wgpu_queue,
            adapter3,
            pair,
            value: 0,
            readback,
        };

        // Warm up, then take the baselines.
        for n in 0..120 {
            share.frame(n)?;
        }
        let (handles_before, memory_before) = (handle_count(), video_memory(&share.adapter3));
        println!(
            "baseline: {handles_before} handles, {} MiB video memory",
            memory_before >> 20
        );

        let started = Instant::now();
        let (mut frames, mut wrong) = (120_u64, 0_u64);
        let mut copy_ms = Vec::new();
        let frame_time = Duration::from_micros(16_667);
        while started.elapsed() < Duration::from_secs(seconds) {
            let tick = Instant::now();
            let ms = share.frame(frames)?;
            if let Some(ms) = ms.0 {
                wrong += u64::from(!ms);
            }
            copy_ms.push(ms.1);
            frames += 1;
            if frames % 600 == 0 {
                println!(
                    "{frames} frames, {wrong} wrong, {} handles, {} MiB",
                    handle_count(),
                    video_memory(&share.adapter3) >> 20
                );
            }
            if let Some(rest) = frame_time.checked_sub(tick.elapsed()) {
                std::thread::sleep(rest);
            }
        }

        // A resize: new textures, old ones dropped, as a display mode change would do.
        let before_resize = frames;
        for step in 0..3_u32 {
            let (w, h) = if step % 2 == 0 { (1280, 720) } else { (width, height) };
            share.pair = make_pair(&share.device11, &raw12, &share.wgpu_device, w, h)?;
            share.source = {
                let mut texture = None;
                unsafe {
                    share.device11.CreateTexture2D(
                        &texture_desc(w, h, D3D11_BIND_RENDER_TARGET.0 as u32, 0),
                        None,
                        Some(&raw mut texture),
                    )?;
                }
                texture.ok_or("no source texture")?
            };
            let mut view = None;
            unsafe {
                share
                    .device11
                    .CreateRenderTargetView(&share.source, None, Some(&raw mut view))?
            };
            share.source_view = view.ok_or("no render target view")?;
            for _ in 0..30 {
                let result = share.frame(frames)?;
                wrong += u64::from(result.0 == Some(false));
                frames += 1;
            }
        }
        println!("resizes done after {before_resize} frames");

        copy_ms.sort_by(f64::total_cmp);
        let at = |fraction: f64| copy_ms[((copy_ms.len() - 1) as f64 * fraction) as usize];
        let (handles_after, memory_after) = (handle_count(), video_memory(&share.adapter3));
        println!("frames: {frames}, wrong pixels: {wrong}");
        println!(
            "D3D11 copy and signal until the fence completes: median {:.2} ms, p99 {:.2} ms, max {:.2} ms",
            at(0.5),
            at(0.99),
            at(1.0)
        );
        println!("handles: {handles_before} -> {handles_after}");
        println!(
            "video memory: {} MiB -> {} MiB",
            memory_before >> 20,
            memory_after >> 20
        );
        let handle_ok = handles_after <= handles_before + 8;
        let memory_ok = memory_after <= memory_before + (64 << 20);
        let pass = wrong == 0 && handle_ok && memory_ok;
        println!(
            "RESULT: {}",
            if pass {
                "PASS (copy time is for you to judge against 1 ms)"
            } else {
                "FAIL"
            }
        );
        Ok(())
    }

    fn handle_count() -> u32 {
        let mut count = 0_u32;
        unsafe {
            let _ = GetProcessHandleCount(GetCurrentProcess(), &raw mut count);
        }
        count
    }

    fn video_memory(adapter: &IDXGIAdapter3) -> u64 {
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        unsafe {
            let _ = adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &raw mut info);
        }
        info.CurrentUsage
    }

    /// Two shared textures: created by D3D11, opened by D3D12, wrapped for wgpu.
    fn make_pair(
        device11: &ID3D11Device5,
        device12: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
        wgpu_device: &wgpu::Device,
        width: u32,
        height: u32,
    ) -> Result<Pair> {
        let make = || -> Result<(ID3D11Texture2D, wgpu::Texture)> {
            let misc = (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32;
            let mut texture = None;
            unsafe {
                device11.CreateTexture2D(
                    &texture_desc(width, height, D3D11_BIND_SHADER_RESOURCE.0 as u32, misc),
                    None,
                    Some(&raw mut texture),
                )?;
            }
            let texture: ID3D11Texture2D = texture.ok_or("no shared texture")?;
            let resource: IDXGIResource1 = texture.cast()?;
            let handle: HANDLE = unsafe {
                resource.CreateSharedHandle(None, DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0, None)?
            };
            let mut opened: Option<ID3D12Resource> = None;
            let result = unsafe { device12.OpenSharedHandle(handle, &raw mut opened) };
            unsafe { CloseHandle(handle)? };
            result?;
            let opened = opened.ok_or("no D3D12 resource")?;
            let size = wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            };
            let hal = unsafe {
                wgpu::hal::dx12::Device::texture_from_raw(
                    opened,
                    wgpu::TextureFormat::Bgra8Unorm,
                    wgpu::TextureDimension::D2,
                    size,
                    1,
                    1,
                )
            };
            let wgpu_texture = unsafe {
                wgpu_device.create_texture_from_hal::<Dx12>(
                    hal,
                    &wgpu::TextureDescriptor {
                        label: Some("shared"),
                        size,
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Bgra8Unorm,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
                        view_formats: &[],
                    },
                    // Direct3D 12's common state is the same as PRESENT.
                    wgpu::TextureUses::PRESENT,
                )
            };
            Ok((texture, wgpu_texture))
        };
        let (a11, a_wgpu) = make()?;
        let (b11, b_wgpu) = make()?;
        Ok(Pair {
            d3d11: [a11, b11],
            wgpu: [a_wgpu, b_wgpu],
            width,
            height,
        })
    }

    impl Share {
        /// One frame. Returns whether the center pixel matched (`None` when it was not checked)
        /// and the milliseconds the D3D11 side needed until its fence completed.
        fn frame(&mut self, n: u64) -> Result<(Option<bool>, f64)> {
            let [b, g, r, a] = color(n);
            let clear = [
                f32::from(r) / 255.0,
                f32::from(g) / 255.0,
                f32::from(b) / 255.0,
                f32::from(a) / 255.0,
            ];
            let target = usize::try_from(n % 2)?;
            self.value += 1;
            let started = Instant::now();
            unsafe {
                self.context11.ClearRenderTargetView(&self.source_view, &clear);
                self.context11.CopyResource(&self.pair.d3d11[target], &self.source);
                self.context11.Signal(&self.fence11, self.value)?;
            }
            // Time until the GPU finished: an upper bound of the copy.
            let event = unsafe { CreateEventW(None, false, false, None)? };
            unsafe { self.fence11.SetEventOnCompletion(self.value, event)? };
            // Wait on the CPU only to measure; the wgpu side waits on the GPU.
            unsafe { WaitForSingleObject(event, 1000) };
            let copy_ms = started.elapsed().as_secs_f64() * 1000.0;
            unsafe { CloseHandle(event)? };

            // wgpu's queue waits for the fence before it runs the copy below.
            unsafe {
                self.wgpu_queue
                    .as_hal::<Dx12>()
                    .ok_or("no D3D12 queue")?
                    .as_raw()
                    .Wait(&self.fence12, self.value)?;
            }
            let mut encoder = self
                .wgpu_device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &self.pair.wgpu[target],
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: self.pair.width / 2,
                        y: self.pair.height / 2,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &self.readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(256),
                        rows_per_image: Some(1),
                    },
                },
                wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
            );
            self.wgpu_queue.submit([encoder.finish()]);
            let slice = self.readback.slice(..4);
            let (sender, receiver) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.send(result);
            });
            self.wgpu_device.poll(wgpu::PollType::wait_indefinitely())?;
            receiver.recv()??;
            let pixel = {
                let view = slice.get_mapped_range()?;
                [view[0], view[1], view[2], view[3]]
            };
            self.readback.unmap();
            let matches = pixel == [b, g, r, a];
            if !matches {
                eprintln!("frame {n}: pixel {pixel:?}, wanted {:?}", [b, g, r, a]);
            }
            Ok((Some(matches), copy_ms))
        }
    }
}
