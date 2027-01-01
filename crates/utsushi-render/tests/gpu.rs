//! Tests qui exigent un GPU matériel : le runner de la CI n'en a pas (WARP seulement), ils sont donc marqués
//! `#[ignore]` et lancés par `scripts/verify.ps1` (`cargo test -p utsushi-render -- --ignored`).
//!
//! Chaque test joue le fils de décodage avec le producteur de synthèse (`tests/support`), dans le même processus.
#![cfg(windows)]
#![allow(unsafe_code)]

mod support;

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use support::pattern::{self, bars_ok, mids_ok, read_number};
use support::{Producer, Spec};
use utsushi_ipc::ColorMatrix;
use utsushi_render::matrix::{Matrix, MatrixSource};
use utsushi_render::{
    ColorSetting, FENCE_TIMEOUT, Presented, RenderError, Renderer, RendererConfig, SharedObject, SourceProcess,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

const GPU_REQUIS: &str = "GPU matériel requis : cargo test -p utsushi-render -- --ignored";

/// Sérialise les tests GPU dans ce binaire : 16 instances DX12/D3D11 + `OpenSharedHandle` + `destroy()`
/// concurrentes dans le même processus provoquent des `STATUS_ACCESS_VIOLATION` aléatoires dans le pilote (#180).
static GPU_TEST_LOCK: Mutex<()> = Mutex::new(());

fn gpu_lock() -> MutexGuard<'static, ()> {
    GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn renderer(config: RendererConfig) -> Renderer {
    Renderer::new(config, None).expect("un GPU matériel avec NV12 et partage NT")
}

/// Un rendu hors écran, un producteur et le pool importé.
fn rig(spec: Spec) -> (Renderer, Producer) {
    let mut renderer = renderer(RendererConfig::default());
    let producer = Producer::new(renderer.luid(), spec).expect("producteur de synthèse");
    renderer.import_pool(&producer.pool_init(renderer.luid()), SourceProcess::Current).expect("import du pool");
    (renderer, producer)
}

fn pixels(c: &utsushi_render::Capture) -> impl Fn(usize, usize) -> [u8; 3] + '_ {
    |x, y| c.rgb(x as u32, y as u32)
}

// --- C1, C2, C7 : images justes -------------------------------------------------------------------------------

#[test]
#[ignore = "GPU matériel requis"]
fn trois_cents_images_a_720p_sont_toutes_justes() {
    let _gpu = gpu_lock();
    let _ = GPU_REQUIS;
    let (mut r, mut p) = rig(Spec { width: 1280, height: 720, ..Spec::default() });
    let (w, h) = (1280, 720);
    let mut free: Vec<usize> = (0..5).collect();
    let mut wrong = 0;
    for n in 0..300u32 {
        let slot = free.pop().expect("un emplacement libre");
        let value = p.produce(slot, n);
        assert_eq!(r.show(slot as u32, value).unwrap(), Presented::Yes);
        let c = r.capture().unwrap();
        if !bars_ok(w, h, pixels(&c)) || !mids_ok(w, h, pixels(&c)) || read_number(w, h, pixels(&c)) != n {
            wrong += 1;
        }
        free.extend(r.take_releasable().unwrap().into_iter().map(|rel| rel.slot as usize));
    }
    assert_eq!(wrong, 0, "images fausses sur 300");
}

#[test]
#[ignore = "GPU matériel requis"]
fn une_image_reste_tenue_tant_qu_elle_n_est_pas_remplacee_et_lue() {
    let _gpu = gpu_lock();
    let (mut r, mut p) = rig(Spec::default());
    let v0 = p.produce(0, 7);
    r.show(0, v0).unwrap();
    // Pause (C2) : redessiner ne change pas l'image et ne rend rien.
    let before = r.capture().unwrap();
    for _ in 0..3 {
        r.redraw().unwrap();
        assert!(r.take_releasable().unwrap().is_empty());
    }
    assert_eq!(r.capture().unwrap().bgra, before.bgra);
    let v1 = p.produce(1, 8);
    r.show(1, v1).unwrap();
    let released = r.quiesce_then_poll();
    assert_eq!(released, vec![(0, v0)]);
}

