//! Transport de M.5b (`docs/LOT-MACOS.md`) avec de vrais fils confinés : les paquets vont d'un fils à l'autre sans passer
//! par le principal, et chaque surface est vérifiée avant d'être rendue (CM13). Aucun décodeur matériel.

#![cfg(target_os = "macos")]

mod commun_macos;

use std::fs::File;
use std::time::Duration;

use commun_macos::{Scratch, fake_child, is_running, launcher, role_name};
use objc2_io_surface::IOSurfaceLockOptions;
use utsushi_ipc::{IpcError, Kind, Message, SeekMode};
use utsushi_process::{
    Child, ChildRole, ChildSpec, Event, Failure, Image, Launcher, SendError, SpawnError, Timeouts, packet_link,
};

const LIMIT: Duration = Duration::from_secs(15);

fn spec(role: ChildRole, mode: &str) -> ChildSpec {
    let args = [role_name(role), "aucune", &format!("session-{mode}")].map(String::from).into();
    ChildSpec { exe: fake_child(), args, role }
}

fn expect_message(event: Option<Event>, kind: Kind) -> Message {
    match event {
        Some(Event::Message(message)) if message.kind() == kind => message,
        other => panic!("{kind:?} attendu, reçu {other:?}"),
    }
}

/// Un fils de décodage qui vient d'annoncer son pool.
fn decoder(launcher: &Launcher, mode: &str) -> Child {
    let mut child = launcher.supervise(&spec(ChildRole::Decode, mode), Timeouts::default()).expect("lancement");
    expect_message(child.next_event(LIMIT), Kind::Hello);
    child.open_packets(&mut Some(packet_link().unwrap().0), 1, 0).expect("open");
    expect_message(child.next_event(LIMIT), Kind::PoolInit);
    child
}

/// Le premier octet de luminance : le faux fils y écrit le numéro de l'image.
fn luma(image: &Image) -> u8 {
    let surface = image.surface();
    // SAFETY : surface vérifiée et verrouillée ; lecture volatile, car le fils peut encore y écrire.
    unsafe {
        assert_eq!(surface.lock(IOSurfaceLockOptions::ReadOnly, std::ptr::null_mut()), 0);
        let value = surface.base_address_of_plane(0).cast::<u8>().read_volatile();
        surface.unlock(IOSurfaceLockOptions::ReadOnly, std::ptr::null_mut());
        value
    }
}

#[test]
fn les_images_arrivent_avec_leur_annonce_et_partent_avec_leur_liberation() {
    let launcher = launcher();
    let mut child = decoder(&launcher, "une-image-puis-une-autre");
    for fence_val in 1..=2 {
        assert!(child.image(0).is_none());
        expect_message(child.next_event(LIMIT), Kind::FrameReady);
        assert_eq!(child.image(0).map(luma), Some(fence_val as u8));
        assert!(child.image(1).is_none() && child.image(u32::MAX).is_none());
        child.send(Message::FrameRelease { epoch: 1, slot: 0, fence_val }).expect("libération");
    }
}

#[test]
fn les_images_d_avant_un_saut_sont_ecartees_avec_leurs_surfaces() {
    let launcher = launcher();
    let mut child = decoder(&launcher, "images-avant-un-saut");
    expect_message(child.next_event(LIMIT), Kind::FrameReady);
    assert_eq!(child.image(0).map(luma), Some(1));
    child.seek(2, SeekMode::Precise, 0).expect("saut");
    assert!(child.image(0).is_none(), "le fils peut réécrire l'image");
    let message = expect_message(child.next_event(LIMIT), Kind::FrameReady);
    assert!(matches!(message, Message::FrameReady { epoch: 2, fence_val: 3, .. }), "{message:?}");
    assert_eq!(child.image(0).map(luma), Some(3));
    assert!(child.image(1).is_none());
}

/// CM14 : sinon le fils réécrirait l'image affichée en croyant l'autre emplacement rendu.
#[test]
fn une_surface_deja_tenue_ne_peut_pas_revenir_dans_un_autre_emplacement() {
    let launcher = launcher();
    let mut child = decoder(&launcher, "images-de-meme-surface");
    expect_message(child.next_event(LIMIT), Kind::FrameReady);
    let expected = Failure::Ipc(IpcError::InvalidField("surface_in_use"));
    assert_eq!(child.next_event(LIMIT), Some(Event::Failed(expected)));
    assert!(!is_running(child.pid()));
}

