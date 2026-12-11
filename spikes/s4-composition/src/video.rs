//! Lecteur video commun aux deux options. Adapte de `spikes/s2-gpu/src/play.rs` (State::new, init_pool, render,
//! release_oldest) : le peripherique wgpu vient de l'appelant (celui de Slint pour l'option a, le notre pour la b),
//! et l'affichage est cadence sur le temps (pts) au lieu d'un `loop` de mesure.
use crate::ipc::{Msg, PoolInit};
use crate::pattern::Matrix;
use crate::{sys, Res};
use std::collections::VecDeque;
use std::future::Future;
use std::os::windows::io::AsRawHandle;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use wgpu::hal::api::Dx12;
use windows::core::Interface;
use windows::Win32::Foundation::{CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
use windows::Win32::Graphics::Direct3D12::{ID3D12Fence, ID3D12Resource};
use windows::Win32::System::Threading::GetCurrentProcess;

pub fn block_on<F: Future>(f: F) -> F::Output {
    struct W(std::thread::Thread);
    impl std::task::Wake for W {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = std::task::Waker::from(Arc::new(W(std::thread::current())));
    let mut cx = std::task::Context::from_waker(&waker);
    let mut f = std::pin::pin!(f);
    loop {
        if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::park();
    }
}

pub struct Gpu {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub luid: u64,
}

fn luid_of(a: &wgpu::Adapter) -> u64 {
    // SAFETY : `as_hal` rend la reference DX12 de l'adaptateur, valide tant que `a` l'est ; lecture seule.
    unsafe {
        a.as_hal::<Dx12>()
            .and_then(|h| h.raw_adapter().GetDesc().ok())
            .map(|d| (u64::from(d.AdapterLuid.HighPart as u32) << 32) | u64::from(d.AdapterLuid.LowPart))
            .unwrap_or(0)
    }
}

pub fn new_instance() -> wgpu::Instance {
    wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    })
}

impl Gpu {
    /// Meme choix d'adaptateur que S2 : le premier GPU discret, sinon le premier materiel.
    pub fn new(instance: wgpu::Instance) -> Res<Gpu> {
        let mut adapters: Vec<_> = block_on(instance.enumerate_adapters(wgpu::Backends::DX12))
            .into_iter()
            .filter(|a| a.get_info().device_type != wgpu::DeviceType::Cpu)
            .collect();
        let pick = adapters.iter().position(|a| a.get_info().device_type == wgpu::DeviceType::DiscreteGpu).unwrap_or(0);
        if pick >= adapters.len() {
            return Err("aucun adaptateur DX12".into());
        }
        let adapter = adapters.swap_remove(pick);
        if !adapter.features().contains(wgpu::Features::TEXTURE_FORMAT_NV12) {
            return Err("l'adaptateur n'expose pas TEXTURE_FORMAT_NV12".into());
        }
        let luid = luid_of(&adapter);
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_features: wgpu::Features::TEXTURE_FORMAT_NV12,
            ..Default::default()
        }))?;
        Ok(Gpu { instance, adapter, device, queue, luid })
    }
}

struct Pool {
    binds: Vec<wgpu::BindGroup>,
    _textures: Vec<wgpu::Texture>,
    fence: ID3D12Fence,
}

enum Ev {
    Msg(Msg),
    Closed,
}

/// Resultats de mesure, imprimes par `play`.
#[derive(Default, Clone)]
pub struct Stats {
    pub frames: u64,
    pub dropped: u64,
    pub first: Option<Instant>,
    pub last: Option<Instant>,
    cpu0: (f64, f64),
    pub cpu_parent_pct: f64,
    pub cpu_child_pct: f64,
    pub lost: bool,
}

