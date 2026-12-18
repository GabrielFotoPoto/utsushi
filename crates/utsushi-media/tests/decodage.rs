//! Critères du sous-lot 1.4 (décodage) : un vrai `utsushi-decode`, le vrai superviseur, de vraies vidéos de synthèse.
//!
//! Les tests qui exigent un GPU sont marqués `#[ignore]` : le runner de la CI n'en a pas (`docs/LOT-1.md`, tests
//! locaux). Ils tournent avec `scripts/verify.ps1` (`cargo test -p utsushi-media -- --ignored`). Les autres
//! (LUID inconnu, protocole, poignée invalide : fichier `protocole.rs`) tournent en CI.
//!
//! Les vidéos sont générées (encodeur de Media Foundation) ; aucun fichier du dépôt, aucun média réel.
#![cfg(windows)]

mod commun;

use std::sync::RwLock;
use std::time::{Duration, Instant};

/// Les deux tests de 1 000 seeks mesurent la mémoire privée et les poignées du processus entier : ils
/// prennent ce verrou en écriture, pendant que les autres tests GPU restent parallèles entre eux (`read`).
static MEASURE_LOCK: RwLock<()> = RwLock::new(());

use commun::{Outcome, Player, ProcessStats, Step, WAIT, default_luid, run_to_outcome, video};
use utsushi_ipc::{ColorMatrix, Message, SeekMode};
use utsushi_media::synth::{Matrix, Spec, VideoCodec};
use utsushi_process::{Event, Timeouts};

fn quick() -> Timeouts {
    Timeouts {
        handshake: Duration::from_secs(10),
        probe: Duration::from_secs(10),
        frame: Duration::from_secs(10),
        fence: Duration::from_secs(5),
    }
}

/// Règle de repli du principal quand le flux ne dit pas sa matrice (spike S2, C5) : moins de 720 lignes, BT.601.
fn heuristic(height: u32) -> Matrix {
    if height < 720 { Matrix::Bt601 } else { Matrix::Bt709 }
}

fn expect_frame(player: &mut Player) -> (u32, u32, u64, i64) {
    match player.step() {
        Step::Frame { epoch, slot, fence_val, pts_us } => (epoch, slot, fence_val, pts_us),
        other => panic!("une image était attendue, reçu {other:?}"),
    }
}

/// Décode tout `spec`, contrôle chaque image et vérifie le compte et l'ordre.
fn decode_everything(spec: Spec, matrix: Matrix) {
    let mut player = Player::open(&video(spec), default_luid(), 0, quick());
    let pool = player.expect_pool();
    assert_eq!((pool.width, pool.height), (spec.width, spec.height), "taille d'affichage annoncée");
    assert_eq!(pool.handles.len(), 5, "pool de 5 textures");
    let seen = player.play_to_end(&spec, matrix);
    assert_eq!(seen.len(), spec.frames as usize, "toutes les images, ni plus ni moins");
    assert!(seen.windows(2).all(|pair| pair[0] < pair[1]), "horodatages strictement croissants");
}

// --- C1 : décodage ---------------------------------------------------------------------------------

/// C1. GIVEN un H.264 1080p60 de synthèse (10 s) WHEN il est décodé THEN les 600 images arrivent dans l'ordre, avec
/// le bon numéro d'image et les bonnes couleurs, puis `Eos`.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_a_h264_1080p60_when_decoded_then_600_frames_arrive_in_order_and_correct() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    decode_everything(Spec::new(VideoCodec::H264, 1920, 1080, 60, 600), Matrix::Bt709);
}

/// C1. GIVEN un H.264 4K30 WHEN il est décodé THEN toutes les images arrivent, justes, dans l'ordre (la fence compte :
/// sans elle S2 relisait 16 images fausses sur 600 en 4K).
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_a_h264_4k30_when_decoded_then_every_frame_arrives_in_order_and_correct() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    decode_everything(Spec::new(VideoCodec::H264, 3840, 2160, 30, 150), Matrix::Bt709);
}

/// C1. GIVEN un HEVC 1080p60 WHEN il est décodé THEN toutes les images arrivent, justes, dans l'ordre.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_a_hevc_1080p60_when_decoded_then_every_frame_arrives_in_order_and_correct() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    decode_everything(Spec::new(VideoCodec::Hevc, 1920, 1080, 60, 300), Matrix::Bt709);
}

/// C1. GIVEN un HEVC 4K30 WHEN il est décodé THEN toutes les images arrivent, justes, dans l'ordre.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_a_hevc_4k30_when_decoded_then_every_frame_arrives_in_order_and_correct() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    decode_everything(Spec::new(VideoCodec::Hevc, 3840, 2160, 30, 150), Matrix::Bt709);
}

