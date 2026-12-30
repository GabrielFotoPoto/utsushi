//! Le moteur de rendu : montre les images reçues, les redessine (pause, redimensionnement) et dit lesquelles rendre au
//! décodeur. Une image n'est rendue qu'une fois remplacée à l'écran **et** lue en entier par le GPU (CM14).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use objc2::rc::autoreleasepool;
use utsushi_ipc::{ColorMatrix, Message, PixelFormat, PoolInit};
use utsushi_process::{Image, surface_format};

use super::gpu::Gpu;
use super::view::WindowTarget;
use crate::error::RenderError;
use crate::geometry::{Rect, fit_rect};
use crate::matrix::{ColorSetting, ResolvedMatrix, resolve, shader_params_for_format};

/// Format de sortie unique : fenêtre et relecture passent par le même pipeline.
pub const OUTPUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

/// Pas des tentatives de [`Renderer::refresh`] : assez court pour que le retour de la fenêtre ne se voie pas.
const EXPOSURE_POLL: Duration = Duration::from_millis(50);

/// Delai maximal d'attente du GPU lors de la relecture d'une capture d'image (#75).
pub const CAPTURE_GPU_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Default)]
pub struct RendererConfig {
    /// Réglage de matrice des préférences (C31).
    pub color: ColorSetting,
}

#[derive(Clone, Copy, Debug)]
pub struct PoolReport {
    pub width: u32,
    pub height: u32,
    pub slots: usize,
    /// Matrice appliquée et son origine : si [`ResolvedMatrix::must_be_reported`], l'interface le dit (C5).
    pub matrix: ResolvedMatrix,
    pub full_range: bool,
}

/// Emplacement que le principal peut rendre au décodeur par `FrameRelease`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Release {
    pub slot: u32,
    pub fence_val: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presented {
    /// Image présentée, ou retenue pour [`Renderer::capture`] quand il n'y a pas de fenêtre.
    Yes,
    /// Fenêtre masquée ou réduite : l'image est retenue, [`Renderer::refresh`] la dessine au retour.
    Skipped,
}

/// Image relue du GPU : pixels BGRA, lignes jointives.
#[derive(Clone, Debug)]
pub struct Capture {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl Capture {
    /// Composantes RGB du pixel (x, y).
    pub fn rgb(&self, x: u32, y: u32) -> [u8; 3] {
        let start = (y as usize * self.width as usize + x as usize) * 4;
        [self.bgra[start + 2], self.bgra[start + 1], self.bgra[start]]
    }
}

/// Ce que le décodeur en cours a annoncé de ses images.
struct Pool {
    width: u32,
    height: u32,
    slots: usize,
    format: PixelFormat,
    matrix: ColorMatrix,
    full_range: bool,
    /// Le décodeur a été remplacé : il ne reste que son image à l'écran, et ses couleurs.
    is_retired: bool,
}

/// L'image à l'écran : elle porte sa propre surface, donc survit au fils qui l'a décodée.
struct Shown {
    bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
    /// Emplacement à rendre ; `None` si le fils qui l'a décodée n'est plus là.
    release: Option<Release>,
    /// Proportions figées quand son fils a été remplacé ; sinon celles de la vidéo en cours.
    aspect: Option<(u32, u32)>,
    /// Vrai quand le GPU n'a plus à la lire.
    is_read: Arc<AtomicBool>,
}

struct Surface {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    /// Libérée après la surface.
    _window: WindowTarget,
}

pub struct Renderer {
    // Ordre des champs = ordre de destruction : la surface avant le périphérique.
    surface: Option<Surface>,
    pool: Option<Pool>,
    shown: Option<Shown>,
    /// Dernier dessin refusé, fenêtre masquée : ce qu'elle montre n'est plus à jour.
    missed: Option<Instant>,
    retired: Vec<(Release, Arc<AtomicBool>)>,
    display_aspect: Option<(u32, u32)>,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    params: wgpu::Buffer,
    color: ColorSetting,
    gpu: Gpu,
}

fn gpu_error(what: &str, e: impl std::fmt::Display) -> RenderError {
    RenderError::Gpu(format!("{what} : {e}"))
}

impl Renderer {
    /// Ouvre le GPU et, si `window` est donnée, y présente une première image noire. Sans fenêtre : pour les tests.
    pub fn new(config: RendererConfig, window: Option<WindowTarget>) -> Result<Renderer, RenderError> {
        let gpu = Gpu::open()?;
        let surface = window.map(|window| configured_surface(&gpu, window)).transpose()?;
        let device = &gpu.device;
        let pipeline = create_pipeline(device);
        let mut renderer = Renderer {
            surface,
            pool: None,
            shown: None,
            missed: None,
            retired: Vec::new(),
            display_aspect: None,
            layout: pipeline.get_bind_group_layout(0),
            pipeline,
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            params: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("params"),
                size: 16,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            color: config.color,
            gpu,
        };
        renderer.redraw()?;
        Ok(renderer)
    }

