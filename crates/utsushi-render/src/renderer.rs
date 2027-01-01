//! Le rendu : importe le pool de textures NV12 et la fence du décodeur dans wgpu DX12, convertit en RGB avec la
//! matrice voulue et présente sur une surface dédiée (fenêtre fille) ou, sans fenêtre, sur une cible hors écran
//! relisible (tests, `--verify`).
//!
//! **Qui tient quoi** : une texture montrée (`show`) reste tenue tant qu'elle peut être redessinée (pause,
//! redimensionnement) ; elle n'est rendue (`take_releasable`) qu'une fois remplacée **et** lue en entier par le
//! GPU. Un seek (`quiesce_for_seek`) abandonne tout avant l'`Open` (`docs/IPC.md`).

use crate::d3d::{self, Event, SourceProcess};
use crate::error::RenderError;
use crate::geometry::{Rect, fit_rect};
use crate::gpu::{AdapterChoice, Gpu, new_instance};
use crate::matrix::{ColorSetting, ResolvedMatrix, resolve, shader_params_for_format};
use crate::validate::{check_luid, check_slot, check_texture};
use std::num::NonZeroIsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use utsushi_ipc::{ColorMatrix, Message, PixelFormat, PoolInit};
use windows::Win32::Graphics::Direct3D12::ID3D12Fence;

/// Format de sortie unique : tous les chemins (fenêtre, hors écran) utilisent le même pipeline.
pub const OUTPUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

/// Délai d'attente d'une fence (C13).
pub const FENCE_TIMEOUT: Duration = Duration::from_secs(2);

/// Delai maximal d'attente du GPU lors de la relecture d'une capture d'image (#75).
pub const CAPTURE_GPU_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct RendererConfig {
    pub adapter: AdapterChoice,
    /// Réglage de matrice des préférences (C31).
    pub color: ColorSetting,
    pub fence_timeout: Duration,
}

impl Default for RendererConfig {
    fn default() -> Self {
        RendererConfig { adapter: AdapterChoice::Auto, color: ColorSetting::Auto, fence_timeout: FENCE_TIMEOUT }
    }
}

/// Fenêtre sur laquelle présenter, en pixels physiques.
pub struct WindowTarget {
    hwnd: isize,
    width: u32,
    height: u32,
}

impl WindowTarget {
    /// # Safety
    /// `hwnd` doit désigner une fenêtre vivante, qui survit au [`Renderer`] (détruire la fenêtre avant le
    /// rendu laisse la surface pendante). Voir [`crate::VideoWindow`].
    #[allow(unsafe_code)]
    pub unsafe fn from_hwnd(hwnd: isize, width: u32, height: u32) -> WindowTarget {
        WindowTarget { hwnd, width, height }
    }
}

/// Résultat de l'import d'un pool.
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

/// Issue d'un `show` ou d'un `redraw`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presented {
    /// Image présentée (ou rendue hors écran quand il n'y a pas de fenêtre).
    Yes,
    /// Surface indisponible (fenêtre réduite ou masquée) : rien n'a été dessiné, l'image reste tenue.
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
        let o = ((y * self.width + x) * 4) as usize;
        [self.bgra[o + 2], self.bgra[o + 1], self.bgra[o]]
    }
}

struct Slot {
    /// Garde la texture vivante : wgpu en est propriétaire.
    _texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

struct Pool {
    slots: Vec<Slot>,
    fence: ID3D12Fence,
    width: u32,
    height: u32,
    pixel_format: PixelFormat,
    announced: ColorMatrix,
    full_range: bool,
    /// Cible hors écran de la taille de la vidéo (capture).
    target: wgpu::Texture,
}

/// Image tenue : montrée, pas encore rendue au décodeur.
struct Held {
    slot: u32,
    fence_val: u64,
    /// Vrai quand le GPU a fini toutes les lectures de la texture.
    done: Arc<AtomicBool>,
}

struct Surface {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
}

struct Preserved<P, H> {
    pool: P,
    held: H,
    aspect: Option<(u32, u32)>,
}

#[derive(Debug, PartialEq, Eq)]
struct DrawTarget<'a, P> {
    pool: &'a P,
    slot: usize,
    aspect: Option<(u32, u32)>,
}

/// État des pools et de l'image tenue : garde l'ancien pool et sa dernière image affichée pendant un
/// recyclage (`prepare_recycle` -> `import_pool`), jusqu'à ce que la première image du nouveau fils soit montrée.
struct PoolHold<P, H> {
    active: Option<P>,
    current: Option<H>,
    /// Ratio d'affichage de la vidéo (SAR compris) ; à défaut, celui des dimensions décodées.
    display_aspect: Option<(u32, u32)>,
    preserved: Option<Preserved<P, H>>,
}