trait Quiesce {
    /// Attend le GPU puis rend ce qui est rendable (le test n'a pas de seek à émettre).
    fn quiesce_then_poll(&mut self) -> Vec<(u32, u64)>;
}

impl Quiesce for Renderer {
    fn quiesce_then_poll(&mut self) -> Vec<(u32, u64)> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let released = self.take_releasable().unwrap();
            if !released.is_empty() || Instant::now() > deadline {
                return released.into_iter().map(|r| (r.slot, r.fence_val)).collect();
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

// --- C5 : matrices -----------------------------------------------------------------------------------------------

#[test]
#[ignore = "GPU matériel requis"]
fn les_deux_matrices_annoncees_reproduisent_les_couleurs() {
    let _gpu = gpu_lock();
    for (matrix, announced) in [(Matrix::Bt601, ColorMatrix::Bt601), (Matrix::Bt709, ColorMatrix::Bt709)] {
        let spec = Spec { encoded_with: matrix, announced, ..Spec::default() };
        let (mut r, mut p) = rig(spec);
        let v = p.produce(0, 3);
        r.show(0, v).unwrap();
        let c = r.capture().unwrap();
        assert!(bars_ok(640, 360, pixels(&c)), "barres en {matrix:?}");
        assert!(mids_ok(640, 360, pixels(&c)), "couleurs intermédiaires en {matrix:?}");
    }
}

#[test]
#[ignore = "GPU matériel requis"]
fn sans_matrice_dans_le_flux_l_heuristique_est_appliquee_et_signalee() {
    let _gpu = gpu_lock();
    for (w, h, matrix) in [(640, 360, Matrix::Bt601), (1280, 720, Matrix::Bt709)] {
        let spec =
            Spec { width: w, height: h, encoded_with: matrix, announced: ColorMatrix::Unknown, ..Spec::default() };
        let mut r = renderer(RendererConfig::default());
        let mut p = Producer::new(r.luid(), spec).unwrap();
        let report = r.import_pool(&p.pool_init(r.luid()), SourceProcess::Current).unwrap();
        assert_eq!(report.matrix.matrix, matrix);
        assert!(report.matrix.must_be_reported());
        let v = p.produce(0, 1);
        r.show(0, v).unwrap();
        let c = r.capture().unwrap();
        assert!(bars_ok(w as usize, h as usize, pixels(&c)) && mids_ok(w as usize, h as usize, pixels(&c)));
    }
}

#[test]
#[ignore = "GPU matériel requis"]
fn la_preference_change_la_matrice_a_chaud() {
    let _gpu = gpu_lock();
    let (mut r, mut p) = rig(Spec { encoded_with: Matrix::Bt709, announced: ColorMatrix::Bt709, ..Spec::default() });
    let v = p.produce(0, 1);
    r.show(0, v).unwrap();
    assert!(mids_ok(640, 360, pixels(&r.capture().unwrap())));
    // L'utilisateur force BT.601 : les couleurs intermédiaires dévient (la preuve que le réglage agit).
    let applied = r.set_color_setting(ColorSetting::Bt601).unwrap().expect("pool importé");
    assert_eq!((applied.matrix, applied.source), (Matrix::Bt601, MatrixSource::Preference));
    assert!(!mids_ok(640, 360, pixels(&r.capture().unwrap())));
    r.set_color_setting(ColorSetting::Auto).unwrap();
    assert!(mids_ok(640, 360, pixels(&r.capture().unwrap())));
}

// --- C12 : adaptateur ----------------------------------------------------------------------------------------------

#[test]
#[ignore = "GPU matériel requis"]
fn un_autre_adaptateur_est_refuse_avant_toute_ouverture() {
    let _gpu = gpu_lock();
    let mut r = renderer(RendererConfig::default());
    let p = Producer::new(r.luid(), Spec::default()).unwrap();
    let mut announce = p.pool_init(r.luid());
    announce.luid ^= 1;
    // Des poignées qui n'existent pas : si le principal les ouvrait avant le LUID, l'erreur serait autre.
    announce.handles = vec![0x7fff_fff0; 1];
    announce.fence = 0x7fff_fff4;
    let err = r.import_pool(&announce, SourceProcess::Current).unwrap_err();
    assert!(matches!(err, RenderError::AdapterMismatch { .. }), "{err}");
    assert!(!err.blames_child());
    assert!(err.to_string().contains("autre GPU"));
}

// --- C13 : fence --------------------------------------------------------------------------------------------------

#[test]
#[ignore = "GPU matériel requis"]
fn une_fence_jamais_signalee_donne_une_erreur_apres_le_delai_puis_le_rendu_reste_utilisable() {
    let _gpu = gpu_lock();
    let mut renderer = renderer(RendererConfig { fence_timeout: Duration::from_millis(300), ..Default::default() });
    let mut p = Producer::new(renderer.luid(), Spec::default()).unwrap();
    renderer.import_pool(&p.pool_init(renderer.luid()), SourceProcess::Current).unwrap();
    let never = p.never_signalled_value();
    let started = Instant::now();
    let err = renderer.show(0, never).unwrap_err();
    let waited = started.elapsed();
    assert!(matches!(err, RenderError::FenceTimeout { fence_val, .. } if fence_val == never), "{err}");
    assert!(err.blames_child());
    assert!(waited >= Duration::from_millis(250) && waited < Duration::from_secs(2), "attente de {waited:?}");
    // Rien n'a été montré, l'état est intact : une image valide passe ensuite.
    assert!(matches!(renderer.capture(), Err(RenderError::NothingToShow)));
    let value = p.produce(1, 42);
    renderer.show(1, value).unwrap();
    assert_eq!(read_number(640, 360, pixels(&renderer.capture().unwrap())), 42);
}

#[test]
fn le_delai_de_fence_par_defaut_est_de_deux_secondes() {
    assert_eq!(FENCE_TIMEOUT, Duration::from_secs(2));
    assert_eq!(RendererConfig::default().fence_timeout, Duration::from_secs(2));
}

// --- C16 : annonces mensongères ----------------------------------------------------------------------------------------

fn mismatch_field(spec: Spec) -> (&'static str, bool) {
    let mut r = renderer(RendererConfig::default());
    let p = Producer::new(r.luid(), spec).unwrap();
    match r.import_pool(&p.pool_init(r.luid()), SourceProcess::Current) {
        Err(e @ RenderError::TextureMismatch { field, .. }) => (field, e.blames_child()),
        other => panic!("écart attendu, obtenu {other:?}"),
    }
}

#[test]
#[ignore = "GPU matériel requis"]
fn une_texture_plus_petite_que_l_annonce_est_refusee() {
    let _gpu = gpu_lock();
    let spec = Spec { width: 1280, height: 720, lie_size: Some((640, 360)), ..Spec::default() };
    assert_eq!(mismatch_field(spec), ("largeur", true));
    let spec = Spec { width: 640, height: 360, lie_size: Some((640, 180)), ..Spec::default() };
    assert_eq!(mismatch_field(spec), ("hauteur", true));
}

#[test]
#[ignore = "GPU matériel requis"]
fn une_texture_d_un_autre_format_que_le_nv12_annonce_est_refusee() {
    let _gpu = gpu_lock();
    // DXGI_FORMAT_R8_UNORM (61) et DXGI_FORMAT_B8G8R8A8_UNORM (87).
    for format in [61, 87] {
        let spec = Spec { lie_format: Some(DXGI_FORMAT(format)), ..Spec::default() };
        assert_eq!(mismatch_field(spec), ("format", true), "format {format}");
    }
}

#[test]
#[ignore = "GPU matériel requis"]
fn une_poignee_qui_n_est_pas_une_texture_est_refusee() {
    let _gpu = gpu_lock();
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    let mut r = renderer(RendererConfig::default());
    let p = Producer::new(r.luid(), Spec::default()).unwrap();
    let good = p.pool_init(r.luid());
    // Copies des poignées (valeurs distinctes, même objet) : le contrat refuse deux fois la même valeur.
    let fence_copy = p.fence_handle.try_clone().unwrap();
    let texture_copy = p.handles[0].try_clone().unwrap();
    let fence = fence_copy.as_raw_handle() as usize as u64;
    let texture = texture_copy.as_raw_handle() as usize as u64;
    // Un événement Windows : une vraie poignée, mais pas une ressource D3D (fermée par OwnedHandle).
    let event = unsafe {
        let raw = windows::Win32::System::Threading::CreateEventW(None, false, false, None).unwrap();
        OwnedHandle::from_raw_handle(raw.0)
    };
    let event_raw = event.as_raw_handle() as usize as u64;
    for (label, handles, fence_value, object) in [
        ("fence à la place d'une texture", vec![fence], good.fence, SharedObject::Texture(0)),
        ("événement à la place d'une texture", vec![event_raw], good.fence, SharedObject::Texture(0)),
        ("poignée inexistante", vec![0x7fff_fff0], good.fence, SharedObject::Texture(0)),
        ("texture à la place de la fence", good.handles.clone(), texture, SharedObject::Fence),
        ("événement à la place de la fence", good.handles.clone(), event_raw, SharedObject::Fence),
    ] {
        let mut announce = good.clone();
        announce.handles = handles;
        announce.fence = fence_value;
        match r.import_pool(&announce, SourceProcess::Current) {
            Err(e @ RenderError::HandleRejected { object: got, .. }) => {
                assert_eq!(got, object, "{label}");
                assert!(e.blames_child());
            }
            other => panic!("{label} : refus attendu, obtenu {other:?}"),
        }
    }
    // Même valeur de poignée pour la fence et une texture : hors du contrat, refusé avant toute ouverture.
    let mut announce = good.clone();
    announce.handles[0] = good.fence;
    let err = r.import_pool(&announce, SourceProcess::Current).unwrap_err();
    assert!(matches!(err, RenderError::InvalidAnnouncement(_)) && err.blames_child(), "{err}");
    // Après tous ces refus, l'import légitime réussit encore.
    r.import_pool(&good, SourceProcess::Current).expect("le rendu reste utilisable");
}

#[test]
#[ignore = "GPU matériel requis"]
fn un_emplacement_hors_du_pool_est_refuse_a_l_affichage() {
    let _gpu = gpu_lock();
    let (mut r, mut p) = rig(Spec::default());
    let v = p.produce(0, 0);
    for slot in [5, 15, 16, u32::MAX] {
        let err = r.show(slot, v).unwrap_err();
        assert!(matches!(err, RenderError::SlotOutOfPool { pool_len: 5, .. }), "{slot} : {err}");
    }
    // Aucun pool : même refus.
    let mut empty = renderer(RendererConfig::default());
    assert!(matches!(empty.show(0, 1), Err(RenderError::SlotOutOfPool { pool_len: 0, .. })));
}

#[test]
#[ignore = "GPU matériel requis"]
fn un_second_pool_est_refuse_sauf_apres_release_pool() {
    let _gpu = gpu_lock();
    let (mut r, p) = rig(Spec::default());
    let again = p.pool_init(r.luid());
    assert!(matches!(r.import_pool(&again, SourceProcess::Current), Err(RenderError::PoolAlreadyImported)));
    r.release_pool().unwrap();
    r.import_pool(&again, SourceProcess::Current).expect("nouveau pool après release_pool");
}

// --- Seek (docs/IPC.md) -----------------------------------------------------------------------------------------

#[test]
#[ignore = "GPU matériel requis"]
fn avant_un_seek_les_images_tenues_sont_abandonnees() {
    let _gpu = gpu_lock();
    let (mut r, mut p) = rig(Spec::default());
    for n in 0..3u32 {
        let v = p.produce(n as usize, n);
        r.show(n, v).unwrap();
    }
    r.quiesce_for_seek().unwrap();
    // Plus rien n'est tenu : ni à rendre (l'`Open` du seek les rend toutes), ni à redessiner.
    assert!(r.take_releasable().unwrap().is_empty());
    assert!(matches!(r.capture(), Err(RenderError::NothingToShow)));
    // La première image de la nouvelle époque s'affiche normalement.
    let v = p.produce(0, 99);
    r.show(0, v).unwrap();
    assert_eq!(read_number(640, 360, pixels(&r.capture().unwrap())), 99);
}

// --- Périphérique perdu ---------------------------------------------------------------------------------------------

#[test]
#[ignore = "GPU matériel requis"]
fn un_peripherique_perdu_donne_une_erreur_lisible() {
    let _gpu = gpu_lock();
    let (mut r, mut p) = rig(Spec::default());
    let v = p.produce(0, 0);
    r.show(0, v).unwrap();
    r.destroy_device_for_test();
    // wgpu annonce la perte au sondage suivant : le principal sonde à chaque image (`take_releasable`).
    let deadline = Instant::now() + Duration::from_secs(5);
    let err = loop {
        match r.take_releasable() {
            Err(e) => break e,
            Ok(_) if Instant::now() > deadline => panic!("la perte n'a pas été signalée"),
            Ok(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    // Ensuite, tout appel échoue de la même façon, sans plantage.
    assert!(matches!(r.show(1, p.produce(1, 1)), Err(RenderError::DeviceLost(_))));
    assert!(matches!(r.redraw(), Err(RenderError::DeviceLost(_))));
    assert!(matches!(err, RenderError::DeviceLost(_)), "{err}");
    assert!(!err.blames_child());
    assert!(err.to_string().contains("rouvrez le fichier"), "{err}");
}

/// #26 : le périphérique est retiré comme après une réinitialisation du pilote. Un second rendu s'ouvre sur la même
/// fenêtre (jamais affichée) dès que le premier est détruit, et montre une image.
#[test]
#[ignore = "GPU matériel requis"]
fn given_a_removed_device_when_the_renderer_is_replaced_then_the_same_window_shows_images_again() {
    use utsushi_render::{PhysicalRect, VideoWindow, WindowTarget};
    let _gpu = gpu_lock();
    let parent = support::hidden_top_level_window();
    let child = VideoWindow::create(parent.hwnd()).expect("fenêtre fille");
    child.place(PhysicalRect { x: 0, y: 0, width: 800, height: 450 }).unwrap();
    for round in 0..3u32 {
        // SAFETY : `child` survit au rendu, détruit à la fin de chaque tour.
        let target = unsafe { WindowTarget::from_hwnd(child.hwnd(), 800, 450) };
        let mut r = Renderer::new(RendererConfig::default(), Some(target)).expect("rendu recréé");
        assert!(!r.is_device_lost());
        let mut p = Producer::new(r.luid(), Spec::default()).unwrap();
        r.import_pool(&p.pool_init(r.luid()), SourceProcess::Current).unwrap();
        let v = p.produce(0, round);
        assert_eq!(r.show(0, v).unwrap(), Presented::Yes);
        assert_eq!(read_number(640, 360, pixels(&r.capture().unwrap())), round);
        r.remove_device_for_test();
        // Sans aucune image à montrer (pause), la perte est vue tout de suite.
        assert!(r.is_device_lost());
        assert!(matches!(r.take_releasable(), Err(RenderError::DeviceLost(_))));
        assert!(matches!(r.show(0, v), Err(RenderError::DeviceLost(_))));
    }
}

// --- C7 : fenêtre fille et surface ------------------------------------------------------------------------------------

#[test]
#[ignore = "GPU matériel requis"]
fn la_surface_d_une_fenetre_fille_affiche_et_suit_les_redimensionnements() {
    let _gpu = gpu_lock();
    use utsushi_render::{PhysicalRect, VideoWindow, WindowTarget};
    let parent = support::hidden_top_level_window();
    let child = VideoWindow::create(parent.hwnd()).expect("fenêtre fille");
    child.place(PhysicalRect { x: 0, y: 0, width: 800, height: 450 }).unwrap();
    // SAFETY : `child` est déclarée avant `renderer` dans le test et le survit donc ; l'ordre inverse de
    // destruction (rendu d'abord) est celui que le contrat exige.
    let target = unsafe { WindowTarget::from_hwnd(child.hwnd(), 800, 450) };
    let mut renderer = Renderer::new(RendererConfig::default(), Some(target)).expect("rendu sur fenêtre");
    let mut p = Producer::new(renderer.luid(), Spec::default()).unwrap();
    renderer.import_pool(&p.pool_init(renderer.luid()), SourceProcess::Current).unwrap();
    let mut free: Vec<usize> = (0..5).collect();
    for n in 0..60u32 {
        let slot = free.pop().expect("emplacement");
        let v = p.produce(slot, n);
        assert_eq!(renderer.show(slot as u32, v).unwrap(), Presented::Yes);
        if n == 20 {
            child.place(PhysicalRect { x: 0, y: 0, width: 1000, height: 300 }).unwrap();
            renderer.resize(1000, 300).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while free.is_empty() && Instant::now() < deadline {
            free.extend(renderer.take_releasable().unwrap().into_iter().map(|r| r.slot as usize));
        }
        free.extend(renderer.take_releasable().unwrap().into_iter().map(|r| r.slot as usize));
    }
    // La taille nulle d'une fenêtre réduite est ignorée sans erreur.
    renderer.resize(0, 0).unwrap();
    assert_eq!(read_number(640, 360, pixels(&renderer.capture().unwrap())), 59);
    drop(renderer);
    drop(child);
    let _ = pattern::BITS;
}

#[test]
#[ignore = "GPU matériel requis"]
fn un_luid_nul_est_refuse_avant_toute_ouverture() {
    let _gpu = gpu_lock();
    let mut r = renderer(RendererConfig::default());
    let p = Producer::new(r.luid(), Spec::default()).unwrap();
    let mut announce = p.pool_init(r.luid());
    announce.luid = 0;
    announce.handles = vec![0x7fff_fff0; 1];
    announce.fence = 0x7fff_fff4;
    let err = r.import_pool(&announce, SourceProcess::Current).unwrap_err();
    assert!(matches!(err, RenderError::AdapterMismatch { announced: 0, .. }), "{err}");
}

#[test]
#[ignore = "GPU matériel requis"]
fn a5_given_pool_announced_p010_with_nv12_texture_when_imported_then_rejected_and_usable() {
    let _gpu = gpu_lock();
    let mut r = renderer(RendererConfig::default());
    let mut p = Producer::new(r.luid(), Spec::default()).unwrap();
    let mut lying = p.pool_init(r.luid());
    lying.pixel_format = utsushi_ipc::PixelFormat::P010;
    let err = r.import_pool(&lying, SourceProcess::Current).unwrap_err();
    assert!(
        matches!(err, RenderError::TextureMismatch { field: "format", .. }),
        "A5 attendu TextureMismatch(format), obtenu {err:?}"
    );
    // Le rendu reste utilisable apres le refus : un vrai pool NV12 s'importe et s'affiche.
    r.import_pool(&p.pool_init(r.luid()), SourceProcess::Current).expect("import NV12 apres refus A5");
    let v = p.produce(0, 42);
    assert_eq!(r.show(0, v).unwrap(), Presented::Yes);
    assert_eq!(read_number(640, 360, pixels(&r.capture().unwrap())), 42);
}
