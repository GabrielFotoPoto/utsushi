//! Affichage wgpu sur Metal : les deux plans de l'IOSurface recue sont importes comme textures Metal en lecture
//! seule (`newTextureWithDescriptor:iosurface:plane:`, usage ShaderRead), confies a wgpu, puis convertis en RGB.
//! Aucun pixel ne passe par le processeur ; la relecture RGBA ne sert qu'a la verification (comme `capture`).

use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_io_surface::IOSurfaceRef;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLBuffer, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLDevice, MTLOrigin,
    MTLPixelFormat, MTLResourceOptions, MTLSharedEvent, MTLSize, MTLStorageMode, MTLTexture, MTLTextureDescriptor,
    MTLTextureType, MTLTextureUsage,
};
use wgpu::hal::api::Metal;

use crate::parent::Display;
use crate::pattern::{self, Seen};

const OUTPUT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl std::task::Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = std::task::Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = std::task::Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        if let std::task::Poll::Ready(v) = future.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::park();
    }
}

/// Plans importes d'une surface, et la surface elle-meme (gardee tant qu'elle est source de redessin).
struct Imported {
    _surface: objc2_core_foundation::CFRetained<IOSurfaceRef>,
    bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
    /// Textures Metal brutes (essai de chevauchement : lecture par blit dans une commande Metal a part).
    pub raw: [Retained<ProtocolObject<dyn MTLTexture>>; 2],
}

pub struct MetalDisplay {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    current: Option<Imported>,
    /// Verifier chaque image par relecture (hors chemin d'affichage).
    verify: bool,
    pub adapter_name: String,
}

impl MetalDisplay {
    pub fn new(verify: bool) -> Result<MetalDisplay, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::METAL,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .map_err(|e| format!("adaptateur Metal : {e}"))?;
        let adapter_name = adapter.get_info().name;
        let (device, queue) = block_on(
            adapter.request_device(&wgpu::DeviceDescriptor { label: Some("utsushi-spike-m2"), ..Default::default() }),
        )
        .map_err(|e| format!("peripherique : {e}"))?;
        // Une erreur de validation ne doit pas faire paniquer le principal.
        device.on_uncaptured_error(Arc::new(|e: wgpu::Error| eprintln!("erreur wgpu : {e}")));
        let module = device.create_shader_module(wgpu::include_wgsl!("shader.wgsl"));
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("nv12"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(OUTPUT.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let layout = pipeline.get_bind_group_layout(0);
        Ok(MetalDisplay { device, queue, pipeline, layout, current: None, verify, adapter_name })
    }

    /// Importe un plan de l'IOSurface comme texture Metal (lecture seule), puis la confie a wgpu.
    fn import_plane(
        &self,
        s: &IOSurfaceRef,
        plane: usize,
        format: (MTLPixelFormat, wgpu::TextureFormat),
        width: u32,
        height: u32,
    ) -> Result<(wgpu::Texture, Retained<ProtocolObject<dyn MTLTexture>>), String> {
        // SAFETY : `as_hal` rend le MTLDevice reel de wgpu, valide pendant l'appel.
        let raw = unsafe {
            let hal = self.device.as_hal::<Metal>().ok_or("pas de peripherique Metal")?;
            let desc = MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                format.0,
                width as usize,
                height as usize,
                false,
            );
            desc.setUsage(MTLTextureUsage::ShaderRead);
            desc.setStorageMode(MTLStorageMode::Shared);
            hal.raw_device().newTextureWithDescriptor_iosurface_plane(&desc, s, plane)
        }
        .ok_or("newTextureWithDescriptor:iosurface:plane: a echoue")?;
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let desc = wgpu::TextureDescriptor {
            label: Some("plan"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: format.1,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        // SAFETY : texture Metal 2D de ce format et de cette taille, creee ci-dessus ; wgpu ne fait que l'echantillonner.
        let texture = unsafe {
            let hal = wgpu::hal::metal::Device::texture_from_raw(
                raw.clone(),
                format.1,
                MTLTextureType::Type2D,
                1,
                1,
                wgpu::hal::CopyExtent { width, height, depth: 1 },
                None,
            );
            self.device.create_texture_from_hal::<Metal>(hal, &desc, wgpu::wgt::TextureUses::RESOURCE)
        };
        Ok((texture, raw))
    }

    fn import(&self, s: &IOSurfaceRef) -> Result<Imported, String> {
        let (w, h) = (s.width() as u32, s.height() as u32);
        let (luma, raw_luma) =
            self.import_plane(s, 0, (MTLPixelFormat::R8Unorm, wgpu::TextureFormat::R8Unorm), w, h)?;
        let (chroma, raw_chroma) =
            self.import_plane(s, 1, (MTLPixelFormat::RG8Unorm, wgpu::TextureFormat::Rg8Unorm), w / 2, h / 2)?;
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("nv12"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&luma.create_view(&Default::default())),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&chroma.create_view(&Default::default())),
                },
            ],
        });
        // SAFETY : on garde une reference a la surface tant que ses plans sont importes.
        let surface = unsafe { objc2_core_foundation::CFRetained::retain(std::ptr::NonNull::from(s)) };
        Ok(Imported { _surface: surface, bind_group, width: w, height: h, raw: [raw_luma, raw_chroma] })
    }

    /// Dessine l'image courante dans une cible `width` x `height`, attend la fin du GPU, et relit si demande.
    fn draw(&self, width: u32, height: u32) -> Result<Option<Seen>, String> {
        let Some(current) = &self.current else { return Ok(None) };
        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("cible"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OUTPUT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("affichage"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &current.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        let bytes_per_row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let readback = self.verify.then(|| {
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("relecture"),
                size: u64::from(bytes_per_row) * u64::from(height),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &target,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(bytes_per_row),
                        rows_per_image: Some(height),
                    },
                },
                wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            );
            buffer
        });
        self.queue.submit([encoder.finish()]);
        // La commande qui lit la surface est achevee au retour : condition de la liberation (CM14).
        self.device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| format!("attente du GPU : {e}"))?;
        let Some(buffer) = readback else { return Ok(None) };
        let slice = buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| format!("attente du GPU : {e}"))?;
        rx.recv().map_err(|e| e.to_string())?.map_err(|e| format!("relecture : {e}"))?;
        let mapped = slice.get_mapped_range().map_err(|e| format!("relecture : {e}"))?;
        let seen = pattern::classify_rgba(width as usize, height as usize, &mapped, bytes_per_row as usize);
        drop(mapped);
        buffer.unmap();
        Ok(Some(seen))
    }
}

