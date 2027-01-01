//! Périphérique Metal et import des plans d'une image. Tout le code `unsafe` du rendu hors de la vue est ici.
#![allow(unsafe_code)]

use std::pin::pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};

use objc2_metal::{MTLDevice, MTLPixelFormat, MTLStorageMode, MTLTextureDescriptor, MTLTextureType, MTLTextureUsage};
use utsushi_ipc::PixelFormat;
use utsushi_process::Image;
use wgpu::hal::api::Metal;

use super::view::WindowTarget;
use crate::error::RenderError;

/// Premiers événements graves du périphérique. Sans eux, wgpu arrêterait le lecteur à la première erreur.
#[derive(Clone, Default)]
struct Faults(Arc<Mutex<FaultState>>);

#[derive(Default)]
struct FaultState {
    lost: Option<String>,
    error: Option<String>,
}

impl Faults {
    fn update(&self, change: impl FnOnce(&mut FaultState)) {
        change(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner));
    }

    fn check(&self) -> Result<(), RenderError> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(why) = &state.lost {
            return Err(RenderError::DeviceLost(why.clone()));
        }
        state.error.take().map_or(Ok(()), |why| Err(RenderError::Gpu(why)))
    }
}

pub(super) struct Gpu {
    pub(super) instance: wgpu::Instance,
    pub(super) adapter: wgpu::Adapter,
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
    faults: Faults,
    pub(super) supports_p010: bool,
}

impl Gpu {
    pub(super) fn open() -> Result<Gpu, RenderError> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::METAL,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .map_err(|e| RenderError::GpuSharingUnsupported(format!("aucun GPU Metal : {e}")))?;
        let required_features = adapter.features() & wgpu::Features::TEXTURE_FORMAT_16BIT_NORM;
        let descriptor = wgpu::DeviceDescriptor {
            label: Some("utsushi-render"),
            required_features,
            // Par défaut, wgpu refuse les images de plus de 8192 pixels de côté.
            required_limits: adapter.limits(),
            ..Default::default()
        };
        let (device, queue) = block_on(adapter.request_device(&descriptor))
            .map_err(|e| RenderError::Gpu(format!("périphérique : {e}")))?;

        let faults = Faults::default();
        let on_lost = faults.clone();
        device.set_device_lost_callback(move |reason, message| {
            on_lost.update(|state| _ = state.lost.get_or_insert(format!("{reason:?} : {message}")));
        });
        let on_error = faults.clone();
        device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            on_error.update(|state| _ = state.error.get_or_insert(error.to_string()));
        }));
        Ok(Gpu { instance, adapter, device, queue, faults, supports_p010: !required_features.is_empty() })
    }

    /// Erreur survenue depuis le dernier appel, ou perte du périphérique.
    pub(super) fn check(&self) -> Result<(), RenderError> {
        self.faults.check()
    }

    /// Attend la fin de toutes les commandes envoyées.
    pub(super) fn wait(&self) -> Result<(), RenderError> {
        let waited = self.device.poll(wgpu::PollType::wait_indefinitely());
        waited.map(drop).map_err(|e| RenderError::Gpu(format!("attente du GPU : {e}")))
    }

    /// Attend la fin des commandes GPU avec un delai borne.
    pub(super) fn wait_timeout(&self, timeout: std::time::Duration) -> Result<(), RenderError> {
        let waited = self.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(timeout) });
        waited.map(drop).map_err(|e| RenderError::Gpu(format!("attente du GPU : {e}")))
    }

    pub(super) fn create_surface(&self, window: &WindowTarget) -> Result<wgpu::Surface<'static>, RenderError> {
        let target = wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(window.layer_ptr());
        // SAFETY : `window` tient un `CAMetalLayer` vivant, et wgpu en prend sa propre référence.
        let surface = unsafe { self.instance.create_surface_unsafe(target) };
        surface.map_err(|e| RenderError::Gpu(format!("surface : {e}")))
    }

    /// Les plans de luminance et de chrominance de l'image, lus sur place : aucun pixel n'est copié (CM12).
    pub(super) fn import(&self, image: &Image, format: PixelFormat) -> Result<[wgpu::Texture; 2], RenderError> {
        use wgpu::TextureFormat as Wgpu;
        let [luma, chroma] = match format {
            PixelFormat::Nv12 => [(MTLPixelFormat::R8Unorm, Wgpu::R8Unorm), (MTLPixelFormat::RG8Unorm, Wgpu::Rg8Unorm)],
            PixelFormat::P010 if self.supports_p010 => {
                [(MTLPixelFormat::R16Unorm, Wgpu::R16Unorm), (MTLPixelFormat::RG16Unorm, Wgpu::Rg16Unorm)]
            }
            PixelFormat::P010 => return Err(RenderError::GpuSharingUnsupported("vidéo 10 bits".into())),
            PixelFormat::Unknown => return Err(RenderError::InvalidAnnouncement("format de pixels inconnu".into())),
        };
        Ok([self.import_plane(image, 0, luma)?, self.import_plane(image, 1, chroma)?])
    }

    fn import_plane(
        &self,
        image: &Image,
        plane: usize,
        (metal_format, format): (MTLPixelFormat, wgpu::TextureFormat),
    ) -> Result<wgpu::Texture, RenderError> {
        let surface = image.surface();
        let (width, height) = (surface.width_of_plane(plane), surface.height_of_plane(plane));
        // SAFETY : dimensions et format d'un plan existant, vérifiés à la réception de l'image (`Image`).
        let descriptor = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                metal_format,
                width,
                height,
                false,
            )
        };
        descriptor.setUsage(MTLTextureUsage::ShaderRead);
        descriptor.setStorageMode(MTLStorageMode::Shared);
        // SAFETY : `as_hal` rend le périphérique Metal de wgpu, valide pendant l'appel.
        let raw = unsafe { self.device.as_hal::<Metal>() }
            .and_then(|hal| hal.raw_device().newTextureWithDescriptor_iosurface_plane(&descriptor, surface, plane))
            .ok_or_else(|| RenderError::Gpu("import d'une image".into()))?;

        let (width, height) = (width as u32, height as u32);
        // SAFETY : texture 2D de ce format et de ces dimensions, créée ci-dessus ; elle retient sa surface.
        let texture = unsafe {
            wgpu::hal::metal::Device::texture_from_raw(
                raw,
                format,
                MTLTextureType::Type2D,
                1,
                1,
                wgpu::hal::CopyExtent { width, height, depth: 1 },
                None,
            )
        };
        let descriptor = wgpu::TextureDescriptor {
            label: Some("plan"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        // SAFETY : `descriptor` décrit cette texture ; son contenu est déjà écrit, elle n'est qu'échantillonnée.
        Ok(unsafe {
            self.device.create_texture_from_hal::<Metal>(texture, &descriptor, wgpu::wgt::TextureUses::RESOURCE)
        })
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    struct Unpark(Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut Context::from_waker(&waker)) {
            return output;
        }
        thread::park();
    }
}
