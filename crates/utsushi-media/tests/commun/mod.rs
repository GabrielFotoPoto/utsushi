//! Le principal de test : lance le vrai `utsushi-decode` avec le vrai superviseur (politiques strictes comprises),
//! ouvre les textures et la fence partagées par duplication de poignées depuis le fils (ce que fera 1.6), relit
//! les pixels pour les contrôler contre le motif de synthèse, et mesure la mémoire et les poignées du fils.
//!
//! Les vidéos sont générées par l'encodeur de Media Foundation dans un cache du dossier de build (aucun fichier
//! du dépôt, aucun média réel).
#![allow(dead_code, unsafe_code)]

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use std::os::windows::io::AsRawHandle;
use utsushi_ipc::{ErrorCode, Kind, Message, Peer, PoolInit, SeekMode};
use utsushi_media::Runtime;
use utsushi_media::synth::pattern::{self, BARS, Matrix};
use utsushi_media::synth::{Spec, generate};
use utsushi_process::{Child, ChildSpec, Event, Failure, Policies, SendError, Supervisor, Timeouts};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11Device1,
    ID3D11Device5, ID3D11DeviceContext, ID3D11Fence, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1, IDXGIFactory6,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    CreateEventW, GetProcessHandleCount, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
};
use windows::core::Interface;

/// Tolérance des couleurs de référence, en niveaux (celle du spike S2).
pub const COLOR_TOLERANCE: u8 = 14;
/// Attente maximale d'un événement du fils dans les tests.
pub const WAIT: Duration = Duration::from_secs(30);
/// Accès demandé à l'import d'une texture : lecture seule (`DXGI_SHARED_RESOURCE_READ`), jamais l'accès de la source.
pub const TEXTURE_ACCESS: u32 = utsushi_process::access::SHARED_TEXTURE_READ;
/// Accès demandé à l'import de la fence : lecture.
pub const FENCE_ACCESS: u32 = utsushi_process::access::SHARED_FENCE_READ;

// --- Vidéos de synthèse ------------------------------------------------------------------------

/// Chemin de la vidéo décrite par `spec`, générée au premier besoin et gardée dans le dossier de build.
pub fn video(spec: Spec) -> PathBuf {
    static GENERATION: Mutex<()> = Mutex::new(());
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("utsushi-media-videos");
    let path = dir.join(spec.file_name());
    let _guard = GENERATION.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if path.exists() {
        return path;
    }
    std::fs::create_dir_all(&dir).expect("dossier des vidéos de synthèse");
    // L extension reste .mp4 : l encodeur de Media Foundation choisit le conteneur d apres elle.
    let partial = dir.join(format!("partial-{}-{}", std::process::id(), spec.file_name()));
    let _runtime = Runtime::start().expect("Media Foundation");
    generate(&partial, &spec).unwrap_or_else(|e| panic!("{e}"));
    std::fs::rename(&partial, &path).expect("rangement de la vidéo de synthèse");
    path
}

/// Dossier de travail d'un test, supprimé à la fin (sauf échec, pour le diagnostic).
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Scratch {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dossier de travail");
        Scratch(dir)
    }

    pub fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).expect("écriture");
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

// --- Adaptateur et superviseur -------------------------------------------------------------------

/// LUID de l'adaptateur le plus performant (celui que choisirait le principal).
pub fn default_luid() -> u64 {
    // SAFETY : COM ; sorties locales.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory1().expect("fabrique DXGI");
        let adapter: IDXGIAdapter1 =
            factory.EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE).expect("aucun GPU");
        let desc = adapter.GetDesc1().expect("description de l'adaptateur");
        (u64::from(desc.AdapterLuid.HighPart as u32) << 32) | u64::from(desc.AdapterLuid.LowPart)
    }
}

fn supervisor() -> &'static Supervisor {
    static SUPERVISOR: OnceLock<Supervisor> = OnceLock::new();
    SUPERVISOR.get_or_init(|| Supervisor::new().expect("job object"))
}

pub fn decoder_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_utsushi-decode"))
}