    pub fn adapter_name(&self) -> String {
        self.gpu.adapter.get_info().name
    }

    /// Prend les caractéristiques des images à venir. Les surfaces viendront une à une, avec [`Renderer::show`].
    pub fn import_pool(&mut self, pool: &PoolInit) -> Result<PoolReport, RenderError> {
        self.gpu.check()?;
        if self.pool.as_ref().is_some_and(|pool| !pool.is_retired) {
            return Err(RenderError::PoolAlreadyImported);
        }
        Message::PoolInit(pool.clone()).validate().map_err(|e| RenderError::InvalidAnnouncement(e.to_string()))?;
        if pool.pixel_format == PixelFormat::P010 && !self.gpu.supports_p010 {
            return Err(RenderError::GpuSharingUnsupported("vidéo 10 bits".into()));
        }
        let pool = self.pool.insert(Pool {
            width: pool.width,
            height: pool.height,
            slots: pool.handles.len(),
            format: pool.pixel_format,
            matrix: pool.matrix,
            full_range: pool.full_range,
            is_retired: false,
        });
        let (width, height, slots, full_range) = (pool.width, pool.height, pool.slots, pool.full_range);
        let matrix = self.apply_color().ok_or(RenderError::NothingToShow)?;
        Ok(PoolReport { width, height, slots, matrix, full_range })
    }

    /// Change le réglage de matrice ; l'image à l'écran est redessinée avec. `None` sans vidéo ouverte.
    pub fn set_color_setting(&mut self, setting: ColorSetting) -> Result<Option<ResolvedMatrix>, RenderError> {
        self.color = setting;
        let resolved = self.apply_color();
        if resolved.is_some() {
            self.redraw()?;
        }
        Ok(resolved)
    }

    fn apply_color(&self) -> Option<ResolvedMatrix> {
        let pool = self.pool.as_ref()?;
        let resolved = resolve(pool.matrix, self.color, pool.width, pool.height);
        let params = shader_params_for_format(resolved.matrix, pool.full_range, pool.format == PixelFormat::P010);
        self.gpu.queue.write_buffer(&self.params, 0, &params);
        Some(resolved)
    }

    /// Proportions d'affichage de la vidéo en cours (`display_aspect`). Nulles : celles de ses images.
    pub fn set_display_aspect(&mut self, aspect: (u32, u32)) {
        self.display_aspect = (aspect.0 > 0 && aspect.1 > 0).then_some(aspect);
    }

    /// Montre `image`, reçue avec le `FrameReady` de `slot`. Si la fenêtre est masquée, elle est retenue sans être dessinée :
    /// la lecture continue, et l'emplacement se rend comme les autres.
    pub fn show(&mut self, slot: u32, fence_val: u64, image: &Image) -> Result<Presented, RenderError> {
        self.gpu.check()?;
        let pool = self.pool.as_ref().filter(|pool| !pool.is_retired);
        let pool = pool.ok_or(RenderError::SlotOutOfPool { slot, pool_len: 0 })?;
        if slot as usize >= pool.slots {
            return Err(RenderError::SlotOutOfPool { slot, pool_len: pool.slots });
        }
        let surface = image.surface();
        if (surface.width(), surface.height()) != (pool.width as usize, pool.height as usize) {
            return Err(RenderError::TextureMismatch {
                slot: slot as usize,
                field: "dimensions",
                announced: format!("{}x{}", pool.width, pool.height),
                actual: format!("{}x{}", surface.width(), surface.height()),
            });
        }
        let announced = surface_format(pool.format, pool.full_range).map(|(code, _)| code);
        if announced != Some(surface.pixel_format()) {
            return Err(RenderError::TextureMismatch {
                slot: slot as usize,
                field: "format",
                announced: format!("{announced:x?}"),
                actual: format!("{:x}", surface.pixel_format()),
            });
        }
        let planes = autoreleasepool(|_| self.gpu.import(image, pool.format))?;
        let mut shown = Shown {
            bind_group: self.bind(&planes),
            width: pool.width,
            height: pool.height,
            release: Some(Release { slot, fence_val }),
            aspect: None,
            // Rien à attendre du GPU tant qu'elle n'est pas dessinée.
            is_read: Arc::new(true.into()),
        };
        let presented = self.draw(Some(&mut shown))?;
        if let Some(Shown { release: Some(release), is_read, .. }) = self.shown.replace(shown) {
            self.retired.push((release, is_read));
        }
        Ok(presented)
    }

