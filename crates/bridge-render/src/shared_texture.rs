//! Textures shared with capture on the GPU (D2).
//!
//! Capture writes a Direct3D 11 texture and signals a shared fence. This module opens the texture
//! once in Direct3D 12, wraps it for wgpu through `hal`, and makes wgpu's queue wait for the fence
//! before the frame draws it. After the draw it returns the texture to the common state and signals
//! a second fence, so capture knows when it may write the texture again. All of `hal` stays here,
//! and `wgpu` is pinned to the version this was proved against (`examples/gpu-share.rs`).

#[cfg(windows)]
pub(crate) use imp::{SharedTextures, remove_device, removed_reason};
#[cfg(not(windows))]
pub(crate) use stub::{SharedTextures, remove_device, removed_reason};

#[cfg(not(windows))]
mod stub {
    use std::sync::Arc;

    use bridge_platform::{GpuShare, SharedFrame, SlotGuard};

    use crate::textures::TextureLayout;

    /// No sharing outside Windows.
    #[derive(Debug)]
    pub(crate) struct SharedTextures;

    /// Direct3D 12 only: elsewhere wgpu reports a lost device itself.
    pub(crate) fn removed_reason(_: &wgpu::Device) -> Option<String> {
        None
    }

    /// Direct3D 12 only.
    pub(crate) fn remove_device(_: &wgpu::Device) -> bool {
        false
    }

    #[allow(clippy::unused_self)]
    impl SharedTextures {
        pub(crate) fn new(_: &wgpu::Device, _: &wgpu::Queue) -> Option<Self> {
            None
        }

        pub(crate) fn gpu_share(&self) -> Arc<GpuShare> {
            unreachable!("there is no shared texture on this system")
        }

        pub(crate) fn prepare(
            &mut self,
            _: &SharedFrame,
            _: (u32, u32),
            _: &wgpu::Device,
            _: &TextureLayout,
        ) -> Result<(wgpu::Texture, wgpu::BindGroup), String> {
            Err("there is no shared texture on this system".to_owned())
        }

        pub(crate) fn finish_tick(&mut self, _: &[wgpu::Texture], _: &mut Vec<(Arc<SlotGuard>, usize)>) {}
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use bridge_platform::{GpuShare, NtHandle, SharedFrame, SlotGuard};
    use wgpu::hal::api::Dx12;
    use windows::Win32::Foundation::{GENERIC_ALL, HANDLE};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_FENCE_FLAG_SHARED, ID3D12Device, ID3D12Device5, ID3D12Fence, ID3D12Resource,
    };
    use windows::core::Interface;

    use crate::textures::TextureLayout;

    /// Why the Direct3D 12 device was removed (a driver reset, `RemoveDevice`), or `None` while it
    /// works or when wgpu is not on Direct3D 12 (D12).
    pub(crate) fn removed_reason(device: &wgpu::Device) -> Option<String> {
        // SAFETY: only borrows the raw device for the call below.
        let hal = unsafe { device.as_hal::<Dx12>() }?;
        // SAFETY: plain call on a live device.
        unsafe { hal.raw_device().GetDeviceRemovedReason() }
            .err()
            .map(|error| format!("the Direct3D 12 device was removed: {error}"))
    }

    /// Removes the Direct3D 12 device as a driver reset would. `false` when wgpu is not on
    /// Direct3D 12 or the device cannot be removed.
    pub(crate) fn remove_device(device: &wgpu::Device) -> bool {
        // SAFETY: only borrows the raw device for the calls below.
        let Some(hal) = (unsafe { device.as_hal::<Dx12>() }) else {
            return false;
        };
        let Ok(device5) = hal.raw_device().cast::<ID3D12Device5>() else {
            return false;
        };
        // SAFETY: plain call on a live device. wgpu sees the removal on its next call.
        unsafe { device5.RemoveDevice() };
        true
    }

    /// Imported textures kept per renderer. Capture cycles three per size.
    const KEEP: usize = 12;