pub fn spawn_decoder(luid: u64, timeouts: Timeouts, diag: Option<&Path>) -> Child {
    #[cfg_attr(not(feature = "dev-diag"), allow(unused_mut))]
    let mut args = vec!["--luid".to_string(), format!("{luid:x}")];
    // UTSUSHI_TEST_DIAG=<fichier> : le décodeur y écrit la cause de ses échecs (uniquement sous `dev-diag`, CD12).
    #[cfg(feature = "dev-diag")]
    {
        let diag = diag.map(Path::to_path_buf).or_else(|| std::env::var_os("UTSUSHI_TEST_DIAG").map(PathBuf::from));
        if let Some(diag) = &diag {
            args.extend(["--diag".to_string(), diag.display().to_string()]);
        }
    }
    #[cfg(not(feature = "dev-diag"))]
    let _ = diag;
    let spec = ChildSpec {
        exe: decoder_exe(),
        args,
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Default::default(),
    };
    supervisor().spawn(&spec, Peer::Decode, timeouts).expect("lancement du décodeur")
}

// --- Le principal : un décodeur, ses textures, ses mesures ---------------------------------------

/// Ce que le principal voit à chaque étape.
#[derive(Debug)]
pub enum Step {
    Frame { epoch: u32, slot: u32, fence_val: u64, pts_us: i64 },
    Eos { epoch: u32 },
    Failed(Failure),
}

pub struct Player {
    pub child: Child,
    pub epoch: u32,
    pub pool: Option<PoolInit>,
    viewer: Option<Viewer>,
    file: File,
}

impl Player {
    /// Lance un décodeur sur `path` (poignée en lecture seule), attend sa poignée de main et envoie l'`Open`.
    pub fn open(path: &Path, luid: u64, start_us: i64, timeouts: Timeouts) -> Player {
        let file = File::open(path).unwrap_or_else(|e| panic!("ouverture de {} : {e}", path.display()));
        let mut child = spawn_decoder(luid, timeouts, None);
        expect_hello(&mut child);
        child.open(&file, 1, start_us).expect("Open");
        Player { child, epoch: 1, pool: None, viewer: None, file }
    }

    /// Attend l'annonce du pool et ouvre ses textures. Panique si le décodeur échoue avant.
    pub fn expect_pool(&mut self) -> PoolInit {
        match self.child.next_event(WAIT) {
            Some(Event::Message(Message::PoolInit(pool))) => {
                self.viewer = Some(Viewer::try_open(&pool, &self.child, FENCE_ACCESS).expect("pool partagé"));
                self.pool = Some(pool.clone());
                pool
            }
            other => panic!("PoolInit attendu, reçu {other:?}"),
        }
    }

    /// Prochain événement d'image : une image, la fin du flux ou la défaillance du fils.
    pub fn step(&mut self) -> Step {
        let end = Instant::now() + WAIT;
        while Instant::now() < end {
            match self.child.next_event(Duration::from_millis(200)) {
                Some(Event::Message(Message::FrameReady { epoch, slot, fence_val, pts_us })) => {
                    return Step::Frame { epoch, slot, fence_val, pts_us };
                }
                Some(Event::Message(Message::Eos { epoch })) => return Step::Eos { epoch },
                Some(Event::Message(other)) => panic!("message inattendu : {other:?}"),
                Some(Event::Failed(failure)) => return Step::Failed(failure),
                None => {}
            }
        }
        panic!("rien reçu du décodeur en {WAIT:?}");
    }

    pub fn viewer(&mut self) -> &mut Viewer {
        self.viewer.as_mut().expect("pool pas encore annoncé")
    }

    /// Attend la fence de l'image (signale au superviseur qu'elle est atteinte), relit la texture et la contrôle.
    pub fn check_frame(&mut self, slot: u32, fence_val: u64, pts_us: i64, spec: &Spec, matrix: Matrix) {
        self.viewer().wait_fence(fence_val);
        self.child.fence_signaled(fence_val);
        let image = self.viewer().read(slot as usize);
        image.check(spec, pts_us, matrix);
    }

    pub fn release(&mut self, epoch: u32, slot: u32, fence_val: u64) {
        self.child.send(Message::FrameRelease { epoch, slot, fence_val }).expect("FrameRelease");
    }