    fn bind(&self, planes: &[wgpu::Texture; 2]) -> wgpu::BindGroup {
        let [luma, chroma] = planes.each_ref().map(|plane| plane.create_view(&Default::default()));
        let resources = [
            wgpu::BindingResource::TextureView(&luma),
            wgpu::BindingResource::TextureView(&chroma),
            wgpu::BindingResource::Sampler(&self.sampler),
            self.params.as_entire_binding(),
        ];
        let entries =
            resources.into_iter().zip(0..).map(|(resource, binding)| wgpu::BindGroupEntry { binding, resource });
        self.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("image"),
            layout: &self.layout,
            entries: &entries.collect::<Vec<_>>(),
        })
    }

    /// Redessine l'image à l'écran (pause, redimensionnement, fenêtre exposée), ou du noir s'il n'y en a pas.
    pub fn redraw(&mut self) -> Result<Presented, RenderError> {
        self.gpu.check()?;
        let mut shown = self.shown.take();
        let presented = self.draw(shown.as_mut());
        self.shown = shown;
        presented
    }

    /// Dessine ce qui n'a pas pu l'être tant que la fenêtre était masquée. À appeler régulièrement : rien n'annonce son
    /// retour au fil de rendu.
    pub fn refresh(&mut self) -> Result<(), RenderError> {
        if self.missed.is_some_and(|since| since.elapsed() >= EXPOSURE_POLL) { self.redraw().map(drop) } else { Ok(()) }
    }

    /// Nouvelle taille de la vue, en pixels physiques ; sans effet à taille nulle (fenêtre réduite).
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), RenderError> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        if let Some(Surface { surface, config, .. }) = self.surface.as_mut()
            && (config.width, config.height) != (width, height)
        {
            (config.width, config.height) = (width, height);
            surface.configure(&self.gpu.device, config);
        }
        self.redraw().map(drop)
    }

    /// Images remplacées et lues en entier par le GPU : à rendre au décodeur (`FrameRelease`).
    pub fn take_releasable(&mut self) -> Result<Vec<Release>, RenderError> {
        self.gpu.check()?;
        self.gpu.device.poll(wgpu::PollType::Poll).map_err(|e| gpu_error("sondage du GPU", e))?;
        let read = self.retired.extract_if(.., |(_, is_read)| is_read.load(Ordering::Acquire));
        Ok(read.map(|(release, _)| release).collect())
    }

    /// À appeler **avant** d'émettre un saut (`docs/IPC.md`) : ensuite, le fils peut réécrire toutes ses images. L'écran
    /// devient noir, sauf si l'image vient d'un fils remplacé.
    pub fn quiesce_for_seek(&mut self) -> Result<(), RenderError> {
        self.forget_images(|shown| shown.release.is_none())
    }

    /// Le fils de décodage va être remplacé : sa dernière image reste à l'écran jusqu'à la première du suivant.
    pub fn prepare_recycle(&mut self) -> Result<(), RenderError> {
        self.gpu.check()?;
        self.gpu.wait()?;
        self.retired.clear();
        if let Some(pool) = &mut self.pool {
            pool.is_retired = true;
        }
        if let Some(shown) = &mut self.shown
            && shown.release.take().is_some()
        {
            shown.aspect = Some(self.display_aspect.unwrap_or((shown.width, shown.height)));
        }
        Ok(())
    }

    /// Fin de la vidéo : écran noir, et le prochain `import_pool` est permis.
    pub fn release_pool(&mut self) -> Result<(), RenderError> {
        self.pool = None;
        self.forget_images(|_| false)
    }

    fn forget_images(&mut self, keep: impl FnOnce(&mut Shown) -> bool) -> Result<(), RenderError> {
        self.gpu.check()?;
        self.gpu.wait()?;
        self.retired.clear();
        self.shown.take_if(|shown| !keep(shown));
        self.redraw().map(drop)
    }

    /// Dessine `shown`, ou du noir, dans la fenêtre. Sans fenêtre, il n'y a rien à lire.
    fn draw(&mut self, shown: Option<&mut Shown>) -> Result<Presented, RenderError> {
        // Le fil de rendu n'a pas de boucle d'événements d'AppKit pour vider ce que le système y laisse à chaque image.
        let presented = autoreleasepool(|_| self.draw_in_window(shown))?;
        self.missed = (presented == Presented::Skipped).then(Instant::now);
        Ok(presented)
    }

    fn draw_in_window(&self, shown: Option<&mut Shown>) -> Result<Presented, RenderError> {
        let Some(Surface { surface, config, .. }) = self.surface.as_ref() else { return Ok(Presented::Yes) };
        let Some(frame) = self.next_frame(surface, config)? else { return Ok(Presented::Skipped) };
        let viewport = shown.as_ref().and_then(|shown| {
            let (width, height) = shown.aspect.or(self.display_aspect).unwrap_or((shown.width, shown.height));
            fit_rect(width, height, config.width, config.height)
        });
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        let bind_group = shown.as_ref().map(|shown| &shown.bind_group);
        self.encode_pass(&mut encoder, &frame.texture, viewport.zip(bind_group));
        self.gpu.queue.submit([encoder.finish()]);
        if let Some(shown) = shown {
            // Les commandes s'achèvent dans l'ordre : la dernière lecture suffit.
            let is_read = Arc::new(AtomicBool::new(false));
            shown.is_read = is_read.clone();
            self.gpu.queue.on_submitted_work_done(move || is_read.store(true, Ordering::Release));
        }
        self.gpu.queue.present(frame);
        self.gpu.check()?;
        Ok(Presented::Yes)
    }

    /// La prochaine image de la fenêtre ; `None` si elle est masquée.
    fn next_frame(
        &self,
        surface: &wgpu::Surface<'static>,
        config: &wgpu::SurfaceConfiguration,
    ) -> Result<Option<wgpu::SurfaceTexture>, RenderError> {
        use wgpu::CurrentSurfaceTexture::{Lost, Occluded, Outdated, Suboptimal, Success, Timeout, Validation};
        let mut current = surface.get_current_texture();
        if matches!(current, Outdated | Lost) {
            surface.configure(&self.gpu.device, config);
            current = surface.get_current_texture();
        }
        match current {
            Success(frame) | Suboptimal(frame) => Ok(Some(frame)),
            Timeout | Occluded | Outdated | Lost => Ok(None),
            Validation => Err(RenderError::Gpu("surface invalide".into())),
        }
    }

    /// Fond noir, puis l'image dans son cadre (bandes noires autour, C7).
    fn encode_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::Texture,
        image: Option<(Rect, &wgpu::BindGroup)>,
    ) {
        let view = target.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("image"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if let Some((rect, bind_group)) = image {
            pass.set_viewport(rect.x as f32, rect.y as f32, rect.width as f32, rect.height as f32, 0.0, 1.0);
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
    }

    /// Relit l'image à l'écran, à la taille de la vidéo, par le pipeline de l'affichage (vérification et tests).
    pub fn capture(&mut self) -> Result<Capture, RenderError> {
        self.gpu.check()?;
        let shown = self.shown.as_ref().ok_or(RenderError::NothingToShow)?;
        let (width, height) = (shown.width, shown.height);
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let target = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("relecture"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OUTPUT_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let bytes_per_row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("relecture"),
            size: u64::from(bytes_per_row) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        self.encode_pass(&mut encoder, &target, Some((Rect { x: 0, y: 0, width, height }, &shown.bind_group)));
        let layout =
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bytes_per_row), rows_per_image: None };
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo { buffer: &buffer, layout },
            size,
        );
        self.gpu.queue.submit([encoder.finish()]);

        let (sender, mapped) = mpsc::channel();
        buffer.map_async(wgpu::MapMode::Read, .., move |result| drop(sender.send(result)));
        self.wait_capture_readback(&mapped)?;
        let bytes = buffer.get_mapped_range(..).map_err(|e| gpu_error("relecture", e))?;
        let rows = bytes.chunks(bytes_per_row as usize);
        let bgra = rows.flat_map(|row| &row[..width as usize * 4]).copied().collect();
        drop(bytes);
        self.gpu.check()?;
        Ok(Capture { width, height, bgra })
    }

    /// Attend la fin du transfert GPU et la mise en memoire dans un seul budget total (`CAPTURE_GPU_TIMEOUT`),
    /// en verifiant l'erreur GPU en cas d'expiration.
    fn wait_capture_readback(
        &self,
        mapped: &mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
    ) -> Result<(), RenderError> {
        let started = Instant::now();
        if let Err(err) = self.gpu.wait_timeout(CAPTURE_GPU_TIMEOUT) {
            self.gpu.check()?;
            return Err(err);
        }
        let remaining = CAPTURE_GPU_TIMEOUT.checked_sub(started.elapsed()).unwrap_or(Duration::ZERO);
        match mapped.recv_timeout(remaining) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => {
                self.gpu.check()?;
                Err(gpu_error("relecture", err))
            }
            Err(err) => {
                self.gpu.check()?;
                Err(gpu_error("relecture", err))
            }
        }
    }

    /// Relit l'image affichee a la taille d'origine corrigee du ratio d'affichage (SAR), bornee avant allocation.
    pub fn capture_display(&mut self) -> Result<Capture, RenderError> {
        self.gpu.check()?;
        let shown = self.shown.as_ref().ok_or(RenderError::NothingToShow)?;
        let (width, height) = crate::geometry::capture_dimensions(shown.width, shown.height, shown.aspect)
            .ok_or_else(|| RenderError::Gpu("dimensions de capture hors bornes".into()))?;
        let max_dim = self.gpu.device.limits().max_texture_dimension_2d;
        if width > max_dim || height > max_dim {
            return Err(RenderError::Gpu("dimensions de capture superieures aux limites du GPU".into()));
        }
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let target = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("capture-affichage"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OUTPUT_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let bytes_per_row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("relecture-affichage"),
            size: u64::from(bytes_per_row) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        self.encode_pass(&mut encoder, &target, Some((Rect { x: 0, y: 0, width, height }, &shown.bind_group)));
        let layout =
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bytes_per_row), rows_per_image: None };
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo { buffer: &buffer, layout },
            size,
        );
        self.gpu.queue.submit([encoder.finish()]);

        let (sender, mapped) = mpsc::channel();
        buffer.map_async(wgpu::MapMode::Read, .., move |result| drop(sender.send(result)));
        self.wait_capture_readback(&mapped)?;
        let bytes = buffer.get_mapped_range(..).map_err(|e| gpu_error("relecture", e))?;
        let rows = bytes.chunks(bytes_per_row as usize);
        let bgra = rows.flat_map(|row| &row[..width as usize * 4]).copied().collect();
        drop(bytes);
        self.gpu.check()?;
        Ok(Capture { width, height, bgra })
    }

    /// Détruit le périphérique : simule une perte (test de l'erreur lisible).
    #[doc(hidden)]
    pub fn destroy_device_for_test(&self) {
        self.gpu.device.destroy();
    }
}

fn configured_surface(gpu: &Gpu, window: WindowTarget) -> Result<Surface, RenderError> {
    let surface = gpu.create_surface(&window)?;
    let mut config = surface
        .get_default_config(&gpu.adapter, window.width.max(1), window.height.max(1))
        .ok_or_else(|| RenderError::Gpu("la fenêtre n'est pas compatible avec ce GPU".into()))?;
    config.format = OUTPUT_FORMAT;
    config.view_formats.clear();
    config.present_mode = wgpu::PresentMode::Fifo;
    surface.configure(&gpu.device, &config);
    Ok(Surface { surface, config, _window: window })
}

fn create_pipeline(device: &wgpu::Device) -> wgpu::RenderPipeline {
    let module = device.create_shader_module(wgpu::include_wgsl!("../shader.wgsl"));
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("image"),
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
            targets: &[Some(OUTPUT_FORMAT.into())],
        }),
        multiview_mask: None,
        cache: None,
    })
}