/// GIVEN un pool de 5 emplacements que le principal ne rend pas WHEN le décodeur tourne THEN il annonce exactement
/// 5 images puis attend ; GIVEN un emplacement rendu THEN une image de plus arrive, et jamais dans un emplacement tenu.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_a_full_pool_when_no_slot_is_released_then_the_decoder_waits_and_resumes_on_release() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let spec = Spec::new(VideoCodec::H264, 1920, 1080, 60, 600);
    let mut player = Player::open(&video(spec), default_luid(), 0, quick());
    player.expect_pool();
    let mut held = Vec::new();
    for _ in 0..5 {
        let (epoch, slot, fence, pts) = expect_frame(&mut player);
        player.check_frame(slot, fence, pts, &spec, Matrix::Bt709);
        held.push((epoch, slot, fence));
    }
    let mut slots: Vec<u32> = held.iter().map(|h| h.1).collect();
    slots.sort_unstable();
    assert_eq!(slots, [0, 1, 2, 3, 4], "cinq emplacements distincts");
    // Rien ne vient tant qu'aucun emplacement n'est rendu (un pool plein suspend le délai d'image).
    let silence = Instant::now();
    while silence.elapsed() < Duration::from_millis(1500) {
        if let Some(event) = player.child.next_event(Duration::from_millis(100)) {
            panic!("rien n'était attendu avec un pool plein : {event:?}");
        }
    }
    let (epoch, slot, fence) = held[2];
    player.release(epoch, slot, fence);
    let (_, next_slot, next_fence, pts) = expect_frame(&mut player);
    assert_eq!(next_slot, slot, "seul l'emplacement rendu est libre");
    player.check_frame(next_slot, next_fence, pts, &spec, Matrix::Bt709);
}

// --- C3 : seek ------------------------------------------------------------------------------------------

/// C3. GIVEN un seek en pleine lecture, à un instant qui ne tombe pas sur une image WHEN la lecture reprend THEN
/// aucune image antérieure à la cible n'est annoncée, la première en est à moins de deux images, et toutes sont justes.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_a_seek_when_playback_resumes_then_no_frame_before_the_target_is_announced() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let spec = Spec::new(VideoCodec::H264, 1920, 1080, 60, 600);
    let mut player = Player::open(&video(spec), default_luid(), 0, quick());
    player.expect_pool();
    // Le principal tient trois images (non rendues) au moment du seek : le seek les lui reprend.
    for _ in 0..3 {
        let (_, slot, fence, pts) = expect_frame(&mut player);
        player.check_frame(slot, fence, pts, &spec, Matrix::Bt709);
    }
    let target = 5_001_234;
    player.seek(target).expect("seek");
    let seen = player.play_to_end(&spec, Matrix::Bt709);
    assert!(seen[0] >= target, "première image {} avant la cible {target}", seen[0]);
    assert!(seen[0] - target < 2 * 16_667, "première image trop loin de la cible : {}", seen[0] - target);
    assert!(seen.windows(2).all(|pair| pair[0] < pair[1]));
    // Les horodatages du MP4 sont arrondis à 100 us (échelle de temps de 10 kHz).
    assert!(seen.last().unwrap().abs_diff(spec.frame_time_us(599)) < 200, "la lecture va jusqu à la dernière image");
}

/// C3. GIVEN la fin du flux atteinte (`Eos`) WHEN le principal revient au début (seek) THEN les 600 images reviennent.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_an_ended_stream_when_seeking_to_the_start_then_it_plays_again_completely() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let spec = Spec::new(VideoCodec::H264, 1920, 1080, 60, 600);
    let mut player = Player::open(&video(spec), default_luid(), 0, quick());
    player.expect_pool();
    assert_eq!(player.play_to_end(&spec, Matrix::Bt709).len(), 600);
    player.seek(0).expect("seek après Eos");
    assert_eq!(player.play_to_end(&spec, Matrix::Bt709).len(), 600);
}

/// GIVEN un seek bien après la fin de la vidéo WHEN le décodeur lit THEN il annonce la fin du flux sans image ni erreur.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_a_seek_past_the_end_when_decoded_then_end_of_stream_without_frame() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let spec = Spec::new(VideoCodec::H264, 1920, 1080, 60, 120);
    let mut player = Player::open(&video(spec), default_luid(), 0, quick());
    player.expect_pool();
    player.seek(3_600_000_000).expect("seek"); // une heure
    match player.step() {
        Step::Eos { epoch } => assert_eq!(epoch, player.epoch),
        other => panic!("fin de flux attendue, reçu {other:?}"),
    }
}

// --- C4 : 1000 seeks -----------------------------------------------------------------------------------------

/// Résultat d'une série de seeks : l'état du fils après l'échauffement, et à chaque point de mesure.
struct SeekRun {
    before: ProcessStats,
    samples: Vec<(u32, ProcessStats)>,
    elapsed: Duration,
}