#[test]
fn un_fils_qui_garde_sa_surface_verrouillee_ne_bloque_pas_le_principal() {
    let launcher = launcher();
    let mut child = decoder(&launcher, "surface-verrouillee");
    let start = std::time::Instant::now();
    expect_message(child.next_event(LIMIT), Kind::FrameReady);
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
}

/// CM13 : un fils compromis est arrêté, et le principal continue avec un autre.
#[test]
fn une_image_absente_ou_hors_contrat_tue_le_fils() {
    let launcher = launcher();
    for (mode, field) in [
        ("image-sans-surface", "surface"),
        ("image-d-un-autre-numero", "surface"),
        ("image-d-un-autre-port", "surface"),
        ("image-d-un-autre-format", "surface_format"),
        ("image-d-une-autre-taille", "surface_size"),
        ("image-aux-lignes-longues", "surface_row"),
        ("image-demesuree", "surface_allocation"),
    ] {
        let mut child = decoder(&launcher, mode);
        let expected = Failure::Ipc(IpcError::InvalidField(field));
        assert_eq!(child.next_event(LIMIT), Some(Event::Failed(expected)), "{mode}");
        assert!(!is_running(child.pid()) && child.image(0).is_none(), "{mode}");
    }
    let mut child = decoder(&launcher, "une-image-puis-une-autre");
    expect_message(child.next_event(LIMIT), Kind::FrameReady);
}

#[test]
fn les_paquets_vont_d_un_fils_a_l_autre() {
    let scratch = Scratch::new("liaison");
    let media = File::open(scratch.write("media")).unwrap();
    let launcher = launcher();
    let (for_demuxer, for_decoder) = packet_link().unwrap();
    let demuxer = spec(ChildRole::Analyze, "envoie-des-paquets");
    let mut demuxer = launcher.supervise_demux(&demuxer, for_demuxer, Timeouts::default()).expect("analyse");
    let decoder = spec(ChildRole::Decode, "recoit-des-paquets");
    let mut decoder = launcher.supervise(&decoder, Timeouts::default()).expect("décodage");
    let mut for_decoder = Some(for_decoder);
    // Trop tôt, puis mal demandé : la liaison n'est pas perdue.
    assert!(matches!(decoder.open_packets(&mut for_decoder, 1, 0), Err(SendError::Refused(_))));
    expect_message(decoder.next_event(LIMIT), Kind::Hello);
    assert!(matches!(decoder.open_packets(&mut for_decoder, 1, -1), Err(SendError::Refused(_))));
    assert!(matches!(decoder.open_packets(&mut None, 1, 0), Err(SendError::Refused(_))));
    decoder.open_packets(&mut for_decoder, 1, 0).expect("open");
    assert!(for_decoder.is_none());

    let refused = |result: Result<(), SendError>| assert!(matches!(result, Err(SendError::Refused(_))), "{result:?}");
    expect_message(demuxer.next_event(LIMIT), Kind::Hello);
    refused(demuxer.seek(5, SeekMode::Keyframe, 7));
    demuxer.open(&media, 1, 0).expect("open");
    expect_message(demuxer.next_event(LIMIT), Kind::Probe);
    refused(demuxer.seek(1, SeekMode::Keyframe, 7));
    refused(demuxer.seek(5, SeekMode::Keyframe, -1));
    demuxer.seek(5, SeekMode::Keyframe, 7).expect("saut");
    assert_eq!(demuxer.next_event(LIMIT), Some(Event::Failed(Failure::Exited(0))));
    assert!(demuxer.has_exited() && !demuxer.is_running());
    // La fin du premier fils ferme la liaison : le principal n'en garde rien.
    assert_eq!(decoder.next_event(LIMIT), Some(Event::Failed(Failure::Exited(7))));
}

#[test]
fn seul_un_fils_d_analyse_peut_lire_en_continu() {
    let launcher = launcher();
    let error =
        launcher.supervise_demux(&spec(ChildRole::Audio, "attend"), packet_link().unwrap().0, Timeouts::default());
    assert_eq!(error.unwrap_err(), SpawnError::InvalidExecutable);
}