    /// Seek précis : `Seek` d'époque suivante.
    pub fn seek(&mut self, start_us: i64) -> Result<(), SendError> {
        self.seek_with(SeekMode::Precise, start_us)
    }

    /// Seek dans le mode demandé : `Seek` d'époque suivante.
    pub fn seek_with(&mut self, mode: SeekMode, target_us: i64) -> Result<(), SendError> {
        self.epoch += 1;
        self.child.seek(self.epoch, mode, target_us)
    }

    /// Lit jusqu'à la fin du flux, contrôle chaque image et la rend ; renvoie les `pts_us` vus.
    pub fn play_to_end(&mut self, spec: &Spec, matrix: Matrix) -> Vec<i64> {
        let mut seen = Vec::new();
        loop {
            match self.step() {
                Step::Frame { epoch, slot, fence_val, pts_us } => {
                    self.check_frame(slot, fence_val, pts_us, spec, matrix);
                    seen.push(pts_us);
                    self.release(epoch, slot, fence_val);
                }
                Step::Eos { .. } => return seen,
                Step::Failed(failure) => panic!("le décodeur a échoué : {failure:?} après {} images", seen.len()),
            }
        }
    }

    pub fn stats(&self) -> ProcessStats {
        ProcessStats::of(self.child.pid())
    }

    pub fn file(&self) -> &File {
        &self.file
    }
}

fn expect_hello(child: &mut Child) {
    match child.next_event(WAIT) {
        Some(Event::Message(msg)) if msg.kind() == Kind::Hello => {}
        other => panic!("poignée de main attendue, reçu {other:?}"),
    }
}

/// Lit les événements jusqu'à la fin (`Eos` ou défaillance) et dit comment ça s'est terminé.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Le décodeur a annoncé `Error` avec ce code.
    Reported(ErrorCode),
    /// Le décodeur s'est arrêté seul ou a été arrêté par le principal (autre cause : délai, tube, trame).
    Killed(String),
    /// Le flux s'est terminé normalement.
    Finished,
}

/// Fait jouer un fichier jusqu'au bout sans le contrôler (images rendues aussitôt) : sert aux fichiers corrompus.
pub fn run_to_outcome(path: &Path, luid: u64, timeouts: Timeouts) -> Outcome {
    let mut player = Player::open(path, luid, 0, timeouts);
    loop {
        match player.child.next_event(Duration::from_millis(200)) {
            Some(Event::Message(Message::PoolInit(_))) | Some(Event::Message(Message::Hello { .. })) => {}
            Some(Event::Message(Message::FrameReady { epoch, slot, fence_val, .. })) => {
                // Pas de rendu : on rend l'emplacement et on signale la fence sans la lire.
                player.child.fence_signaled(fence_val);
                player.release(epoch, slot, fence_val);
            }
            Some(Event::Message(Message::Eos { .. })) => return Outcome::Finished,
            Some(Event::Message(other)) => panic!("message inattendu : {other:?}"),
            Some(Event::Failed(Failure::Reported(code))) => return Outcome::Reported(code),
            Some(Event::Failed(failure)) => return Outcome::Killed(format!("{failure:?}")),
            None => {}
        }
    }
}

// --- Mesures du fils ------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct ProcessStats {
    /// Mémoire privée validée (`PagefileUsage`), en octets.
    pub private_bytes: u64,
    pub handles: u32,
}

impl ProcessStats {
    pub fn of(pid: u32) -> ProcessStats {
        // SAFETY : poignée de requête limitée ouverte puis fermée ; sorties locales dimensionnées.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).expect("OpenProcess");
            let mut counters = PROCESS_MEMORY_COUNTERS {
                cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                ..Default::default()
            };
            GetProcessMemoryInfo(process, &mut counters, counters.cb).expect("mémoire du fils");
            let mut handles = 0u32;
            GetProcessHandleCount(process, &mut handles).expect("poignées du fils");
            CloseHandle(process).ok();
            ProcessStats { private_bytes: counters.PagefileUsage as u64, handles }
        }
    }

    pub fn mib(&self) -> f64 {
        self.private_bytes as f64 / 1_048_576.0
    }
}

// --- Les textures partagées, vues du principal ------------------------------------------------------