/// Fait `count` seeks à des positions pseudo-aléatoires (graine fixe) ; chaque seek attend, contrôle puis rend la
/// première image de la nouvelle époque. Le fils est mesuré après un échauffement de 20 seeks (les premiers
/// chargent les bibliothèques du pilote), puis régulièrement.
fn seek_many(spec: Spec, count: u32) -> SeekRun {
    let mut player = Player::open(&video(spec), default_luid(), 0, quick());
    player.expect_pool();
    let span = spec.frame_time_us(spec.frames) - 1_000_000;
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next_target = move || {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % span as u64) as i64
    };
    let matrix = Matrix::Bt709;
    let mut before = None;
    let mut samples = Vec::new();
    let started = Instant::now();
    for i in 1..=count {
        let target = next_target();
        player.seek(target).expect("seek");
        let (epoch, slot, fence, pts) = expect_frame(&mut player);
        assert_eq!(epoch, player.epoch, "image d'une autre époque annoncée");
        assert!(pts >= target, "seek {i} : image {pts} avant la cible {target}");
        player.check_frame(slot, fence, pts, &spec, matrix);
        player.release(epoch, slot, fence);
        if i == 20 {
            before = Some(player.stats());
        }
        if i > 20 && (i % 100 == 0 || i == count) {
            samples.push((i, player.stats()));
        }
    }
    SeekRun { before: before.expect("au moins 20 seeks"), samples, elapsed: started.elapsed() }
}

fn report(label: &str, run: &SeekRun) {
    println!("{label} : {} seeks en {:?}", run.samples.last().map_or(0, |s| s.0), run.elapsed);
    println!("  après 20 seeks : {:.1} Mio privés, {} poignées", run.before.mib(), run.before.handles);
    for (i, stats) in &run.samples {
        println!("  seek {i:>4} : {:.1} Mio privés, {} poignées", stats.mib(), stats.handles);
    }
}

/// C4. GIVEN 1000 seeks consécutifs sur un H.264 de synthèse WHEN la mémoire privée du décodeur est mesurée THEN la
/// croissance reste sous le seuil et le nombre de poignées n'augmente pas.
///
/// Seuil : voir `docs/DECODAGE.md` (mesuré sur le PC fixe, marge ajoutée). S2 mesurait +18 à +25 Mio sur 100 boucles
/// avec `SetCurrentPosition` ; le lecteur recréé à chaque seek doit rester plat.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_1000_seeks_on_h264_when_memory_and_handles_are_measured_then_they_stay_flat() {
    let _g = MEASURE_LOCK.write().unwrap_or_else(|e| e.into_inner());
    let run = seek_many(Spec::new(VideoCodec::H264, 1920, 1080, 60, 600), 1000);
    report("H.264 1080p60", &run);
    let last = run.samples.last().expect("mesure finale").1;
    let growth_mib = last.mib() - run.before.mib();
    assert!(growth_mib < SEEK_MEMORY_BUDGET_MIB, "croissance de {growth_mib:.1} Mio sur 980 seeks");
    assert!(
        last.handles <= run.before.handles + SEEK_HANDLE_BUDGET,
        "poignées : {} puis {} (budget +{SEEK_HANDLE_BUDGET})",
        run.before.handles,
        last.handles
    );
}

/// C4 (HEVC, issue #124). GIVEN 1000 seeks sur un HEVC WHEN la mémoire privée et les poignées sont mesurées THEN
/// la mémoire reste plate ; la fuite de poignées (+1 sémaphore par seek) est externe (HEVCVideoExtension 2.5.25.0),
/// donc le test garde le plafond de 1,2 poignée par seek et l'atténuation se fait par recyclage du fils à la pause.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_1000_seeks_on_hevc_when_memory_is_measured_then_it_stays_flat_and_handles_are_capped() {
    let _g = MEASURE_LOCK.write().unwrap_or_else(|e| e.into_inner());
    let run = seek_many(Spec::new(VideoCodec::Hevc, 1920, 1080, 60, 600), 1000);
    report("HEVC 1080p60", &run);
    let last = run.samples.last().expect("mesure finale").1;
    let growth_mib = last.mib() - run.before.mib();
    assert!(growth_mib < SEEK_MEMORY_BUDGET_HEVC_MIB, "croissance de {growth_mib:.1} Mio sur 980 seeks");
    let leaked = last.handles.saturating_sub(run.before.handles);
    assert!(
        leaked <= 980 * SEEK_HEVC_HANDLES_PER_SEEK_X10 / 10,
        "{leaked} poignées de plus sur 980 seeks (plafond 1,2 par seek)"
    );
}

/// Budgets du test de 1000 seeks, fixés d'après les mesures de `docs/DECODAGE.md`.
const SEEK_MEMORY_BUDGET_MIB: f64 = 16.0;
const SEEK_HANDLE_BUDGET: u32 = 12;
const SEEK_MEMORY_BUDGET_HEVC_MIB: f64 = 16.0;
/// Fuite externe dans `HEVCVideoExtension` 2.5.25.0 (+1 sémaphore par seek) : plafond documenté à 1,2 par seek.
const SEEK_HEVC_HANDLES_PER_SEEK_X10: u32 = 12;