/// Lecture de l'image courante par une commande Metal bloquee sur un evenement partage : la commande ne lit la
/// surface (copie des deux plans vers des tampons) qu'apres `release`, ce qui date la lecture cote CPU. Sa sortie
/// est relue telle quelle (pas de capture separee).
pub struct GatedRead {
    command: Retained<ProtocolObject<dyn MTLCommandBuffer>>,
    event: Retained<ProtocolObject<dyn MTLSharedEvent>>,
    buffers: [Retained<ProtocolObject<dyn MTLBuffer>>; 2],
    width: usize,
    height: usize,
}

/// Microsecondes sur l'horloge de `mach_absolute_time` (celle des instants GPU de Metal et du fils).
pub fn host_us(seconds: f64) -> u64 {
    (seconds * 1e6) as u64
}

impl MetalDisplay {
    pub fn begin_gated_read(&self) -> Result<GatedRead, String> {
        let current = self.current.as_ref().ok_or("aucune image")?;
        let (w, h) = (current.width as usize, current.height as usize);
        // SAFETY : peripherique Metal reel de wgpu ; objets crees et utilises ici seulement.
        unsafe {
            let hal = self.device.as_hal::<Metal>().ok_or("pas de peripherique Metal")?;
            let device = hal.raw_device();
            let queue = device.newCommandQueue().ok_or("file Metal")?;
            let event = device.newSharedEvent().ok_or("evenement partage")?;
            let command = queue.commandBuffer().ok_or("commande Metal")?;
            let luma =
                device.newBufferWithLength_options(w * h, MTLResourceOptions::StorageModeShared).ok_or("tampon")?;
            let chroma =
                device.newBufferWithLength_options(w * h / 2, MTLResourceOptions::StorageModeShared).ok_or("tampon")?;
            command.encodeWaitForEvent_value(ProtocolObject::from_ref(&*event), 1);
            let blit = command.blitCommandEncoder().ok_or("encodeur de copie")?;
            for (texture, buffer, (pw, ph, bpp)) in
                [(&current.raw[0], &luma, (w, h, 1)), (&current.raw[1], &chroma, (w / 2, h / 2, 2))]
            {
                blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toBuffer_destinationOffset_destinationBytesPerRow_destinationBytesPerImage(
                    texture,
                    0,
                    0,
                    MTLOrigin { x: 0, y: 0, z: 0 },
                    MTLSize { width: pw, height: ph, depth: 1 },
                    buffer,
                    0,
                    pw * bpp,
                    pw * bpp * ph,
                );
            }
            blit.endEncoding();
            command.commit();
            Ok(GatedRead { command, event, buffers: [luma, chroma], width: w, height: h })
        }
    }
}

impl GatedRead {
    /// Debloque la lecture ; rend l'instant (us, horloge hote) juste avant le deblocage.
    pub fn release(&self) -> u64 {
        let t = crate::child::now_us();
        self.event.setSignaledValue(1);
        t
    }

    /// Attend la fin de la lecture ; rend ce qu'elle a lu et l'instant GPU de fin (us).
    pub fn finish(self) -> (Seen, u64, u64) {
        self.command.waitUntilCompleted();
        let (w, h) = (self.width, self.height);
        // SAFETY : tampons partages remplis par la commande achevee, de la taille allouee.
        let luma = unsafe { std::slice::from_raw_parts(self.buffers[0].contents().as_ptr().cast::<u8>(), w * h) };
        let chroma = unsafe { std::slice::from_raw_parts(self.buffers[1].contents().as_ptr().cast::<u8>(), w * h / 2) };
        let seen = pattern::classify_nv12(w, h, luma, w, chroma, w);
        (seen, host_us(self.command.GPUStartTime()), host_us(self.command.GPUEndTime()))
    }
}

impl Display for MetalDisplay {
    fn show(&mut self, s: &IOSurfaceRef) -> Result<Option<Seen>, String> {
        let imported = self.import(s)?;
        let (w, h) = (imported.width, imported.height);
        // L'ancienne image cesse d'etre source de redessin ici ; ses textures sont rendues a wgpu, qui les garde
        // jusqu'a la fin des commandes qui les lisent (toutes achevees : `draw` attend le GPU).
        self.current = Some(imported);
        self.draw(w, h)
    }

    fn redraw(&mut self, width: u32, height: u32) -> Result<Option<Seen>, String> {
        self.draw(width, height)
    }

    fn gated(&mut self) -> Option<Result<GatedRead, String>> {
        Some(self.begin_gated_read())
    }
}