impl<P, H> Default for PoolHold<P, H> {
    fn default() -> Self {
        Self { active: None, current: None, display_aspect: None, preserved: None }
    }
}

impl<P, H> PoolHold<P, H> {
    fn set_display_aspect(&mut self, aspect: (u32, u32)) {
        self.display_aspect = (aspect.0 > 0 && aspect.1 > 0).then_some(aspect);
    }

    fn resolve_draw(&self, source: DrawSource) -> Option<DrawTarget<'_, P>> {
        match (source, &self.active, &self.preserved) {
            (DrawSource::Active(slot), Some(pool), _) => Some(DrawTarget { pool, slot, aspect: self.display_aspect }),
            (DrawSource::Preserved(slot), _, Some(p)) => Some(DrawTarget { pool: &p.pool, slot, aspect: p.aspect }),
            _ => None,
        }
    }

    fn prepare_recycle(&mut self) -> Option<P> {
        let old_pool = self.active.take();
        let old_held = self.current.take();
        let aspect = self.display_aspect;
        match (old_pool, old_held) {
            (Some(pool), Some(held)) => self.preserved.replace(Preserved { pool, held, aspect }).map(|p| p.pool),
            (Some(pool), None) => Some(pool),
            _ => None,
        }
    }

    fn import_pool(&mut self, pool: P) {
        self.active = Some(pool);
    }

    fn on_show(&mut self, presented: Presented, held: H) -> (Option<H>, Option<P>) {
        if presented == Presented::Skipped {
            return (None, None);
        }
        let old_held = self.current.replace(held);
        let old_pool = self.preserved.take().map(|p| p.pool);
        (old_held, old_pool)
    }

    fn redraw_source(&self) -> Option<(&P, &H, bool)> {
        if let Some((pool, current)) = self.active.as_ref().zip(self.current.as_ref()) {
            Some((pool, current, true))
        } else if let Some(p) = self.preserved.as_ref() {
            Some((&p.pool, &p.held, false))
        } else {
            None
        }
    }

    fn current_or_preserved_mut(&mut self) -> Option<&mut H> {
        if self.current.is_some() { self.current.as_mut() } else { self.preserved.as_mut().map(|p| &mut p.held) }
    }

    fn clear_current(&mut self) {
        self.current = None;
    }

    fn release_pool(&mut self) -> (Option<P>, Option<P>) {
        self.current = None;
        (self.active.take(), self.preserved.take().map(|p| p.pool))
    }
}

enum DrawSource {
    Active(usize),
    Preserved(usize),
    Black,
}

pub struct Renderer {
    // Ordre des champs = ordre de destruction : la surface avant le périphérique.
    surface: Option<Surface>,
    hold: PoolHold<Pool, Held>,
    retired: Vec<Held>,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    params: wgpu::Buffer,
    color: ColorSetting,
    fence_timeout: Duration,
    event: Option<Event>,
    gpu: Gpu,
}

fn gpu_error(what: &str, e: impl std::fmt::Display) -> RenderError {
    RenderError::Gpu(format!("{what} : {e}"))
}