// --- C5 : couleurs -------------------------------------------------------------------------------------------------

/// C5. GIVEN deux HEVC de synthèse, l'un BT.601 et l'autre BT.709 WHEN ils sont décodés THEN la matrice annoncée est la
/// bonne et les couleurs de référence sont reproduites (14 niveaux) ; avec l'autre matrice, elles ne le sont pas.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_hevc_in_601_and_709_when_decoded_then_the_announced_matrix_reproduces_the_reference_colors() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    for (matrix, announced, other) in
        [(Matrix::Bt601, ColorMatrix::Bt601, Matrix::Bt709), (Matrix::Bt709, ColorMatrix::Bt709, Matrix::Bt601)]
    {
        let spec = Spec::new(VideoCodec::Hevc, 1280, 720, 30, 30).with_matrix(matrix);
        let mut player = Player::open(&video(spec), default_luid(), 0, quick());
        let pool = player.expect_pool();
        assert_eq!(pool.matrix, announced, "matrice annoncée pour {spec}");
        assert!(!pool.full_range, "plage limitée");
        let (_, slot, fence, pts) = expect_frame(&mut player);
        player.check_frame(slot, fence, pts, &spec, matrix);
        let image = player.viewer().read(slot as usize);
        assert!(!image.colors_match(other), "le contrôle doit détecter une mauvaise matrice ({spec})");
    }
}

/// C5. GIVEN un H.264 dont les types ne déclarent aucune matrice (cas général) WHEN il est décodé THEN la matrice
/// annoncée est `Unknown` (le principal applique son heuristique par hauteur, signalée et réglable), et les couleurs
/// sont celles de l'heuristique pour du 720p BT.709 et du 480p BT.601.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_h264_without_a_declared_matrix_when_decoded_then_unknown_and_the_height_heuristic_fits() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    for (spec, truth) in [
        (Spec::new(VideoCodec::H264, 1280, 720, 30, 30).untagged(), Matrix::Bt709),
        (Spec::new(VideoCodec::H264, 640, 480, 30, 30).with_matrix(Matrix::Bt601).untagged(), Matrix::Bt601),
    ] {
        let mut player = Player::open(&video(spec), default_luid(), 0, quick());
        let pool = player.expect_pool();
        assert_eq!(pool.matrix, ColorMatrix::Unknown, "aucune matrice dans {spec}");
        let (_, slot, fence, pts) = expect_frame(&mut player);
        player.check_frame(slot, fence, pts, &spec, heuristic(pool.height));
        assert_eq!(heuristic(pool.height), truth);
    }
}

// --- C6 : taille d'affichage ---------------------------------------------------------------------------------

/// C6. GIVEN un 1080p dont l'image décodée est codée sur 1088 lignes WHEN il est annoncé THEN la zone affichée fait
/// 1080 lignes, en H.264 comme en HEVC, et la dernière ligne affichée est juste (motif de contrôle en bas d'image).
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_1080p_coded_on_1088_lines_when_announced_then_the_displayed_area_is_1080_lines() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    for codec in [VideoCodec::H264, VideoCodec::Hevc] {
        let spec = Spec::new(codec, 1920, 1080, 30, 30);
        let mut player = Player::open(&video(spec), default_luid(), 0, quick());
        let pool = player.expect_pool();
        assert_eq!((pool.width, pool.height), (1920, 1080), "{codec:?}");
        let (_, slot, fence, pts) = expect_frame(&mut player);
        // Le numéro d'image est lu dans les cases du bas : faux si la zone affichée était décalée ou rognée de travers.
        player.check_frame(slot, fence, pts, &spec, Matrix::Bt709);
    }
}

// --- C12 : adaptateur --------------------------------------------------------------------------------------------------

/// C12. GIVEN l'adaptateur logiciel de Windows (WARP) WHEN le décodeur ouvre une vidéo THEN il ne plante pas et ne se
/// bloque pas : soit il décode (et le principal compare le LUID), soit il annonce une erreur typée.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_the_software_adapter_when_opened_then_a_frame_or_a_typed_error_never_a_hang() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory4};
    // SAFETY : COM ; sorties locales.
    let luid = unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory1().expect("fabrique DXGI");
        let warp: IDXGIAdapter1 = factory.EnumWarpAdapter::<IDXGIAdapter1>().expect("adaptateur WARP");
        let desc = warp.GetDesc1().expect("description");
        (u64::from(desc.AdapterLuid.HighPart as u32) << 32) | u64::from(desc.AdapterLuid.LowPart)
    };
    let spec = Spec::new(VideoCodec::H264, 1920, 1080, 60, 120);
    let outcome = run_to_outcome(&video(spec), luid, quick());
    println!("WARP : {outcome:?}");
    assert!(
        matches!(outcome, Outcome::Finished | Outcome::Reported(_)),
        "le décodeur sur WARP doit finir ou annoncer une erreur typée : {outcome:?}"
    );
}