pub struct Video {
    device: wgpu::Device,
    queue: wgpu::Queue,
    luid: u64,
    out_format: wgpu::TextureFormat,
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    params: wgpu::Buffer,
    child: Child,
    stdin: ChildStdin,
    rx: mpsc::Receiver<Ev>,
    pool: Option<Pool>,
    /// Texture propre (option a) : l'image est rendue dedans puis montree a Slint ; sinon on rend dans la cible donnee.
    own_target: bool,
    pub target: Option<wgpu::Texture>,
    pub size: Option<(u32, u32)>,
    pending: VecDeque<(u32, u64, i64)>,
    inflight: VecDeque<(u32, u64, wgpu::SubmissionIndex)>,
    t0: Option<Instant>,
    eos: bool,
    pub stats: Stats,
}

impl Video {
    pub fn start(gpu: &Gpu, file: &str, loops: u32, out_format: wgpu::TextureFormat, own_target: bool) -> Res<Video> {
        let device = gpu.device.clone();
        let module = device.create_shader_module(wgpu::include_wgsl!("../../s2-gpu/src/shader.wgsl"));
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
                targets: &[Some(out_format.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut child = Command::new(std::env::current_exe()?)
            .args(["decode", "--file", file, "--luid", &format!("{:x}", gpu.luid), "--pool", "5"])
            .args(["--loops", &loops.to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let (stdin, mut stdout) = (child.stdin.take().ok_or("stdin")?, child.stdout.take().ok_or("stdout")?);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(Some((m, _))) = Msg::read(&mut stdout) {
                if tx.send(Ev::Msg(m)).is_err() {
                    return;
                }
            }
            let _ = tx.send(Ev::Closed);
        });
        Ok(Video {
            device,
            queue: gpu.queue.clone(),
            luid: gpu.luid,
            out_format,
            pipeline,
            sampler,
            params,
            child,
            stdin,
            rx,
            pool: None,
            own_target,
            target: None,
            size: None,
            pending: VecDeque::new(),
            inflight: VecDeque::new(),
            t0: None,
            eos: false,
            stats: Stats::default(),
        })
    }

    pub fn child_handle(&self) -> HANDLE {
        HANDLE(self.child.as_raw_handle())
    }

    fn handle(&mut self, ev: Ev) -> Res<()> {
        match ev {
            Ev::Msg(Msg::PoolInit(p)) => self.init_pool(p)?,
            Ev::Msg(Msg::FrameReady { slot, fence_val, pts_us }) => self.pending.push_back((slot, fence_val, pts_us)),
            Ev::Msg(Msg::Eos { .. }) => self.eos = true,
            Ev::Msg(Msg::FrameRelease { .. }) => return Err("FrameRelease inattendu".into()),
            Ev::Closed => {
                if !self.eos {
                    self.stats.lost = true;
                }
                self.eos = true;
            }
        }
        Ok(())
    }

    /// Absorbe les messages du fils. Bloque au plus `wait`, ecourte si une image arrive a echeance plus tot.
    pub fn pump(&mut self, wait: Duration) -> Res<()> {
        let wait = self.until_due().map_or(wait, |d| d.min(wait));
        if !wait.is_zero() {
            match self.rx.recv_timeout(wait) {
                Ok(ev) => self.handle(ev)?,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => self.eos = true,
            }
        }
        while let Ok(ev) = self.rx.try_recv() {
            self.handle(ev)?;
        }
        Ok(())
    }

    fn elapsed_us(&self, now: Instant) -> i64 {
        self.t0.map_or(0, |t| now.saturating_duration_since(t).as_micros() as i64)
    }

    /// Delai avant l'echeance de la premiere image en attente (`None` : aucune image).
    fn until_due(&self) -> Option<Duration> {
        let (_, _, pts) = *self.pending.front()?;
        let late = pts - self.elapsed_us(Instant::now());
        Some(Duration::from_micros(late.max(0) as u64))
    }

    pub fn finished(&self) -> bool {
        self.eos && self.pending.is_empty()
    }

    /// Jette les images en retard (jamais rendues) puis dit si l'image de tete est a echeance.
    pub fn due(&mut self) -> Res<bool> {
        let now = Instant::now();
        let t0 = *self.t0.get_or_insert(now);
        let el = now.saturating_duration_since(t0).as_micros() as i64;
        while self.pending.len() >= 2 && self.pending[1].2 <= el {
            let (slot, fence_val, _) = self.pending.pop_front().ok_or("file vide")?;
            self.stats.dropped += 1;
            // Image jamais soumise au GPU : on peut la rendre tout de suite au fils.
            let _ = Msg::FrameRelease { slot, fence_val }.write(&mut self.stdin);
        }
        Ok(self.pending.front().is_some_and(|f| f.2 <= el))
    }

    /// Rend l'image de tete (qui doit etre a echeance) dans `view`, ou dans la texture propre.
    pub fn render(&mut self, view: Option<&wgpu::TextureView>) -> Res<()> {
        let (slot, val, _) = self.pending.pop_front().ok_or("aucune image")?;
        let pool = self.pool.as_ref().ok_or("FrameReady avant PoolInit")?;
        // SAFETY : `as_raw` donne la file D3D12 reelle de wgpu ; `Wait` est enfile avant le `submit` suivant.
        unsafe {
            let q = self.queue.as_hal::<Dx12>().ok_or("pas de file DX12")?;
            q.as_raw().Wait(&pool.fence, val)?;
        }
        let own_view = self.target.as_ref().map(|t| t.create_view(&Default::default()));
        let view = view.or(own_view.as_ref()).ok_or("pas de cible")?;
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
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
            rp.set_pipeline(&self.pipeline);
            rp.set_bind_group(0, &pool.binds[slot as usize], &[]);
            rp.draw(0..3, 0..1);
        }
        let idx = self.queue.submit([enc.finish()]);
        let now = Instant::now();
        self.stats.frames += 1;
        self.stats.last = Some(now);
        if self.stats.first.is_none() {
            self.stats.first = Some(now);
            self.stats.cpu0 = (
                sys::cpu_seconds(unsafe { GetCurrentProcess() }),
                sys::cpu_seconds(HANDLE(self.child.as_raw_handle())),
            );
        }
        self.inflight.push_back((slot, val, idx));
        while self.inflight.len() > 2 {
            self.release_oldest()?;
        }
        Ok(())
    }

    fn release_oldest(&mut self) -> Res<()> {
        let Some((slot, val, idx)) = self.inflight.pop_front() else {
            return Ok(());
        };
        self.device.poll(wgpu::PollType::Wait { submission_index: Some(idx), timeout: None })?;
        // Le fils peut etre deja termine : l'echec d'ecriture n'est pas une erreur.
        let _ = Msg::FrameRelease { slot, fence_val: val }.write(&mut self.stdin);
        Ok(())
    }

    /// Arret propre : libere les images en vol, ferme le tube, attend le fils, calcule le CPU depuis la 1re image.
    pub fn finish(mut self) -> Res<Stats> {
        let wall = match (self.stats.first, self.stats.last) {
            (Some(a), Some(b)) => b.duration_since(a).as_secs_f64().max(1e-9),
            _ => 1e-9,
        };
        let (own, child) =
            (sys::cpu_seconds(unsafe { GetCurrentProcess() }), sys::cpu_seconds(HANDLE(self.child.as_raw_handle())));
        self.stats.cpu_parent_pct = (own - self.stats.cpu0.0) / wall * 100.0;
        self.stats.cpu_child_pct = (child - self.stats.cpu0.1) / wall * 100.0;
        while !self.inflight.is_empty() {
            self.release_oldest()?;
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        Ok(self.stats)
    }

    /// Importe le pool annonce par le fils (voir S2 `init_pool`, sans la cible de verification).
    fn init_pool(&mut self, p: PoolInit) -> Res<()> {
        if p.luid != self.luid {
            return Err(format!("partage refuse : LUID du fils {:x} different de {:x}", p.luid, self.luid).into());
        }
        let matrix = match p.matrix {
            1 => Matrix::Bt601,
            2 => Matrix::Bt709,
            _ if p.height >= 720 => Matrix::Bt709,
            _ => Matrix::Bt601,
        };
        let (kr, kb) = matrix.coeffs();
        let mut raw = Vec::new();
        for f in [kr, kb, if p.full_range { 1.0 } else { 0.0 }, 0.0f32] {
            raw.extend_from_slice(&f.to_le_bytes());
        }
        self.queue.write_buffer(&self.params, 0, &raw);
        let child = HANDLE(self.child.as_raw_handle());
        let size = wgpu::Extent3d { width: p.width, height: p.height, depth_or_array_layers: 1 };
        let desc = wgpu::TextureDescriptor {
            label: Some("pool"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::NV12,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        let layout = self.pipeline.get_bind_group_layout(0);
        let (mut textures, mut binds) = (Vec::new(), Vec::new());
        let fence_out: ID3D12Fence;
        // SAFETY : voir S2 `init_pool` : `DuplicateHandle` sur une poignee du fils que nous avons lance ;
        // `OpenSharedHandle` refuse tout ce qui n'est pas une ressource D3D partagee ; wgpu devient proprietaire.
        unsafe {
            let hal_dev = self.device.as_hal::<Dx12>().ok_or("pas de device DX12")?;
            let dup = |h: u64| -> Res<HANDLE> {
                let mut out = HANDLE::default();
                DuplicateHandle(
                    child,
                    HANDLE(h as usize as *mut _),
                    GetCurrentProcess(),
                    &mut out,
                    0,
                    false,
                    DUPLICATE_SAME_ACCESS,
                )?;
                Ok(out)
            };
            let fh = dup(p.fence)?;
            let fence: ID3D12Fence = open_shared(&hal_dev, fh)?;
            let _ = CloseHandle(fh);
            fence_out = fence.clone();
            for h in &p.handles {
                let th = dup(*h)?;
                let res: ID3D12Resource = open_shared(&hal_dev, th)?;
                let _ = CloseHandle(th);
                let hal_tex = wgpu::hal::dx12::Device::texture_from_raw(
                    res,
                    wgpu::TextureFormat::NV12,
                    wgpu::TextureDimension::D2,
                    size,
                    1,
                    1,
                );
                let tex =
                    self.device.create_texture_from_hal::<Dx12>(hal_tex, &desc, wgpu::wgt::TextureUses::UNINITIALIZED);
                let plane = |aspect, format| {
                    tex.create_view(&wgpu::TextureViewDescriptor { aspect, format: Some(format), ..Default::default() })
                };
                let (vy, vc) = (
                    plane(wgpu::TextureAspect::Plane0, wgpu::TextureFormat::R8Unorm),
                    plane(wgpu::TextureAspect::Plane1, wgpu::TextureFormat::Rg8Unorm),
                );
                binds.push(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: None,
                    layout: &layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&vy) },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&vc) },
                        wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                        wgpu::BindGroupEntry { binding: 3, resource: self.params.as_entire_binding() },
                    ],
                }));
                textures.push(tex);
            }
        }
        if self.own_target {
            self.target = Some(self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("video-pour-slint"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.out_format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            }));
        }
        self.size = Some((p.width, p.height));
        self.pool = Some(Pool { binds, _textures: textures, fence: fence_out });
        Ok(())
    }
}

/// Ouvre une poignee NT de ressource ou de fence partagee cote D3D12.
unsafe fn open_shared<T: Interface>(dev: &wgpu::hal::dx12::Device, h: HANDLE) -> Res<T> {
    let mut out: Option<T> = None;
    dev.raw_device().OpenSharedHandle(h, &mut out)?;
    out.ok_or_else(|| "OpenSharedHandle sans resultat".into())
}