impl Renderer {
    /// Ouvre le GPU et, si `window` est donnée, la surface. Sans fenêtre : rendu hors écran (tests).
    pub fn new(config: RendererConfig, window: Option<WindowTarget>) -> Result<Renderer, RenderError> {
        let instance = new_instance();
        let surface = window.map(|w| create_surface(&instance, &w).map(|s| (s, w.width, w.height))).transpose()?;
        let gpu = Gpu::open(instance, config.adapter)?;
        let surface = surface
            .map(|(s, width, height)| -> Result<Surface, RenderError> {
                let mut cfg = s
                    .get_default_config(&gpu.adapter, width.max(1), height.max(1))
                    .ok_or_else(|| RenderError::Gpu("la surface n'est pas compatible avec ce GPU".into()))?;
                if !s.get_capabilities(&gpu.adapter).formats.contains(&OUTPUT_FORMAT) {
                    return Err(RenderError::Gpu("la surface n'accepte pas le format BGRA".into()));
                }
                cfg.format = OUTPUT_FORMAT;
                cfg.view_formats.clear();
                cfg.present_mode = wgpu::PresentMode::Fifo;
                s.configure(&gpu.device, &cfg);
                Ok(Surface { surface: s, config: cfg })
            })
            .transpose()?;

        let device = &gpu.device;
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
                targets: &[Some(OUTPUT_FORMAT.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let layout = pipeline.get_bind_group_layout(0);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("params"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut renderer = Renderer {
            surface,
            hold: PoolHold::default(),
            retired: Vec::new(),
            pipeline,
            layout,
            sampler,
            params,
            color: config.color,
            fence_timeout: config.fence_timeout,
            event: None,
            gpu,
        };
        // Première image : noire, tout de suite (une fenêtre fille neuve resterait blanche, piège 1 de S4).
        renderer.redraw()?;
        Ok(renderer)
    }

    /// LUID de l'adaptateur retenu : le principal le donne au décodeur (C12).
    pub fn luid(&self) -> u64 {
        self.gpu.luid
    }

    pub fn adapter_name(&self) -> &str {
        &self.gpu.name
    }

    /// Importe le pool annoncé : refuse un autre adaptateur avant toute duplication (C12), ouvre la fence et
    /// chaque texture, compare chaque description réelle à l'annonce (C16), puis résout la matrice (C5).
    pub fn import_pool(&mut self, pool: &PoolInit, source: SourceProcess<'_>) -> Result<PoolReport, RenderError> {
        self.check_device()?;
        if self.hold.active.is_some() {
            return Err(RenderError::PoolAlreadyImported);
        }
        check_luid(pool.luid, self.gpu.luid)?;
        // Les bornes du contrat s'appliquent aussi à cet appelant : le pool vient du fils.
        Message::PoolInit(pool.clone()).validate().map_err(|e| RenderError::InvalidAnnouncement(e.to_string()))?;

        let (wgpu_format, luma_format, chroma_format) = match pool.pixel_format {
            PixelFormat::Nv12 => {
                (wgpu::TextureFormat::NV12, wgpu::TextureFormat::R8Unorm, wgpu::TextureFormat::Rg8Unorm)
            }
            PixelFormat::P010 => {
                if !self.gpu.p010_supported {
                    return Err(RenderError::GpuSharingUnsupported(format!(
                        "{} ne prend pas en charge le partage ou l'échantillonnage P010",
                        self.gpu.name
                    )));
                }
                (wgpu::TextureFormat::P010, wgpu::TextureFormat::R16Unorm, wgpu::TextureFormat::Rg16Unorm)
            }
            PixelFormat::Unknown => {
                return Err(RenderError::InvalidAnnouncement("format de pixels inconnu".into()));
            }
        };

        let size = wgpu::Extent3d { width: pool.width, height: pool.height, depth_or_array_layers: 1 };
        let texture_desc = wgpu::TextureDescriptor {
            label: Some("pool"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu_format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        let (fence, slots) = self
            .gpu
            .with_raw_device(|raw| -> Result<(ID3D12Fence, Vec<Slot>), RenderError> {
                let fence = d3d::import_fence(raw, source, pool.fence)?;
                let mut slots = Vec::with_capacity(pool.handles.len());
                for (i, handle) in pool.handles.iter().enumerate() {
                    let (resource, desc) = d3d::import_texture(raw, source, i, *handle)?;
                    check_texture(i, pool.width, pool.height, pool.pixel_format, &desc)?;
                    let texture = self.gpu.texture_from_shared(resource, &texture_desc);
                    let view = |aspect, format| {
                        texture.create_view(&wgpu::TextureViewDescriptor {
                            aspect,
                            format: Some(format),
                            ..Default::default()
                        })
                    };
                    let luma = view(wgpu::TextureAspect::Plane0, luma_format);
                    let chroma = view(wgpu::TextureAspect::Plane1, chroma_format);
                    let bind_group = self.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: None,
                        layout: &self.layout,
                        entries: &[
                            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&luma) },
                            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&chroma) },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: wgpu::BindingResource::Sampler(&self.sampler),
                            },
                            wgpu::BindGroupEntry { binding: 3, resource: self.params.as_entire_binding() },
                        ],
                    });
                    slots.push(Slot { _texture: texture, bind_group });
                }
                Ok((fence, slots))
            })
            .ok_or_else(|| RenderError::Gpu("pas de périphérique DX12".into()))??;
        self.take_gpu_error()?;

        let target = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("capture"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OUTPUT_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let report_slots = slots.len();
        self.hold.import_pool(Pool {
            slots,
            fence,
            width: pool.width,
            height: pool.height,
            pixel_format: pool.pixel_format,
            announced: pool.matrix,
            full_range: pool.full_range,
            target,
        });
        let matrix = self.apply_color();
        Ok(PoolReport {
            width: pool.width,
            height: pool.height,
            slots: report_slots,
            matrix,
            full_range: pool.full_range,
        })
    }

    /// Change le réglage de matrice (préférences) ; l'image courante est redessinée avec. Renvoie la matrice
    /// appliquée, ou `None` s'il n'y a pas de pool.
    pub fn set_color_setting(&mut self, setting: ColorSetting) -> Result<Option<ResolvedMatrix>, RenderError> {
        self.color = setting;
        if self.hold.active.is_none() && self.hold.preserved.is_none() {
            return Ok(None);
        }
        let resolved = self.apply_color();
        self.redraw()?;
        Ok(Some(resolved))
    }

    fn apply_color(&mut self) -> ResolvedMatrix {
        let pool =
            self.hold.active.as_ref().or_else(|| self.hold.preserved.as_ref().map(|p| &p.pool)).expect("pool importé");
        let resolved = resolve(pool.announced, self.color, pool.width, pool.height);
        let bytes = shader_params_for_format(resolved.matrix, pool.full_range, pool.pixel_format == PixelFormat::P010);
        self.gpu.queue.write_buffer(&self.params, 0, &bytes);
        resolved
    }

    /// Montre l'image de l'emplacement `slot` : attend sa fence au plus [`FENCE_TIMEOUT`] (C13), la dessine
    /// et la présente. L'image précédemment montrée est mise de côté pour être rendue (`take_releasable`).
    pub fn show(&mut self, slot: u32, fence_val: u64) -> Result<Presented, RenderError> {
        self.check_device()?;
        let pool = self.hold.active.as_ref().ok_or(RenderError::SlotOutOfPool { slot, pool_len: 0 })?;
        let index = check_slot(slot, pool.slots.len())?;
        d3d::wait_fence(&pool.fence, fence_val, self.fence_timeout, &mut self.event)?;
        let (presented, done) = self.draw(DrawSource::Active(index))?;
        let (old_held, old_pool) = self.hold.on_show(presented, Held { slot, fence_val, done });
        if let Some(old) = old_held {
            self.retired.push(old);
        }
        if let Some(old_pool) = old_pool {
            self.gpu.device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| gpu_error("attente du GPU", e))?;
            drop(old_pool);
        }
        Ok(presented)
    }

    /// Dernière valeur de fence atteinte par le GPU, sans attendre : le principal la donne à `Child::fence_signaled`
    /// dès l'arrivée d'un `FrameReady`, pour que le délai de C13 ne court pas pendant qu'une image attend sa
    /// présentation (pause). `None` sans pool importé, ou si le périphérique est retiré.
    pub fn fence_completed(&self) -> Option<u64> {
        let value = d3d::completed_value(&self.hold.active.as_ref()?.fence);
        (value != u64::MAX).then_some(value)
    }

    /// Redessine l'image courante (redimensionnement, fenêtre exposée, pause), ou du noir s'il n'y en a pas.
    pub fn redraw(&mut self) -> Result<Presented, RenderError> {
        self.check_device()?;
        let source = match self.hold.redraw_source() {
            Some((_, held, true)) => DrawSource::Active(held.slot as usize),
            Some((_, held, false)) => DrawSource::Preserved(held.slot as usize),
            None => DrawSource::Black,
        };
        let (presented, done) = self.draw(source)?;
        if presented == Presented::Yes
            && let Some(held) = self.hold.current_or_preserved_mut()
        {
            // Les lectures se terminent dans l'ordre de la file : la dernière soumission suffit.
            held.done = done;
        }
        Ok(presented)
    }

    /// Nouvelle taille de la surface, en pixels physiques ; sans effet à taille nulle (fenêtre réduite).
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), RenderError> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        if let Some(s) = self.surface.as_mut()
            && (s.config.width, s.config.height) != (width, height)
        {
            (s.config.width, s.config.height) = (width, height);
            s.surface.configure(&self.gpu.device, &s.config);
        }
        self.redraw().map(drop)
    }

    /// Emplacements dont le GPU a fini de lire la texture : à rendre au décodeur (`FrameRelease`).
    pub fn take_releasable(&mut self) -> Result<Vec<Release>, RenderError> {
        self.check_device()?;
        self.gpu.device.poll(wgpu::PollType::Poll).map_err(|e| gpu_error("sondage du GPU", e))?;
        let mut out = Vec::new();
        self.retired.retain(|h| {
            let done = h.done.load(Ordering::Acquire);
            if done {
                out.push(Release { slot: h.slot, fence_val: h.fence_val });
            }
            !done
        });
        Ok(out)
    }

    /// À appeler **avant** d'émettre l'`Open` d'un seek (`docs/IPC.md`) : attend la fin de tout rendu en cours,
    /// puis oublie les images du pool actif, que le fils peut réécrire dès qu'il traite l'`Open`. Hors recyclage,
    /// l'écran reste noir jusqu'à la première image de la nouvelle époque ; pendant un recyclage, l'image
    /// préservée de l'ancien fils reste affichée jusqu'à la première présentation réelle du nouveau fils.
    pub fn quiesce_for_seek(&mut self) -> Result<(), RenderError> {
        self.check_device()?;
        self.gpu.device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| gpu_error("attente du GPU", e))?;
        self.hold.clear_current();
        self.retired.clear();
        self.redraw().map(drop)
    }

    /// Prépare un recyclage de `utsushi-decode` : garde l'ancien pool et la dernière image montrée affichables
    /// jusqu'à la première image du nouveau fils (`show`), sans écran noir ni clignotement.
    pub fn prepare_recycle(&mut self) -> Result<(), RenderError> {
        self.check_device()?;
        self.gpu.device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| gpu_error("attente du GPU", e))?;
        self.retired.clear();
        self.hold.prepare_recycle();
        Ok(())
    }

    /// Abandonne le pool (fin de session ou nouveau fichier) : le prochain `import_pool` est permis.
    pub fn release_pool(&mut self) -> Result<(), RenderError> {
        self.check_device()?;
        self.gpu.device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| gpu_error("attente du GPU", e))?;
        self.hold.release_pool();
        self.retired.clear();
        self.redraw().map(drop)
    }

    /// Relit l'image courante à la taille de la vidéo (vérification, tests) : la dessine hors écran avec le
    /// même pipeline, donc le même shader et la même matrice qu'à l'écran.
    pub fn capture(&mut self) -> Result<Capture, RenderError> {
        self.check_device()?;
        let pool = self.hold.active.as_ref().ok_or(RenderError::NothingToShow)?;
        let current = self.hold.current.as_ref().ok_or(RenderError::NothingToShow)?;
        let (width, height) = (pool.width, pool.height);
        let bytes_per_row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let readback = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("relecture"),
            size: u64::from(bytes_per_row) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let view = pool.target.create_view(&Default::default());
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        self.encode_pass(
            &mut encoder,
            &view,
            Some(Rect { x: 0, y: 0, width, height }),
            Some(&pool.slots[current.slot as usize].bind_group),
        );
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &pool.target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        self.gpu.queue.submit([encoder.finish()]);
        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.wait_capture_readback(&rx)?;
        let mapped = slice.get_mapped_range().map_err(|e| gpu_error("relecture", e))?;
        let mut bgra = Vec::with_capacity((width * height * 4) as usize);
        for row in mapped.chunks(bytes_per_row as usize).take(height as usize) {
            bgra.extend_from_slice(&row[..(width * 4) as usize]);
        }
        drop(mapped);
        readback.unmap();
        self.take_gpu_error()?;
        Ok(Capture { width, height, bgra })
    }

    /// Relit l'image affichee (y compris preservee pendant un recyclage) a la taille d'origine corrigee du ratio
    /// d'affichage (SAR), avec les couleurs vues a l'ecran, sans sous-titres ni interface. Borne les dimensions avant
    /// toute allocation.
    pub fn capture_display(&mut self) -> Result<Capture, RenderError> {
        self.check_device()?;
        let (pool, held, is_active) = self.hold.redraw_source().ok_or(RenderError::NothingToShow)?;
        let aspect =
            if is_active { self.hold.display_aspect } else { self.hold.preserved.as_ref().and_then(|p| p.aspect) };
        let (width, height) = crate::geometry::capture_dimensions(pool.width, pool.height, aspect)
            .ok_or_else(|| RenderError::Gpu("dimensions de capture hors bornes".into()))?;
        let max_dim = self.gpu.device.limits().max_texture_dimension_2d;
        if width > max_dim || height > max_dim {
            return Err(RenderError::Gpu("dimensions de capture superieures aux limites du GPU".into()));
        }
        let owned_target = if width != pool.width || height != pool.height {
            Some(self.gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("capture-affichage"),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: OUTPUT_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            }))
        } else {
            None
        };
        let target = owned_target.as_ref().unwrap_or(&pool.target);
        let bytes_per_row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let readback = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("relecture-affichage"),
            size: u64::from(bytes_per_row) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let view = target.create_view(&Default::default());
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        self.encode_pass(
            &mut encoder,
            &view,
            Some(Rect { x: 0, y: 0, width, height }),
            Some(&pool.slots[held.slot as usize].bind_group),
        );
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        self.gpu.queue.submit([encoder.finish()]);
        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.wait_capture_readback(&rx)?;
        let mapped = slice.get_mapped_range().map_err(|e| gpu_error("relecture", e))?;
        let mut bgra = Vec::with_capacity((width as usize) * (height as usize) * 4);
        for row in mapped.chunks(bytes_per_row as usize).take(height as usize) {
            bgra.extend_from_slice(&row[..(width as usize) * 4]);
        }
        drop(mapped);
        readback.unmap();
        self.take_gpu_error()?;
        Ok(Capture { width, height, bgra })
    }

    /// Détruit le périphérique : simule une perte (test de l'erreur lisible).
    #[doc(hidden)]
    pub fn destroy_device_for_test(&self) {
        self.gpu.device.destroy();
    }

    /// Retire le périphérique D3D12 de ce processus, comme après une réinitialisation du pilote (tests) : le pilote
    /// et les autres programmes ne sont pas touchés.
    #[doc(hidden)]
    pub fn remove_device_for_test(&self) {
        self.gpu.remove_for_test();
    }

    /// Vrai si le périphérique est perdu : ce rendu ne montrera plus rien, il faut le détruire puis en créer un autre.
    pub fn is_device_lost(&self) -> bool {
        self.gpu.lost().is_some()
    }

    fn check_device(&self) -> Result<(), RenderError> {
        match self.gpu.lost() {
            Some(why) => Err(RenderError::DeviceLost(why)),
            None => self.take_gpu_error(),
        }
    }

    fn take_gpu_error(&self) -> Result<(), RenderError> {
        match self.gpu.faults.take_error() {
            Some(why) => Err(RenderError::Gpu(why)),
            None => Ok(()),
        }
    }

    /// Attend la fin du transfert GPU et la mise en memoire dans un seul budget total (`CAPTURE_GPU_TIMEOUT`),
    /// en verifiant l'erreur GPU en cas d'expiration.
    fn wait_capture_readback(
        &self,
        rx: &std::sync::mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
    ) -> Result<(), RenderError> {
        wait_capture_readback_with(
            CAPTURE_GPU_TIMEOUT,
            |timeout| {
                self.gpu.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(timeout) }).map(drop)
            },
            rx,
            || self.check_device(),
        )
    }

    /// Fixe le ratio d'affichage de la vidéo (calculé par `display_aspect`) ; la capture garde la taille décodée.
    pub fn set_display_aspect(&mut self, aspect: (u32, u32)) {
        self.hold.set_display_aspect(aspect);
    }

    /// Dessine `source` (ou du noir) sur la surface. Sans surface : rien à dessiner, la lecture est immédiate.
    fn draw(&mut self, source: DrawSource) -> Result<(Presented, Arc<AtomicBool>), RenderError> {
        let finished = || Arc::new(AtomicBool::new(true));
        let Some(surface) = self.surface.as_ref() else {
            return Ok((Presented::Yes, finished()));
        };
        let frame = match surface.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                // Surface périmée (changement d'écran, mode d'affichage) : une seule reconfiguration.
                surface.surface.configure(&self.gpu.device, &surface.config);
                match surface.surface.get_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
                    _ => return Ok((Presented::Skipped, finished())),
                }
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return Ok((Presented::Skipped, finished()));
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                return Err(RenderError::Gpu("surface invalide".into()));
            }
        };
        let (bind_group, viewport) = match self.hold.resolve_draw(source) {
            Some(target) => {
                let aspect = target.aspect.unwrap_or((target.pool.width, target.pool.height));
                (
                    Some(&target.pool.slots[target.slot].bind_group),
                    fit_rect(aspect.0, aspect.1, surface.config.width, surface.config.height),
                )
            }
            None => (None, None),
        };
        let view = frame.texture.create_view(&Default::default());
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        self.encode_pass(&mut encoder, &view, viewport, bind_group);
        self.gpu.queue.submit([encoder.finish()]);
        let done = Arc::new(AtomicBool::new(false));
        let signal = done.clone();
        self.gpu.queue.on_submitted_work_done(move || signal.store(true, Ordering::Release));
        drop(view);
        self.gpu.queue.present(frame);
        self.take_gpu_error()?;
        Ok((Presented::Yes, done))
    }

    /// Une passe : fond noir, puis la vidéo dans `viewport` (bandes noires autour, C7).
    fn encode_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        viewport: Option<Rect>,
        bind_group: Option<&wgpu::BindGroup>,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if let (Some(r), Some(bind_group)) = (viewport, bind_group) {
            pass.set_viewport(r.x as f32, r.y as f32, r.width as f32, r.height as f32, 0.0, 1.0);
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}