/// C12. GIVEN chaque adaptateur matériel du poste (ici le GPU dédié et le GPU intégré) WHEN le décodeur est lancé avec
/// son LUID THEN il décode et partage sur cet adaptateur, avec des images justes, et annonce ce même LUID.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_each_hardware_adapter_when_decoded_then_frames_are_correct_and_the_luid_is_announced() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
    // SAFETY : COM ; sorties locales.
    let luids: Vec<u64> = unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().expect("fabrique DXGI");
        (0..)
            .map_while(|i| factory.EnumAdapters1(i).ok())
            .map(|adapter| adapter.GetDesc1().expect("description"))
            .filter(|desc| desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0)
            .map(|desc| (u64::from(desc.AdapterLuid.HighPart as u32) << 32) | u64::from(desc.AdapterLuid.LowPart))
            .collect()
    };
    assert!(!luids.is_empty(), "aucun adaptateur matériel");
    let spec = Spec::new(VideoCodec::H264, 1920, 1080, 60, 120);
    for luid in &luids {
        let mut player = Player::open(&video(spec), *luid, 0, quick());
        let pool = player.expect_pool();
        assert_eq!(pool.luid, *luid);
        assert_eq!(player.play_to_end(&spec, Matrix::Bt709).len(), 120, "adaptateur {luid:x}");
    }
    println!("{} adaptateur(s) matériel(s) vérifié(s)", luids.len());
}

/// C12. GIVEN un LUID qui n'est celui d'aucun adaptateur WHEN le décodeur ouvre le fichier THEN il annonce
/// `GpuMismatch` (le fichier n'est pas lu), et le principal reste vivant. Pas de GPU requis : tourne en CI.
#[test]
fn given_an_unknown_luid_when_opened_then_gpu_mismatch() {
    let scratch = commun::Scratch::new("luid");
    let path = scratch.write("ZZ-TEST-luid.mp4", b"pas une video");
    let outcome = run_to_outcome(&path, 0x00de_ad00_beef, quick());
    assert_eq!(outcome, Outcome::Reported(utsushi_ipc::ErrorCode::GpuMismatch));
}

/// C16 (côté principal). GIVEN un pool annoncé WHEN le principal importe une poignée qui n'est pas une ressource
/// D3D du bon type (la fence comme texture, une texture comme fence) ou qui n'est la poignée de rien dans le fils
/// THEN l'import ou l'ouverture est refusé : le principal n'utilise jamais ce que le fils lui désigne sans l'avoir vérifié.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_a_handle_that_is_not_the_announced_d3d_resource_when_imported_then_it_is_refused() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let spec = Spec::new(VideoCodec::H264, 1280, 720, 30, 30);
    let mut player = Player::open(&video(spec), default_luid(), 0, quick());
    let pool = player.expect_pool();
    let fence_access = commun::FENCE_ACCESS;

    // La fence présentée comme première texture.
    let mut swapped = pool.clone();
    swapped.handles[0] = pool.fence;
    let error =
        commun::Viewer::try_open(&swapped, &player.child, fence_access).err().expect("fence prise pour une texture");
    assert!(error.contains("ouverture texture"), "{error}");

    // Une texture présentée comme fence.
    let mut swapped = pool.clone();
    swapped.fence = pool.handles[0];
    let error =
        commun::Viewer::try_open(&swapped, &player.child, fence_access).err().expect("texture prise pour une fence");
    assert!(error.contains("ouverture fence"), "{error}");

    // Une valeur qui n'est la poignée de rien dans le fils.
    let mut bogus = pool.clone();
    bogus.handles[0] = 0x7777_7770;
    let error = commun::Viewer::try_open(&bogus, &player.child, fence_access).err().expect("poignée inexistante");
    assert!(error.contains("import texture"), "{error}");
}

// --- 2.1 : Seek (C45) -------------------------------------------------------------------------------------

/// Durée, de l'envoi du `Seek` à la première image reçue, puis `pts_us` de cette image (rendue aussitôt).
fn first_frame_after_seek(player: &mut Player, mode: SeekMode, target: i64, spec: &Spec) -> (Duration, i64) {
    let started = Instant::now();
    player.seek_with(mode, target).expect("seek");
    let (epoch, slot, fence, pts) = expect_frame(player);
    let elapsed = started.elapsed();
    assert_eq!(epoch, player.epoch, "l'époque est incrémentée à chaque Seek");
    player.check_frame(slot, fence, pts, spec, Matrix::Bt709);
    player.release(epoch, slot, fence);
    (elapsed, pts)
}