/// Image NV12 relue : plan de luminance et plan de chrominance entrelacée, sans le remplissage des lignes.
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub luma: Vec<u8>,
    pub chroma: Vec<u8>,
}

impl Image {
    fn luma_at(&self, x: usize, y: usize) -> u8 {
        self.luma[y * self.width + x]
    }

    fn chroma_at(&self, x: usize, y: usize) -> (u8, u8) {
        let at = (y / 2) * self.width + (x / 2) * 2;
        (self.chroma[at], self.chroma[at + 1])
    }

    /// Numéro d'image lu dans les 16 cases du bas.
    pub fn frame_number(&self) -> u32 {
        (0..pattern::BITS).fold(0u32, |acc, bit| {
            let (x, y) = pattern::bit_center(self.width, self.height, bit);
            (acc << 1) | u32::from(self.luma_at(x, y) > 128)
        })
    }

    /// RGB (8 bits) d'une barre de couleur d'après la matrice donnée, plage limitée.
    pub fn bar_rgb(&self, bar: usize, matrix: Matrix) -> [u8; 3] {
        let (x, y) = pattern::bar_center(self.width, self.height, bar);
        let (cb, cr) = self.chroma_at(x, y);
        let (kr, kb) = matrix.coeffs();
        let luma = (f32::from(self.luma_at(x, y)) - 16.0) / 219.0;
        let (cb, cr) = ((f32::from(cb) - 128.0) / 224.0, (f32::from(cr) - 128.0) / 224.0);
        let r = luma + 2.0 * (1.0 - kr) * cr;
        let b = luma + 2.0 * (1.0 - kb) * cb;
        let g = (luma - kr * r - kb * b) / (1.0 - kr - kb);
        [r, g, b].map(|c| (c * 255.0).round().clamp(0.0, 255.0) as u8)
    }

    /// Les couleurs de référence sont reproduites avec `matrix`.
    pub fn colors_match(&self, matrix: Matrix) -> bool {
        (0..BARS.len()).all(|bar| {
            let got = self.bar_rgb(bar, matrix);
            got.iter().zip(BARS[bar]).all(|(g, w)| g.abs_diff(w) <= COLOR_TOLERANCE)
        })
    }

    /// Contrôle une image annoncée à `pts_us` : bon numéro d'image, bonnes couleurs.
    pub fn check(&self, spec: &Spec, pts_us: i64, matrix: Matrix) {
        let expected = ((pts_us * i64::from(spec.fps) + 500_000) / 1_000_000) as u32;
        assert_eq!(self.frame_number(), expected, "image fausse à {pts_us} us");
        assert!(self.colors_match(matrix), "couleurs fausses à {pts_us} us (matrice {matrix:?})");
    }
}

/// Le côté « principal » d'un pool : périphérique D3D11 sur le même adaptateur, textures et fence ouvertes par
/// duplication depuis le fils, texture de transfert pour relire les pixels.
pub struct Viewer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    textures: Vec<ID3D11Texture2D>,
    fence: ID3D11Fence,
    staging: ID3D11Texture2D,
    width: u32,
    height: u32,
}

