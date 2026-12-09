//! Cost of the memory path at one frame size: Direct3D 11 copies a texture to a staging texture,
//! the CPU maps and copies it, and wgpu uploads it. The numbers are per frame; at 30 frames per
//! second a frame has 33 ms.
//!
//! `just readback-win [width] [height]` runs it on Windows.

#![allow(
    clippy::pedantic,
    clippy::unwrap_used,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::undocumented_unsafe_blocks,
    unsafe_code
)]

#[cfg(not(windows))]
fn main() {
    eprintln!("readback runs on Windows only");
}

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::time::Instant;

    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
        D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11CreateDevice,
        ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

    let width: u32 = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(3840);
    let height: u32 = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(2160);
    let frames = 300;

    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&raw mut device),
            None,
            Some(&raw mut context),
        )?;
    }
    let (device, context) = (device.unwrap(), context.unwrap());
    let mut desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        ..Default::default()
    };
    let mut source: Option<ID3D11Texture2D> = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&raw mut source))? };
    desc.Usage = D3D11_USAGE_STAGING;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    let mut staging: Option<ID3D11Texture2D> = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&raw mut staging))? };
    let (source, staging) = (source.unwrap(), staging.unwrap());

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))?;
    println!("adapter: {}", adapter.get_info().name);
    let (wgpu_device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
    let texture = wgpu_device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });

    let mut bytes = vec![0_u8; (width * height * 4) as usize];
    let (mut copy, mut map, mut upload) = (Vec::new(), Vec::new(), Vec::new());
    for _ in 0..frames {
        let begin = Instant::now();
        unsafe { context.CopyResource(&staging, &source) };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped))? };
        copy.push(begin.elapsed().as_secs_f64() * 1000.0);
        let begin = Instant::now();
        let row = (width * 4) as usize;
        for y in 0..height as usize {
            let line = unsafe {
                std::slice::from_raw_parts((mapped.pData as *const u8).add(y * mapped.RowPitch as usize), row)
            };
            bytes[y * row..(y + 1) * row].copy_from_slice(line);
        }
        unsafe { context.Unmap(&staging, 0) };
        map.push(begin.elapsed().as_secs_f64() * 1000.0);
        let begin = Instant::now();
        queue.write_texture(
            texture.as_image_copy(),
            &bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([]);
        let _ = wgpu_device.poll(wgpu::PollType::wait_indefinitely());
        upload.push(begin.elapsed().as_secs_f64() * 1000.0);
    }
    let stat = |name: &str, mut values: Vec<f64>| {
        values.sort_by(f64::total_cmp);
        println!(
            "{name:<34} median {:6.2} ms   p99 {:6.2} ms",
            values[values.len() / 2],
            values[(values.len() - 1) * 99 / 100]
        );
    };
    println!("{width}x{height}, {frames} frames, {} MiB per frame", bytes.len() >> 20);
    let total: Vec<f64> = (0..frames).map(|i| copy[i] + map[i] + upload[i]).collect();
    stat("GPU copy to staging + Map", copy);
    stat("copy rows into memory", map);
    stat("wgpu upload and wait", upload);
    stat("total of the memory path", total);
    Ok(())
}