/// C45. GIVEN un `Seek` précis à une cible entre deux images WHEN la lecture reprend THEN la première image livrée a
/// un `pts` d'au moins la cible (C3), l'époque est incrémentée. GIVEN un `Seek` « image clé » à la même cible THEN la
/// première image est l'image clé qui précède la cible, donc strictement avant elle et avant l'image du seek précis.
/// Le temps est mesuré (médiane de 15 seeks par mode) et affiché : le seuil sera fixé sur ces mesures.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_precise_and_keyframe_seeks_when_the_first_frame_arrives_then_keyframe_is_before_the_target_and_not_slower() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let spec = Spec::new(VideoCodec::H264, 1920, 1080, 60, 600);
    let mut player = Player::open(&video(spec), default_luid(), 0, quick());
    player.expect_pool();
    let target = 5_001_234;
    let (_, precise) = first_frame_after_seek(&mut player, SeekMode::Precise, target, &spec);
    let (_, keyframe) = first_frame_after_seek(&mut player, SeekMode::Keyframe, target, &spec);
    assert!(precise >= target && precise - target < 2 * 16_667, "précis : {precise} pour la cible {target}");
    assert!(keyframe < target, "image clé : {keyframe} doit précéder la cible {target}");
    assert!(keyframe < precise);
    assert!(target - keyframe < 20_000_000, "l'image clé est à {} us de la cible", target - keyframe);

    let median = |mode: SeekMode, player: &mut Player| {
        let mut times: Vec<Duration> =
            (0..15).map(|i| first_frame_after_seek(player, mode, target + i * 600_000 % 4_000_000, &spec).0).collect();
        times.sort();
        times[times.len() / 2]
    };
    let (slow, fast) = (median(SeekMode::Precise, &mut player), median(SeekMode::Keyframe, &mut player));
    println!("médiane du premier seek : précis {slow:?}, image clé {fast:?}");
    assert!(fast <= slow, "le seek sur image clé ({fast:?}) doit être au moins aussi rapide que le précis ({slow:?})");
}

/// C45. GIVEN un `Seek` sur image clé à 0 WHEN la lecture reprend THEN la première image est la toute première, sans
/// erreur (aucune image antérieure à jeter).
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_a_keyframe_seek_to_the_start_when_decoded_then_the_first_frame_comes_first() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let spec = Spec::new(VideoCodec::H264, 1920, 1080, 60, 120);
    let mut player = Player::open(&video(spec), default_luid(), 2_000_000, quick());
    player.expect_pool();
    let (_, pts) = first_frame_after_seek(&mut player, SeekMode::Keyframe, 0, &spec);
    assert_eq!(pts, 0);
    assert_eq!(player.play_to_end(&spec, Matrix::Bt709).len(), 119, "les 119 images suivantes");
}

// --- 2.1 : SAR et rotation (C48) ------------------------------------------------------------------------

/// C48. GIVEN un fichier écrit par Media Foundation avec rotation de 90 degrés, auquel on ajoute une boîte `pasp` de
/// SAR 4:3 (l'encodeur n'en écrit pas), WHEN la sonde et le décodeur le lisent THEN la sonde et le pool portent les
/// mêmes valeurs. La matrice de `tkhd` écrite par Windows confirme la convention de rotation de la sonde.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_a_file_with_sar_4_3_and_rotation_90_when_probed_and_decoded_then_both_carry_them() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let spec = Spec::new(VideoCodec::H264, 640, 480, 30, 30).with_display((4, 3), 90);
    let scratch = commun::Scratch::new("pasp");
    let path = scratch.write("sar-rotation.mp4", &commun::with_pasp(&std::fs::read(video(spec)).unwrap(), 4, 3));
    let probed = utsushi_analyze::probe(std::fs::File::open(&path).unwrap()).expect("sonde");
    let video_info = probed.video.expect("piste vidéo");
    assert_eq!(video_info.sar, utsushi_ipc::Sar::new(4, 3), "SAR de la sonde");
    assert_eq!(video_info.rotation, utsushi_ipc::Rotation::Deg90, "rotation de la sonde");

    let mut player = Player::open(&path, default_luid(), 0, quick());
    let pool = player.expect_pool();
    assert_eq!(pool.sar, utsushi_ipc::Sar::new(4, 3), "SAR du pool");
    assert_eq!(pool.rotation, utsushi_ipc::Rotation::Deg90, "rotation du pool");
    assert_eq!(pool.pixel_format, utsushi_ipc::PixelFormat::Nv12);
}

/// GIVEN un fichier sans SAR ni rotation déclarés (pixels carrés) WHEN il est décodé THEN le pool n'annonce pas de
/// rotation (le SAR est 1:1 ou absent).
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_a_plain_file_when_decoded_then_the_pool_has_no_rotation_and_square_pixels() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let spec = Spec::new(VideoCodec::H264, 640, 480, 30, 30);
    let mut player = Player::open(&video(spec), default_luid(), 0, quick());
    let pool = player.expect_pool();
    assert_eq!(pool.rotation, utsushi_ipc::Rotation::Deg0);
    assert!(pool.sar.is_none_or(|sar| sar.num == sar.den), "{:?}", pool.sar);
}