impl Viewer {
    /// Ouvre le pool annoncé par `child`. Les poignées sont importées par `Child::import_handle` (poignée du
    /// processus, jamais un PID) avec un accès explicite : lecture seule pour les textures, `fence_access` pour la fence.
    /// Renvoie l'erreur au lieu de paniquer : un test vérifie qu'une poignée qui n'est pas une ressource D3D est refusée.
    pub fn try_open(pool: &PoolInit, child: &Child, fence_access: u32) -> Result<Viewer, String> {
        // SAFETY : COM ; les poignées importées sont possédées (`OwnedHandle`) et fermées après leur ouverture (les
        // objets ouverts en gardent leur propre référence) ; toutes les sorties sont locales.
        unsafe {
            let factory: windows::Win32::Graphics::Dxgi::IDXGIFactory4 = CreateDXGIFactory1().expect("fabrique DXGI");
            let adapter: IDXGIAdapter1 = factory
                .EnumAdapterByLuid(windows::Win32::Foundation::LUID {
                    LowPart: pool.luid as u32,
                    HighPart: (pool.luid >> 32) as i32,
                })
                .expect("adaptateur annoncé");
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .expect("périphérique du principal");
            let (device, context) = (device.unwrap(), context.unwrap());
            let device1: ID3D11Device1 = device.cast().unwrap();
            let device5: ID3D11Device5 = device.cast().unwrap();
            let mut textures = Vec::new();
            for value in &pool.handles {
                let handle =
                    child.import_handle(*value, TEXTURE_ACCESS).map_err(|e| format!("import texture : {e}"))?;
                let texture = device1
                    .OpenSharedResource1::<ID3D11Texture2D>(HANDLE(handle.as_raw_handle()))
                    .map_err(|e| format!("ouverture texture : {e}"))?;
                textures.push(texture);
            }
            let handle = child.import_handle(pool.fence, fence_access).map_err(|e| format!("import fence : {e}"))?;
            let mut fence: Option<ID3D11Fence> = None;
            device5
                .OpenSharedFence(HANDLE(handle.as_raw_handle()), &mut fence)
                .map_err(|e| format!("ouverture fence : {e}"))?;
            let fence = fence.ok_or("fence absente")?;
            drop(handle);

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            textures[0].GetDesc(&mut desc);
            assert_eq!((desc.Width, desc.Height), (pool.width, pool.height), "taille annoncée et réelle");
            assert_eq!(desc.Format, DXGI_FORMAT_NV12);
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..desc
            };
            let mut staging = None;
            device.CreateTexture2D(&staging_desc, None, Some(&mut staging)).expect("texture de transfert");
            Ok(Viewer {
                device,
                context,
                textures,
                fence,
                staging: staging.unwrap(),
                width: pool.width,
                height: pool.height,
            })
        }
    }

    /// Attend (sur le CPU, 10 s au plus) que le GPU du fils ait atteint `value`.
    pub fn wait_fence(&mut self, value: u64) {
        // SAFETY : événement local ; la fence est valide ; l'événement est fermé avant de revenir.
        unsafe {
            let event = CreateEventW(None, false, false, None).expect("événement");
            self.fence.SetEventOnCompletion(value, event).expect("SetEventOnCompletion");
            let waited = WaitForSingleObject(event, 10_000);
            CloseHandle(event).ok();
            assert_eq!(waited, WAIT_OBJECT_0, "fence {value} jamais atteinte");
        }
    }

    /// Relit la texture de l'emplacement `slot` (la fence de son image doit avoir été attendue).
    pub fn read(&mut self, slot: usize) -> Image {
        let (width, height) = (self.width as usize, self.height as usize);
        // SAFETY : COM ; la texture de transfert est mappée en lecture le temps de la copie, puis démappée ; chaque
        // ligne copiée tient dans le plan mappé (pas de ligne `RowPitch`, `height` lignes de luminance puis la moitié).
        unsafe {
            self.context.CopyResource(&self.staging, &self.textures[slot]);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).expect("Map");
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData as *const u8;
            let mut luma = Vec::with_capacity(width * height);
            for row in 0..height {
                luma.extend_from_slice(std::slice::from_raw_parts(base.add(row * pitch), width));
            }
            let mut chroma = Vec::with_capacity(width * height / 2);
            for row in 0..height / 2 {
                chroma.extend_from_slice(std::slice::from_raw_parts(base.add((height + row) * pitch), width));
            }
            self.context.Unmap(&self.staging, 0);
            Image { width, height, luma, chroma }
        }
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }
}

// --- Retouche d'un fichier de synthèse -----------------------------------------------------------