    struct Imported {
        texture: wgpu::Texture,
        bind_group: wgpu::BindGroup,
        last_used: u64,
    }

    /// The Direct3D 12 side of the shared textures of one renderer.
    pub(crate) struct SharedTextures {
        device: wgpu::Device,
        queue: wgpu::Queue,
        raw: ID3D12Device,
        read_done: ID3D12Fence,
        share: Arc<GpuShare>,
        imported: HashMap<u64, Imported>,
        fences: HashMap<u64, (ID3D12Fence, u64)>,
        tick: u64,
    }

    impl std::fmt::Debug for SharedTextures {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter
                .debug_struct("SharedTextures")
                .field("imported", &self.imported.len())
                .finish_non_exhaustive()
        }
    }

    impl SharedTextures {
        /// `None` unless wgpu runs on Direct3D 12 and the fence can be created.
        pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
            // SAFETY: only borrows the raw device for the calls below.
            let raw = unsafe { device.as_hal::<Dx12>() }?.raw_device().clone();
            // SAFETY: plain calls on a live device.
            let luid = unsafe { raw.GetAdapterLuid() };
            // SAFETY: plain call on a live device.
            let read_done: ID3D12Fence = unsafe { raw.CreateFence(0, D3D12_FENCE_FLAG_SHARED) }
                .inspect_err(
                    |error| tracing::warn!(%error, "cannot create the shared fence; screens use the memory path"),
                )
                .ok()?;
            // SAFETY: plain call on a shared fence.
            let handle = unsafe { raw.CreateSharedHandle(&read_done, None, GENERIC_ALL.0, None) }
                .inspect_err(|error| tracing::warn!(%error, "cannot share the fence; screens use the memory path"))
                .ok()?;
            let share = Arc::new(GpuShare {
                luid_low: luid.LowPart,
                luid_high: luid.HighPart,
                read_done: Arc::new(NtHandle(handle.0 as isize)),
                counter: std::sync::atomic::AtomicU64::new(0),
            });
            Some(Self {
                device: device.clone(),
                queue: queue.clone(),
                raw,
                read_done,
                share,
                imported: HashMap::new(),
                fences: HashMap::new(),
                tick: 0,
            })
        }

        pub(crate) fn gpu_share(&self) -> Arc<GpuShare> {
            Arc::clone(&self.share)
        }

        /// Imports the texture of `frame` on first sight and makes the queue wait until capture
        /// has finished writing it. Call before the draw that reads it.
        pub(crate) fn prepare(
            &mut self,
            frame: &SharedFrame,
            (width, height): (u32, u32),
            device: &wgpu::Device,
            layout: &TextureLayout,
        ) -> Result<(wgpu::Texture, wgpu::BindGroup), String> {
            self.tick += 1;
            if !self.imported.contains_key(&frame.texture_id) {
                let imported = self.import(frame, width, height, device, layout)?;
                self.imported.insert(frame.texture_id, imported);
                if self.imported.len() > KEEP {
                    let tick = self.tick;
                    // Drop the least recently used, never the one just added.
                    if let Some(oldest) = self
                        .imported
                        .iter()
                        .filter(|(id, _)| **id != frame.texture_id)
                        .min_by_key(|(_, entry)| entry.last_used.min(tick))
                        .map(|(id, _)| *id)
                    {
                        self.imported.remove(&oldest);
                    }
                }
            }
            self.wait_for(frame)?;
            let entry = self
                .imported
                .get_mut(&frame.texture_id)
                .ok_or_else(|| "the shared texture is gone".to_owned())?;
            entry.last_used = self.tick;
            Ok((entry.texture.clone(), entry.bind_group.clone()))
        }

        fn import(
            &self,
            frame: &SharedFrame,
            width: u32,
            height: u32,
            device: &wgpu::Device,
            layout: &TextureLayout,
        ) -> Result<Imported, String> {
            let mut opened: Option<ID3D12Resource> = None;
            // SAFETY: the handle is the NT handle of a texture capture created and still owns.
            unsafe {
                self.raw
                    .OpenSharedHandle(HANDLE(frame.texture.0 as *mut _), &raw mut opened)
            }
            .map_err(|error| format!("cannot open the shared texture: {error}"))?;
            let resource = opened.ok_or_else(|| "no resource from the shared texture".to_owned())?;
            let size = wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            };
            // SAFETY: `resource` is a 2D `B8G8R8A8_UNORM` texture of this size, in the common state.
            let hal = unsafe {
                wgpu::hal::dx12::Device::texture_from_raw(
                    resource,
                    wgpu::TextureFormat::Bgra8Unorm,
                    wgpu::TextureDimension::D2,
                    size,
                    1,
                    1,
                )
            };
            // SAFETY: the description matches the resource; the common state is `PRESENT`.
            let texture = unsafe {
                device.create_texture_from_hal::<Dx12>(
                    hal,
                    &wgpu::TextureDescriptor {
                        label: Some("shared live source"),
                        size,
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Bgra8Unorm,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[],
                    },
                    wgpu::TextureUses::PRESENT,
                )
            };
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = layout.bind(device, &view, "shared live source");
            Ok(Imported {
                texture,
                bind_group,
                last_used: self.tick,
            })
        }

        /// Queues a wait on wgpu's queue for capture's fence, when it has not been waited for.
        fn wait_for(&mut self, frame: &SharedFrame) -> Result<(), String> {
            if !self.fences.contains_key(&frame.fence_id) {
                let mut opened: Option<ID3D12Fence> = None;
                // SAFETY: the handle is the NT handle of a fence capture created and still owns.
                unsafe {
                    self.raw
                        .OpenSharedHandle(HANDLE(frame.fence.0 as *mut _), &raw mut opened)
                }
                .map_err(|error| format!("cannot open the shared fence: {error}"))?;
                let fence = opened.ok_or_else(|| "no fence from the shared handle".to_owned())?;
                self.fences.insert(frame.fence_id, (fence, 0));
            }
            let Some((fence, waited)) = self.fences.get_mut(&frame.fence_id) else {
                return Ok(());
            };
            if frame.fence_value > *waited {
                // SAFETY: the queue and the fence are on the same device.
                let queue = unsafe { self.queue.as_hal::<Dx12>() }.ok_or_else(|| "no Direct3D 12 queue".to_owned())?;
                // SAFETY: as above.
                unsafe { queue.as_raw().Wait(&*fence, frame.fence_value) }
                    .map_err(|error| format!("cannot wait for the shared fence: {error}"))?;
                *waited = frame.fence_value;
            }
            Ok(())
        }

        /// After a draw: gives the textures it read back to the common state, signals `read_done`,
        /// and tells capture which slots are free again.
        pub(crate) fn finish_tick(&mut self, used: &[wgpu::Texture], releasing: &mut Vec<(Arc<SlotGuard>, usize)>) {
            if used.is_empty() && releasing.is_empty() {
                return;
            }
            if !used.is_empty() {
                let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("shared textures"),
                });
                encoder.transition_resources(
                    std::iter::empty(),
                    used.iter().map(|texture| wgpu::TextureTransition {
                        texture,
                        selector: None,
                        state: wgpu::TextureUses::PRESENT,
                    }),
                );
                self.queue.submit([encoder.finish()]);
            }
            let value = self.share.counter.fetch_add(1, Ordering::AcqRel) + 1;
            // SAFETY: the queue and the fence are on the same device.
            let signaled = unsafe { self.queue.as_hal::<Dx12>() }
                .map(|queue| unsafe { queue.as_raw().Signal(&self.read_done, value) });
            if !matches!(signaled, Some(Ok(()))) {
                tracing::warn!("cannot signal the shared fence");
            }
            for (guard, slot) in releasing.drain(..) {
                guard.release[slot].store(value, Ordering::Release);
                guard.in_use[slot].store(false, Ordering::Release);
            }
        }
    }
}