fn create_surface(instance: &wgpu::Instance, window: &WindowTarget) -> Result<wgpu::Surface<'static>, RenderError> {
    use wgpu::rwh::{RawDisplayHandle, RawWindowHandle, Win32WindowHandle, WindowsDisplayHandle};
    let handle = Win32WindowHandle::new(
        NonZeroIsize::new(window.hwnd).ok_or_else(|| RenderError::Gpu("fenêtre de la vidéo nulle".into()))?,
    );
    // SAFETY : le contrat de `WindowTarget::from_hwnd` impose une fenêtre vivante qui survit au rendu.
    #[allow(unsafe_code)]
    unsafe {
        instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(RawDisplayHandle::Windows(WindowsDisplayHandle::new())),
            raw_window_handle: RawWindowHandle::Win32(handle),
        })
    }
    .map_err(|e| gpu_error("surface", e))
}

/// Attend `poll` puis `rx` dans un seul budget total `timeout`, et verifie l'erreur GPU avant de remonter
/// l'erreur de delai.
fn wait_capture_readback_with<FPoll, FCheck, E>(
    timeout: Duration,
    poll: FPoll,
    rx: &std::sync::mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
    mut check_gpu: FCheck,
) -> Result<(), RenderError>
where
    FPoll: FnOnce(Duration) -> Result<(), E>,
    FCheck: FnMut() -> Result<(), RenderError>,
    E: std::fmt::Display,
{
    let started = Instant::now();
    if let Err(err) = poll(timeout) {
        check_gpu()?;
        return Err(gpu_error("attente du GPU", err));
    }
    let remaining = timeout.checked_sub(started.elapsed()).unwrap_or(Duration::ZERO);
    match rx.recv_timeout(remaining) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => {
            check_gpu()?;
            Err(gpu_error("relecture", err))
        }
        Err(err) => {
            check_gpu()?;
            Err(gpu_error("relecture", err))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_shown_frame_when_pool_reimported_for_recycle_then_old_frame_stays_visible_until_new_frame_shown() {
        let mut hold: PoolHold<&str, u32> = PoolHold::default();
        hold.import_pool("pool1");
        let retired = hold.on_show(Presented::Yes, 7);
        assert!(retired.0.is_none() && retired.1.is_none());
        assert_eq!(hold.redraw_source(), Some((&"pool1", &7, true)));

        // Recyclage : l'ancien pool est préservé et le nouveau pool est importé.
        assert!(hold.prepare_recycle().is_none());
        hold.import_pool("pool2");
        assert_eq!(
            hold.redraw_source(),
            Some((&"pool1", &7, false)),
            "l'ancienne image reste affichée sans écran noir"
        );

        // La 1re image du nouveau fils est montrée : l'ancien pool est enfin libéré.
        let (old_held, old_pool) = hold.on_show(Presented::Yes, 2);
        assert!(old_held.is_none());
        assert_eq!(old_pool, Some("pool1"));
        assert_eq!(hold.redraw_source(), Some((&"pool2", &2, true)));
    }

    #[test]
    fn given_recycled_pool_when_show_is_skipped_then_preserved_pool_stays_until_presented() {
        let mut hold: PoolHold<&str, u32> = PoolHold::default();
        hold.import_pool("pool1");
        hold.on_show(Presented::Yes, 7);
        hold.prepare_recycle();
        hold.import_pool("pool2");

        // Fenêtre occultée ou délai dépassé : `show` n'a rien présenté, l'ancien pool reste en place et l'image
        // sautée n'est pas consommée ni rendue (le moteur la garde en file pour le prochain redessin).
        let (retired_skipped, old_pool) = hold.on_show(Presented::Skipped, 1);
        assert_eq!(retired_skipped, None);
        assert_eq!(old_pool, None);
        assert_eq!(hold.redraw_source(), Some((&"pool1", &7, false)));

        // Présentation réelle suivante : l'ancien pool est libéré et `redraw` bascule sur le nouveau.
        let (retired, old_pool) = hold.on_show(Presented::Yes, 2);
        assert_eq!(retired, None);
        assert_eq!(old_pool, Some("pool1"));
        assert_eq!(hold.redraw_source(), Some((&"pool2", &2, true)));
    }

    #[test]
    fn given_preserved_pool_when_quiesced_for_seek_then_preserved_stays_and_release_pool_clears_to_black() {
        let mut hold: PoolHold<&str, u32> = PoolHold::default();
        hold.import_pool("pool1");
        hold.on_show(Presented::Yes, 3);
        hold.prepare_recycle();
        hold.import_pool("pool2");
        hold.clear_current();
        assert_eq!(hold.redraw_source(), Some((&"pool1", &3, false)));

        let (active, preserved) = hold.release_pool();
        assert_eq!((active, preserved), (Some("pool2"), Some("pool1")));
        assert_eq!(hold.redraw_source(), None);
    }

    #[test]
    fn given_preserved_pool_with_aspect_a_when_new_pool_sets_aspect_b_then_preserved_redraw_keeps_aspect_a() {
        let mut hold: PoolHold<&str, u32> = PoolHold::default();
        hold.import_pool("pool1");
        hold.set_display_aspect((16, 9));
        hold.on_show(Presented::Yes, 7);

        hold.prepare_recycle();
        hold.import_pool("pool2");
        hold.set_display_aspect((4, 3));

        // Redessin avant la première image du nouveau fils : l'image préservée garde son propre ratio A.
        let source = match hold.redraw_source() {
            Some((_, &slot, false)) => DrawSource::Preserved(slot as usize),
            other => panic!("attendait la source préservée, reçu {other:?}"),
        };
        assert_eq!(hold.resolve_draw(source), Some(DrawTarget { pool: &"pool1", slot: 7, aspect: Some((16, 9)) }));

        // Dès que la première image du nouveau fils est présentée, Active utilise le ratio B.
        hold.on_show(Presented::Yes, 2);
        let source = match hold.redraw_source() {
            Some((_, &slot, true)) => DrawSource::Active(slot as usize),
            other => panic!("attendait la source active, reçu {other:?}"),
        };
        assert_eq!(hold.resolve_draw(source), Some(DrawTarget { pool: &"pool2", slot: 2, aspect: Some((4, 3)) }));
    }

    #[test]
    #[ignore = "GPU matériel requis"]
    fn a3_given_gpu_without_p010_when_importing_p010_pool_then_typed_error_and_usable() {
        let mut r = Renderer::new(RendererConfig::default(), None).expect("GPU matériel");
        r.gpu.p010_supported = false;
        let fake_p010 = PoolInit {
            epoch: 1,
            luid: r.luid(),
            width: 64,
            height: 64,
            matrix: ColorMatrix::Bt709,
            full_range: false,
            pixel_format: PixelFormat::P010,
            sar: None,
            rotation: utsushi_ipc::Rotation::Deg0,
            handles: vec![0x100, 0x104],
            fence: 0x108,
            decoder: "Test".into(),
        };
        let err = r.import_pool(&fake_p010, SourceProcess::Current).unwrap_err();
        assert!(
            matches!(err, RenderError::GpuSharingUnsupported(_)),
            "A3 attendu GpuSharingUnsupported, obtenu {err:?}"
        );
        assert!(r.gpu.faults.lost().is_none());
        assert!(r.gpu.faults.take_error().is_none());
    }

    #[test]
    fn point_3_delai_gpu_budget_total_unique_et_erreur_gpu_verifiee_a_expiration() {
        use std::sync::mpsc;

        // 1. Budget total unique : si `poll` consomme 45 ms sur un budget de 60 ms et que `rx` ne repond jamais,
        // `recv_timeout` ne dispose que du reliquat (~15 ms), pas d'un nouveau budget complet de 60 ms.
        let (_tx, rx) = mpsc::channel::<Result<(), wgpu::BufferAsyncError>>();
        let budget = Duration::from_millis(60);
        let t0 = Instant::now();
        let err = wait_capture_readback_with(
            budget,
            |_timeout| {
                std::thread::sleep(Duration::from_millis(45));
                Ok::<(), &str>(())
            },
            &rx,
            || Ok(()),
        )
        .unwrap_err();
        let elapsed = t0.elapsed();
        assert!(matches!(err, RenderError::Gpu(_)), "attendu RenderError::Gpu, recu {err:?}");
        assert!(
            elapsed < Duration::from_millis(105),
            "budget total unique attendu (~60 ms), obtenu {elapsed:?} (double delai ?)"
        );

        // 2. A l'expiration du `poll`, si une erreur GPU est presente, elle prime sur l'erreur de delai.
        let (_tx2, rx2) = mpsc::channel::<Result<(), wgpu::BufferAsyncError>>();
        let err2 = wait_capture_readback_with(
            Duration::from_millis(10),
            |_| Err("timeout".to_string()),
            &rx2,
            || Err(RenderError::DeviceLost("perte GPU simulee".into())),
        )
        .unwrap_err();
        assert!(
            matches!(err2, RenderError::DeviceLost(ref msg) if msg == "perte GPU simulee"),
            "l'erreur GPU doit primer a l'expiration du poll : {err2:?}"
        );

        // 3. A l'expiration de `recv_timeout`, si une erreur GPU est presente, elle prime aussi.
        let (_tx3, rx3) = mpsc::channel::<Result<(), wgpu::BufferAsyncError>>();
        let err3 = wait_capture_readback_with(
            Duration::from_millis(10),
            |_| Ok::<(), &str>(()),
            &rx3,
            || Err(RenderError::Gpu("faute validation GPU".into())),
        )
        .unwrap_err();
        assert!(
            matches!(err3, RenderError::Gpu(ref msg) if msg == "faute validation GPU"),
            "l'erreur GPU doit primer a l'expiration de recv_timeout : {err3:?}"
        );
    }
}