// --- 2.9 : image par image (`Step`, C66, C67, C69) -------------------------------------------------------

/// C66 (côté décodeur). GIVEN une lecture ouverte WHEN `Step` est envoyé 10 fois THEN le décodeur livre une image à la
/// fois (puis se tait tant qu'aucun `Step` suivant n'arrive), consécutives, sans saut ni doublon (`pts` strictement
/// croissants).
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_a_stepped_decoder_when_step_is_sent_ten_times_then_one_consecutive_frame_comes_per_step() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    use utsushi_ipc::Message;
    let spec = Spec::new(VideoCodec::H264, 640, 360, 30, 60);
    let mut player = Player::open(&video(spec), default_luid(), 0, quick());
    player.expect_pool();
    // Premier `Step` : les quelques images déjà décodées avant qu'il n'arrive sont rendues ; le décodeur s'arrête.
    player.child.send(Message::Step { epoch: player.epoch }).expect("premier Step");
    let mut seen = Vec::new();
    while let Some(event) = player.child.next_event(Duration::from_millis(300)) {
        match event {
            utsushi_process::Event::Message(Message::FrameReady { epoch, slot, fence_val, pts_us }) => {
                player.check_frame(slot, fence_val, pts_us, &spec, Matrix::Bt709);
                seen.push(pts_us);
                player.release(epoch, slot, fence_val);
            }
            other => panic!("événement inattendu avant la halte : {other:?}"),
        }
    }
    assert!(!seen.is_empty() && seen.len() <= 6, "images avant la halte : {}", seen.len());
    // Les emplacements sont libres, mais rien n'arrive sans `Step`.
    assert!(player.child.next_event(Duration::from_millis(400)).is_none(), "le décodeur ne doit plus avancer seul");

    let base = seen.len();
    for i in 0..10 {
        player.child.send(Message::Step { epoch: player.epoch }).expect("Step");
        let (epoch, slot, fence, pts) = expect_frame(&mut player);
        player.check_frame(slot, fence, pts, &spec, Matrix::Bt709);
        seen.push(pts);
        player.release(epoch, slot, fence);
        // Aucune seconde image ne suit ce `Step`, bien que tous les emplacements soient libres.
        assert!(
            player.child.next_event(Duration::from_millis(200)).is_none(),
            "pas {i} : plus d'une image livrée pour un seul Step"
        );
    }
    assert_eq!(seen.len(), base + 10);
    for (index, pts) in seen.iter().copied().enumerate() {
        assert!(pts.abs_diff(spec.frame_time_us(index as u32)) < 500, "image {index} : pts {pts}");
    }
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "horodatages non strictement croissants : {seen:?}");
}

/// C67 (côté décodeur). GIVEN la fin du flux atteinte (`Eos`) WHEN `Step` est répété THEN le décodeur reste silencieux,
/// sans erreur ni second `Eos`.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_the_end_of_the_stream_when_step_is_repeated_then_nothing_comes_and_no_error_is_raised() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    use utsushi_ipc::Message;
    let spec = Spec::new(VideoCodec::H264, 640, 360, 30, 30);
    let mut player = Player::open(&video(spec), default_luid(), 0, quick());
    player.expect_pool();
    assert_eq!(player.play_to_end(&spec, Matrix::Bt709).len(), 30);
    for _ in 0..3 {
        player.child.send(Message::Step { epoch: player.epoch }).expect("Step après Eos");
    }
    assert!(player.child.next_event(Duration::from_millis(400)).is_none(), "rien après Eos");
    assert!(player.child.is_running());
}