/// Le même MP4 avec une boîte `pasp` (SAR `horizontal`:`vertical`) ajoutée à la fin de l'entrée visuelle : l'encodeur
/// de Media Foundation n'en écrit pas. Le `moov` doit suivre le `mdat` (c'est le cas des fichiers de synthèse) : les
/// décalages des blocs (`stco`) ne bougent alors pas ; chaque boîte qui contient l'entrée grandit de 16 octets.
pub fn with_pasp(mp4: &[u8], horizontal: u32, vertical: u32) -> Vec<u8> {
    fn size_at(bytes: &[u8], at: usize) -> usize {
        u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize
    }
    /// Première boîte de type `kind` parmi les enfants qui commencent à `from` et finissent avant `end`.
    fn find(bytes: &[u8], from: usize, end: usize, kind: &[u8; 4]) -> usize {
        let mut at = from;
        while at + 8 <= end {
            if &bytes[at + 4..at + 8] == kind {
                return at;
            }
            at += size_at(bytes, at);
        }
        panic!("boîte {} introuvable", String::from_utf8_lossy(kind));
    }
    let mut out = mp4.to_vec();
    let moov = find(&out, 0, out.len(), b"moov");
    assert!(find(&out, 0, out.len(), b"mdat") < moov, "le moov doit suivre le mdat");
    let mut chain = vec![moov];
    for kind in [b"trak", b"mdia", b"minf", b"stbl", b"stsd"] {
        let parent = *chain.last().unwrap();
        chain.push(find(&out, parent + 8, parent + size_at(&out, parent), kind));
    }
    let stsd = *chain.last().unwrap();
    let entry = stsd + 8 + 8; // en-tête de `stsd`, version et nombre d'entrées
    let entry_end = entry + size_at(&out, entry);
    let mut pasp = 16u32.to_be_bytes().to_vec();
    pasp.extend_from_slice(b"pasp");
    pasp.extend_from_slice(&horizontal.to_be_bytes());
    pasp.extend_from_slice(&vertical.to_be_bytes());
    out.splice(entry_end..entry_end, pasp);
    for at in chain.into_iter().chain([entry]) {
        let size = size_at(&out, at) + 16;
        out[at..at + 4].copy_from_slice(&(size as u32).to_be_bytes());
    }
    out
}

const ISOLATED_HANDLE_ENV: &str = "UTSUSHI_ISOLATED_HANDLE_TEST";
const ISOLATED_TIMEOUT: Duration = Duration::from_secs(600);

/// Exécute un test mesurant les poignées ou la mémoire du processus courant dans un sous-processus neuf
/// à un seul thread (`--test-threads=1`), avec délai maximal (kill + échec explicite en cas de blocage)
/// et contrôle ancré de la ligne de résumé (`test result: ok. 1 passed; 0 failed`) (#180).
pub fn run_isolated_if_parent(lock: &Mutex<()>, test_name: &str) -> bool {
    use std::io::Read;
    use std::process::{Command, Stdio};

    if std::env::var_os(ISOLATED_HANDLE_ENV).is_some() {
        return false;
    }
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let exe = std::env::current_exe().expect("current_exe");
    let mut child = Command::new(exe)
        .args(["--ignored", "--exact", test_name, "--test-threads=1", "--nocapture"])
        .env(ISOLATED_HANDLE_ENV, "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("lancement du sous-processus de test isolé");

    let mut child_stdout = child.stdout.take().expect("stdout pipé");
    let mut child_stderr = child.stderr.take().expect("stderr pipé");
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = child_stdout.read_to_end(&mut buf);
        buf
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = child_stderr.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + ISOLATED_TIMEOUT;
    let status = loop {
        match child.try_wait().expect("try_wait du sous-processus isolé") {
            Some(status) => break Some(status),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };

    let stdout = String::from_utf8_lossy(&out_reader.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&err_reader.join().unwrap_or_default()).into_owned();
    let Some(status) = status else {
        panic!(
            "test isolé `{test_name}` bloqué après {ISOLATED_TIMEOUT:?} (enfant tué) :\n\
             --- stdout ---\n{stdout}\n--- stderr ---\n{stderr}"
        );
    };
    let passed_one = stdout.lines().any(|line| line.trim_start().starts_with("test result: ok. 1 passed; 0 failed"));
    assert!(
        status.success() && passed_one,
        "test isolé `{test_name}` en échec ({status:?}) :\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
    );
    // Une hausse de poignées tolérée reste affichée, même quand l'essai réussit : `libtest` ne capture pas ce flux.
    for line in stdout.lines().filter(|line| line.contains("hausse")) {
        let _ = std::io::Write::write_all(&mut std::io::stderr(), format!("{line}\n").as_bytes());
    }
    true
}
