//! Processus principal : lance le fils de decodage, duplique ses poignees, importe les textures
//! NV12 et la fence dans wgpu (DX12), attend la fence sur le GPU puis affiche. Le CPU ne touche
//! jamais un pixel ; seul le mode `--verify` relit l'image rendue (hors mesure) pour la controler.
use crate::ipc::{Msg, PoolInit};
use crate::pattern::{self, Matrix};
use crate::{flag, opt, sys, Res};
use std::collections::VecDeque;
use std::future::Future;
use std::io::Write;
use std::os::windows::io::AsRawHandle;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use wgpu::hal::api::Dx12;
use windows::core::Interface;
use windows::Win32::Foundation::{CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
use windows::Win32::Graphics::Direct3D12::{ID3D12Fence, ID3D12Resource};
use windows::Win32::System::Threading::GetCurrentProcess;

struct Cfg {
    file: String,
    pool: usize,
    loops: u32,
    window: bool,
    paced: bool,
    verify: bool,
    adapter: Option<usize>,
    child_luid: Option<u64>,
    kill_after: Option<u64>,
    cpu_readback: bool,
    no_fence: bool,
    reopen: bool,
    matrix: Option<u8>,
}

enum Ev {
    Msg(Msg, usize),
    Closed,
}

struct Pool {
    binds: Vec<wgpu::BindGroup>,
    _textures: Vec<wgpu::Texture>,
    fence: ID3D12Fence,
    target: wgpu::Texture,
    readback: wgpu::Buffer,
    bytes_per_row: u32,
    width: u32,
    height: u32,
}

/// Memoire privee et poignees du fils, puis du principal.
type Mem = (u64, u32, u64, u32);

#[derive(Default)]
struct Stats {
    frames: u64,
    ipc_bytes: usize,
    first: Option<Instant>,
    last: Option<Instant>,
    verify_bad: u64,
    mem_first: Option<Mem>,
    mem_last: Mem,
    cpu0: (f64, f64),
}

struct State {
    cfg: Cfg,
    device: wgpu::Device,
    queue: wgpu::Queue,
    luid: u64,
    surface: Option<(wgpu::Surface<'static>, wgpu::SurfaceConfiguration)>,
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    params: wgpu::Buffer,
    child: Child,
    stdin: ChildStdin,
    rx: mpsc::Receiver<Ev>,
    pool: Option<Pool>,
    inflight: VecDeque<(u32, u64, wgpu::SubmissionIndex)>,
    stats: Stats,
    eos: Option<(u64, u32, u64)>,
    closed: bool,
    fatal: Option<String>,
}

fn block_on<F: Future>(f: F) -> F::Output {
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

fn luid_of(a: &wgpu::Adapter) -> u64 {
    // SAFETY : `as_hal` rend la reference DX12 de l'adaptateur, valide tant que `a` l'est ; lecture seule.
    unsafe {
        a.as_hal::<Dx12>()
            .and_then(|h| h.raw_adapter().GetDesc().ok())
            .map(|d| (u64::from(d.AdapterLuid.HighPart as u32) << 32) | u64::from(d.AdapterLuid.LowPart))
            .unwrap_or(0)
    }
}

pub fn run(args: &[String]) -> Res<()> {
    let cfg = Cfg {
        file: opt(args, "--file").ok_or("--file")?.to_string(),
        pool: opt(args, "--pool").unwrap_or("5").parse()?,
        loops: opt(args, "--loops").unwrap_or("1").parse()?,
        window: flag(args, "--window"),
        paced: flag(args, "--paced"),
        verify: flag(args, "--verify"),
        adapter: opt(args, "--adapter").map(str::parse).transpose()?,
        child_luid: opt(args, "--child-luid").map(|s| u64::from_str_radix(s, 16)).transpose()?,
        kill_after: opt(args, "--kill-after").map(str::parse).transpose()?,
        cpu_readback: flag(args, "--cpu-readback"),
        no_fence: flag(args, "--no-fence"),
        reopen: flag(args, "--reopen"),
        matrix: opt(args, "--matrix").map(|m| if m == "601" { 1 } else { 2 }),
    };
    if cfg.verify && cfg.loops != 1 {
        return Err("--verify exige --loops 1".into());
    }
    if cfg.window {
        use winit::event_loop::EventLoop;
        let mut app = App { cfg: Some(cfg), window: None, state: None, result: Ok(()) };
        EventLoop::new()?.run_app(&mut app)?;
        return app.result;
    }
    let mut st = State::new(cfg, None)?;
    while st.step(None)? {}
    st.finish()
}

impl State {
    fn new(cfg: Cfg, window: Option<Arc<winit::window::Window>>) -> Res<State> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::DX12,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let surface = window.map(|w| instance.create_surface(w)).transpose()?;
        let mut adapters: Vec<_> = block_on(instance.enumerate_adapters(wgpu::Backends::DX12))
            .into_iter()
            .filter(|a| a.get_info().device_type != wgpu::DeviceType::Cpu)
            .collect();
        for (i, a) in adapters.iter().enumerate() {
            let i_ = a.get_info();
            eprintln!("adaptateur {i} : {} ({:?}) LUID {:x}", i_.name, i_.device_type, luid_of(a));
        }
        let pick = cfg.adapter.unwrap_or_else(|| {
            adapters.iter().position(|a| a.get_info().device_type == wgpu::DeviceType::DiscreteGpu).unwrap_or(0)
        });
        if pick >= adapters.len() {
            return Err("--adapter hors limites".into());
        }
        let adapter = adapters.swap_remove(pick);
        let luid = luid_of(&adapter);
        if !adapter.features().contains(wgpu::Features::TEXTURE_FORMAT_NV12) {
            return Err("l'adaptateur n'expose pas TEXTURE_FORMAT_NV12".into());
        }
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_features: wgpu::Features::TEXTURE_FORMAT_NV12,
            ..Default::default()
        }))?;
        let surface = surface.map(|s| {
            let size = (960, 540);
            let mut c = s.get_default_config(&adapter, size.0, size.1).expect("surface incompatible");
            c.format = c.format.remove_srgb_suffix();
            c.view_formats.clear();
            c.present_mode = if cfg.paced { wgpu::PresentMode::Fifo } else { wgpu::PresentMode::AutoNoVsync };
            s.configure(&device, &c);
            (s, c)
        });
        let out_format = surface.as_ref().map_or(wgpu::TextureFormat::Rgba8Unorm, |(_, c)| c.format);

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

        let child_luid = cfg.child_luid.unwrap_or(luid);
        let mut child = Command::new(std::env::current_exe()?)
            .args([
                "decode",
                "--file",
                &cfg.file,
                "--luid",
                &format!("{child_luid:x}"),
                "--pool",
                &cfg.pool.to_string(),
                "--loops",
                &cfg.loops.to_string(),
            ])
            .args(if cfg.cpu_readback { vec!["--cpu-readback"] } else { vec![] })
            .args(if cfg.reopen { vec!["--reopen"] } else { vec![] })
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let (stdin, mut stdout) = (child.stdin.take().ok_or("stdin")?, child.stdout.take().ok_or("stdout")?);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(Some((m, n))) = Msg::read(&mut stdout) {
                if tx.send(Ev::Msg(m, n)).is_err() {
                    return;
                }
            }
            let _ = tx.send(Ev::Closed);
        });
        Ok(State {
            cfg,
            device,
            queue,
            luid,
            surface,
            pipeline,
            sampler,
            params,
            child,
            stdin,
            rx,
            pool: None,
            inflight: VecDeque::new(),
            stats: Stats::default(),
            eos: None,
            closed: false,
            fatal: None,
        })
    }

    /// Importe le pool annonce par le fils : duplication des poignees, ouverture D3D12, vues wgpu.
    fn init_pool(&mut self, p: PoolInit) -> Res<()> {
        if p.luid != self.luid {
            return Err(format!(
                "partage refuse : LUID du fils {:x} different de celui du principal {:x}",
                p.luid, self.luid
            )
            .into());
        }
        let matrix = match self.cfg.matrix.unwrap_or(p.matrix) {
            1 => Matrix::Bt601,
            2 => Matrix::Bt709,
            _ => {
                let m = if p.height >= 720 { Matrix::Bt709 } else { Matrix::Bt601 };
                eprintln!("matrice colorimetrique absente du flux : repli {m:?} (a signaler a l'utilisateur)");
                m
            }
        };
        let (kr, kb) = matrix.coeffs();
        let mut raw = Vec::new();
        for f in [kr, kb, if p.full_range { 1.0 } else { 0.0 }, 0.0f32] {
            raw.extend_from_slice(&f.to_le_bytes());
        }
        self.queue.write_buffer(&self.params, 0, &raw);
        eprintln!(
            "PoolInit : {}x{} x{} textures, matrice {matrix:?}, plage {}, decodeur : {}",
            p.width,
            p.height,
            p.handles.len(),
            if p.full_range { "complete" } else { "limitee" },
            p.decoder
        );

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
        // SAFETY : `DuplicateHandle` copie une poignee du fils (droit PROCESS_DUP_HANDLE : nous l'avons
        // lance) ; `OpenSharedHandle` n'accepte que des poignees de ressources D3D partagees, sinon erreur.
        // La ressource D3D12 recue est confiee a wgpu, qui en devient proprietaire.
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
            let bytes_per_row = (p.width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
            let target = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("cible"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: u64::from(bytes_per_row * p.height),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            self.pool = Some(Pool {
                binds,
                _textures: textures,
                fence,
                target,
                readback,
                bytes_per_row,
                width: p.width,
                height: p.height,
            });
        }
        Ok(())
    }

    /// Traite un evenement ; `Some(surface)` : cible de la fenetre. Renvoie `false` a la fin.
    fn step(&mut self, surface_view: Option<&wgpu::TextureView>) -> Res<bool> {
        if self.closed {
            return Ok(false);
        }
        let (slot, val, pts) = {
            match self.rx.recv_timeout(Duration::from_secs(20)) {
                Ok(Ev::Msg(m, n)) => {
                    self.stats.ipc_bytes += n;
                    match m {
                        Msg::PoolInit(p) => {
                            self.init_pool(p)?;
                            return Ok(true);
                        }
                        Msg::FrameReady { slot, fence_val, pts_us } => (slot, fence_val, pts_us),
                        Msg::Eos { frames, handles, vram } => {
                            self.eos = Some((frames, handles, vram));
                            return Ok(true);
                        }
                        Msg::FrameRelease { .. } => return Err("FrameRelease inattendu".into()),
                    }
                }
                Ok(Ev::Closed) => {
                    self.closed = true;
                    if self.eos.is_none() {
                        self.fatal = Some("processus de decodage perdu avant la fin du flux".into());
                    }
                    return Ok(false);
                }
                Err(_) => return Err("delai depasse en attente du decodeur".into()),
            }
        };
        let rec = Instant::now();
        if self.cfg.paced {
            let due = self.stats.first.unwrap_or(rec) + Duration::from_micros(pts.max(0) as u64);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
        }
        self.render(slot, val, rec, surface_view)?;
        Ok(true)
    }

    fn render(&mut self, slot: u32, val: u64, received: Instant, surface_view: Option<&wgpu::TextureView>) -> Res<()> {
        let pool = self.pool.as_ref().ok_or("FrameReady avant PoolInit")?;
        // Attente GPU sur la fence du fils : la copie du decodeur est finie avant notre lecture.
        // SAFETY : `as_raw` donne la file D3D12 reelle de wgpu ; `Wait` est enfile avant le `submit` suivant.
        unsafe {
            let q = self.queue.as_hal::<Dx12>().ok_or("pas de file DX12")?;
            if !self.cfg.no_fence {
                q.as_raw().Wait(&pool.fence, val)?;
            }
        }
        let target_view = pool.target.create_view(&Default::default());
        let view = surface_view.unwrap_or(&target_view);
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
        if self.cfg.verify {
            enc.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &pool.target,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &pool.readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(pool.bytes_per_row),
                        rows_per_image: Some(pool.height),
                    },
                },
                wgpu::Extent3d { width: pool.width, height: pool.height, depth_or_array_layers: 1 },
            );
        }
        let idx = self.queue.submit([enc.finish()]);
        self.stats.frames += 1;
        if self.stats.first.is_none() {
            self.stats.first = Some(received);
            self.stats.cpu0 = (
                sys::cpu_seconds(unsafe { GetCurrentProcess() }),
                sys::cpu_seconds(HANDLE(self.child.as_raw_handle())),
            );
        }
        if self.cfg.verify {
            self.device.poll(wgpu::PollType::Wait { submission_index: Some(idx.clone()), timeout: None })?;
            self.verify_frame()?;
        }
        self.inflight.push_back((slot, val, idx));
        while self.inflight.len() > 2 {
            self.release_oldest()?;
        }
        if let Some(n) = self.cfg.kill_after {
            if self.stats.frames == n {
                self.child.kill()?;
            }
        }
        if self.stats.frames % 50 == 30 || self.stats.mem_first.is_none() {
            let s = self.sample();
            self.stats.mem_first.get_or_insert(s);
            self.stats.mem_last = s;
        }
        Ok(())
    }

    fn sample(&self) -> Mem {
        {
            let (c, p) = (HANDLE(self.child.as_raw_handle()), unsafe { GetCurrentProcess() });
            (sys::private_bytes(c), sys::handle_count_of(c), sys::private_bytes(p), sys::handle_count_of(p))
        }
    }

    fn release_oldest(&mut self) -> Res<()> {
        let Some((slot, val, idx)) = self.inflight.pop_front() else {
            return Ok(());
        };
        self.device.poll(wgpu::PollType::Wait { submission_index: Some(idx), timeout: None })?;
        let now = Instant::now();
        self.stats.last = Some(now);
        // Le fils peut etre deja termine : l'echec d'ecriture n'est pas une erreur.
        let _ = Msg::FrameRelease { slot, fence_val: val }.write(&mut self.stdin);
        Ok(())
    }

    /// Relecture CPU de l'image rendue (verification seulement) : couleurs des barres et numero.
    fn verify_frame(&mut self) -> Res<()> {
        let pool = self.pool.as_ref().ok_or("pool")?;
        let slice = pool.readback.slice(..);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.device.poll(wgpu::PollType::wait_indefinitely())?;
        rx.recv()??;
        let data = slice.get_mapped_range()?;
        let px = |(x, y): (usize, usize)| {
            let o = y * pool.bytes_per_row as usize + x * 4;
            [data[o], data[o + 1], data[o + 2]]
        };
        let (w, h) = (pool.width as usize, pool.height as usize);
        let mut bad = false;
        for (i, want) in pattern::BARS.iter().enumerate() {
            let got = px(pattern::bar_center(w, h, i));
            bad |= got.iter().zip(want).any(|(g, w)| g.abs_diff(*w) > 14);
        }
        let n = (0..pattern::BITS).fold(0u32, |a, b| (a << 1) | u32::from(px(pattern::bit_center(w, h, b))[1] > 128));
        drop(data);
        pool.readback.unmap();
        if bad || n != (self.stats.frames - 1) as u32 {
            self.stats.verify_bad += 1;
            if self.stats.verify_bad <= 5 {
                eprintln!(
                    "verification : image {} lue avec le numero {n}, couleurs {}",
                    self.stats.frames - 1,
                    if bad { "fausses" } else { "justes" }
                );
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Res<()> {
        while !self.inflight.is_empty() {
            self.release_oldest()?;
        }
        drop(self.stdin);
        let status = self.child.wait()?;
        let s = &self.stats;
        let wall = match (s.first, s.last) {
            (Some(a), Some(b)) => b.duration_since(a).as_secs_f64(),
            _ => 0.0,
        };
        let child_cpu = sys::cpu_seconds(HANDLE(self.child.as_raw_handle()));
        let own_cpu = sys::cpu_seconds(unsafe { GetCurrentProcess() });
        let (m0, m1) = (s.mem_first.unwrap_or_default(), s.mem_last);
        let (cpu0_p, cpu0_c) = s.cpu0;
        let (dp, dc) = (own_cpu - cpu0_p, child_cpu - cpu0_c);
        let mb = |b: u64| b as f64 / 1048576.0;
        println!("RESULT frames={} wall_s={wall:.3} fps={:.1} cpu_parent_pct={:.1} cpu_child_pct={:.1} cpu_total_pct_of_one_core={:.1} \
            ipc_bytes_per_frame={:.0} child_mb={:.0}->{:.0} parent_mb={:.0}->{:.0} \
            child_handles={}->{} parent_handles={}->{} child_vram_mb={:.0} child_exit=\"{status}\" verify_bad={}",
            s.frames, s.frames as f64 / wall.max(1e-9), dp / wall.max(1e-9) * 100.0, dc / wall.max(1e-9) * 100.0, (dp + dc) / wall.max(1e-9) * 100.0,
            s.ipc_bytes as f64 / s.frames.max(1) as f64, mb(m0.0), mb(m1.0), mb(m0.2), mb(m1.2),
            m0.1, m1.1, m0.3, m1.3, self.eos.map_or(0.0, |e| mb(e.2)), s.verify_bad);
        std::io::stdout().flush()?;
        if let Some(f) = &self.fatal {
            println!("CHILD_LOST {f} (le principal est reste vivant apres {} images)", s.frames);
            return Ok(());
        }
        if s.verify_bad > 0 {
            return Err(format!("{} images fausses a la verification", s.verify_bad).into());
        }
        Ok(())
    }
}

/// Ouvre une poignee NT de ressource ou de fence partagee cote D3D12.
unsafe fn open_shared<T: Interface>(dev: &wgpu::hal::dx12::Device, h: HANDLE) -> Res<T> {
    let mut out: Option<T> = None;
    dev.raw_device().OpenSharedHandle(h, &mut out)?;
    out.ok_or_else(|| "OpenSharedHandle sans resultat".into())
}

struct App {
    cfg: Option<Cfg>,
    window: Option<Arc<winit::window::Window>>,
    state: Option<State>,
    result: Res<()>,
}

impl winit::application::ApplicationHandler for App {
    fn resumed(&mut self, el: &winit::event_loop::ActiveEventLoop) {
        let Some(cfg) = self.cfg.take() else { return };
        let attrs = winit::window::Window::default_attributes()
            .with_title("Utsushi S2 (spike)")
            .with_inner_size(winit::dpi::LogicalSize::new(960, 540));
        let made = el.create_window(attrs).map_err(Into::into).and_then(|w| {
            let w = Arc::new(w);
            self.window = Some(w.clone());
            State::new(cfg, Some(w))
        });
        match made {
            Ok(s) => self.state = Some(s),
            Err(e) => {
                self.result = Err(e);
                el.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        el: &winit::event_loop::ActiveEventLoop,
        _: winit::window::WindowId,
        ev: winit::event::WindowEvent,
    ) {
        match ev {
            winit::event::WindowEvent::CloseRequested => el.exit(),
            winit::event::WindowEvent::Resized(s) if s.width > 0 && s.height > 0 => {
                if let Some(st) = self.state.as_mut() {
                    if let Some((surf, c)) = st.surface.as_mut() {
                        c.width = s.width;
                        c.height = s.height;
                        surf.configure(&st.device, c);
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &winit::event_loop::ActiveEventLoop) {
        let Some(st) = self.state.as_mut() else {
            return;
        };
        el.set_control_flow(winit::event_loop::ControlFlow::Poll);
        let frame = match st.surface.as_ref().map(|(s, _)| s.get_current_texture()) {
            Some(wgpu::CurrentSurfaceTexture::Success(t)) | Some(wgpu::CurrentSurfaceTexture::Suboptimal(t)) => t,
            _ => return,
        };
        let view = frame.texture.create_view(&Default::default());
        match st.step(Some(&view)) {
            Ok(true) => st.queue.present(frame),
            Ok(false) => {
                // La texture de la fenetre doit disparaitre avant la surface qui la porte.
                drop(view);
                drop(frame);
                let st = self.state.take().expect("etat");
                self.result = st.finish();
                el.exit();
            }
            Err(e) => {
                self.result = Err(e);
                el.exit();
            }
        }
    }
}