/// C69 (côté décodeur). GIVEN un `Step` d'une époque différente de l'époque courante (par exemple en cours de seek)
/// WHEN le décodeur le lit THEN il le rejette (`Error(Internal)`) et s'arrête.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_a_step_with_a_mismatched_epoch_when_read_by_the_decoder_then_it_is_rejected_and_the_child_stops() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    use std::io::Write;
    use std::os::windows::io::AsRawHandle;
    use std::process::{Command, Stdio};
    use utsushi_ipc::{ErrorCode, Message, Role, read_message, write_message};
    use windows::Win32::Foundation::{DuplicateHandle, GENERIC_READ, HANDLE};
    use windows::Win32::System::Threading::GetCurrentProcess;

    let spec = Spec::new(VideoCodec::H264, 640, 360, 30, 30);
    let file = std::fs::File::open(video(spec)).expect("vidéo");
    let mut child = Command::new(commun::decoder_exe())
        .args(["--luid", &format!("{:x}", default_luid())])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("lancement");
    // Dupliquer la poignée en lecture seule dans le fils (sans l'automate du principal, qui bloquerait déjà le Step).
    let remote = unsafe {
        let me = GetCurrentProcess();
        let target = HANDLE(child.as_raw_handle());
        let mut out = HANDLE::default();
        DuplicateHandle(me, HANDLE(file.as_raw_handle()), target, &mut out, GENERIC_READ.0, false, Default::default())
            .expect("DuplicateHandle");
        out.0 as usize as u64
    };
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    write_message(&mut input, &Message::Hello { role: Role::Main }).unwrap();
    assert_eq!(read_message(&mut output).unwrap(), Some(Message::Hello { role: Role::Decode }));
    write_message(&mut input, &Message::Open { epoch: 1, file_handle: remote, start_us: 0 }).unwrap();
    assert!(matches!(read_message(&mut output).unwrap(), Some(Message::PoolInit(_))));
    // Époque 2 sans `Seek` (comme un `Step` hors séquence par rapport au seek) : rejeté par le décodeur.
    write_message(&mut input, &Message::Step { epoch: 2 }).unwrap();
    input.flush().unwrap();
    loop {
        match read_message(&mut output).unwrap() {
            Some(Message::FrameReady { .. }) => {}
            Some(Message::Error { code }) => {
                assert_eq!(code, ErrorCode::Internal);
                break;
            }
            other => panic!("Error(Internal) attendu, reçu {other:?}"),
        }
    }
    let status = child.wait().expect("arrêt du fils");
    assert_eq!(status.code(), Some(1));
}

// --- 2.16 : indicateur de débit (C74, C75) ---------------------------------------------------------

/// Attend la réponse à un `Stats` envoyé à l'époque `epoch`, en rendant au passage les images reçues entre-temps
/// (le décodeur continue de décoder : rien ne garantit que la réponse arrive avant la prochaine image). Renvoie
/// le débit et le nombre d'images ainsi rendues, à ajouter au compte d'un `play_to_end` qui suit.
fn expect_stats_reply(player: &mut Player, epoch: u32) -> (u32, usize) {
    let end = Instant::now() + WAIT;
    let mut skipped = 0;
    while Instant::now() < end {
        match player.child.next_event(Duration::from_millis(200)) {
            Some(Event::Message(Message::StatsReply { epoch: got, video_bitrate_bps, .. })) => {
                assert_eq!(got, epoch, "époque de la réponse");
                return (video_bitrate_bps, skipped);
            }
            Some(Event::Message(Message::FrameReady { epoch, slot, fence_val, .. })) => {
                player.release(epoch, slot, fence_val);
                skipped += 1;
            }
            other => panic!("StatsReply attendue, reçu {other:?}"),
        }
    }
    panic!("aucune StatsReply en {WAIT:?}");
}

/// C74. GIVEN une lecture en cours WHEN le principal demande les statistiques THEN le décodeur répond (le débit
/// moyen déclaré par l'encodeur de synthèse, non nul) sans s'arrêter, et la lecture continue normalement après.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_a_running_decode_when_stats_is_requested_then_a_reply_comes_and_decoding_continues() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let spec = Spec::new(VideoCodec::H264, 1920, 1080, 60, 600);
    let mut player = Player::open(&video(spec), default_luid(), 0, quick());
    player.expect_pool();
    player.child.send(Message::Stats { epoch: 1 }).expect("Stats");
    let (bitrate, skipped) = expect_stats_reply(&mut player, 1);
    assert!(bitrate > 0, "l'encodeur H.264 de synthèse déclare un débit moyen");
    let seen = player.play_to_end(&spec, Matrix::Bt709).len();
    assert_eq!(skipped + seen, spec.frames as usize, "la lecture continue sans perdre ni dédoubler d'image");
}

/// C74. GIVEN un flux avec un débit déclaré WHEN les statistiques sont demandées plusieurs fois THEN chaque
/// réponse redit le même débit (c'est une valeur du conteneur, pas une mesure instantanée recalculée à chaque
/// fois). Non vérifié ici : le cas « inconnu » (`0`, C75), le générateur de synthèse ne produisant que des fichiers
/// dont le débit moyen est déclaré.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_a_declared_bitrate_when_stats_is_requested_repeatedly_then_always_the_same() {
    let _g = MEASURE_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let spec = Spec::new(VideoCodec::H264, 640, 480, 30, 30);
    let mut player = Player::open(&video(spec), default_luid(), 0, quick());
    player.expect_pool();
    player.child.send(Message::Stats { epoch: 1 }).expect("Stats");
    let (first, _) = expect_stats_reply(&mut player, 1);
    assert!(first > 0);
    for _ in 0..2 {
        player.child.send(Message::Stats { epoch: 1 }).expect("Stats");
        let (bitrate, _) = expect_stats_reply(&mut player, 1);
        assert_eq!(bitrate, first);
    }
}
