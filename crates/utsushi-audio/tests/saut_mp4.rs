//! Sauts audio MP4/MOV/M4A quand une autre piste finit avant la cible : le démultiplexeur isomp4 de Symphonia
//! déplace toutes les pistes et abandonnait le saut (`OutOfRange`), d'où un son muet jusqu'à un retour en arrière.
//! Fixtures ZZ-TEST synthétiques (son de 12 s, image ou sous-titre de 3 s), voir `fixtures/README.md`.
#![cfg(any(windows, target_os = "macos"))]

use std::fs::File;
use std::path::Path;

use utsushi_audio::AudioDecoderSession;

const CIBLE_US: i64 = 8_000_000;
const TOLERANCE_US: i64 = 100_000;

fn ouvrir(nom: &str, start_us: i64) -> AudioDecoderSession {
    let chemin = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(nom);
    let fichier = File::open(chemin).expect("fixture ZZ-TEST");
    AudioDecoderSession::open(fichier, start_us).expect("ouverture session audio")
}

fn son_a(session: &mut AudioDecoderSession, attendu_us: i64) {
    let mut bloc = Vec::new();
    let (_, pts_us) = session.next_block(&mut bloc).expect("bloc").expect("du son, pas une fin de flux");
    assert!((pts_us - attendu_us).abs() <= TOLERANCE_US, "pts {pts_us} au lieu de {attendu_us}");
    assert!(bloc.iter().any(|s| s.abs() > 0.01), "bloc muet");
}

fn saut_et_ouverture(nom: &str) {
    let mut session = ouvrir(nom, 0);
    session.seek(CIBLE_US).expect("saut");
    son_a(&mut session, CIBLE_US);
    session.seek(1_000_000).expect("retour");
    son_a(&mut session, 1_000_000);
    session.seek(CIBLE_US).expect("second saut");
    son_a(&mut session, CIBLE_US);
    son_a(&mut ouvrir(nom, CIBLE_US), CIBLE_US);
}

#[test]
fn given_an_mp4_whose_picture_ends_first_when_placed_past_it_then_the_sound_is_there() {
    saut_et_ouverture("ZZ-TEST-saut-image-courte.mp4");
}

#[test]
fn given_a_mov_whose_picture_ends_first_when_placed_past_it_then_the_sound_is_there() {
    saut_et_ouverture("ZZ-TEST-saut-image-courte.mov");
}

#[test]
fn given_an_m4a_whose_subtitle_ends_first_when_placed_past_it_then_the_sound_is_there() {
    saut_et_ouverture("ZZ-TEST-saut-sous-titre-court.m4a");
}

#[test]
fn given_a_fragmented_mp4_when_placed_past_the_picture_then_the_sound_is_there() {
    saut_et_ouverture("ZZ-TEST-saut-fragmente.mp4");
}

#[test]
fn given_two_sound_tracks_when_switching_past_the_picture_then_each_plays_until_its_own_end() {
    let nom = "ZZ-TEST-saut-deux-pistes.mp4";
    let mut session = ouvrir(nom, 0);
    let (longue, courte) = (2, 3);
    assert_eq!(session.track_id(), longue);

    session.seek(4_000_000).expect("saut après l'image");
    son_a(&mut session, 4_000_000);
    session.select_track(courte).expect("piste de 5 s");
    assert_eq!(session.track_id(), courte);
    let ici = session.position_us();
    son_a(&mut session, ici);

    session.seek(CIBLE_US).expect("au-delà de la piste choisie");
    assert_eq!(session.next_block(&mut Vec::new()), Ok(None), "fin de flux sans erreur");
    session.seek(1_000_000).expect("retour");
    son_a(&mut session, 1_000_000);

    session.select_track(longue).expect("retour à la première piste");
    session.seek(CIBLE_US).expect("saut");
    son_a(&mut session, CIBLE_US);
}

fn fixture(nom: &str) -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(nom)).expect("fixture ZZ-TEST")
}

struct Temporaire(std::path::PathBuf);

impl Temporaire {
    fn new(nom: &str, octets: &[u8]) -> Self {
        let chemin = std::env::temp_dir().join(format!("ZZ-TEST-saut-{}-{nom}", std::process::id()));
        std::fs::write(&chemin, octets).expect("écriture ZZ-TEST");
        Self(chemin)
    }

    fn ouvrir(&self) -> Result<AudioDecoderSession, utsushi_ipc::ErrorCode> {
        AudioDecoderSession::open(File::open(&self.0).expect("ouverture ZZ-TEST"), 0)
    }
}

impl Drop for Temporaire {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// WAV PCM 16 bits mono 48 kHz de 0,5 s.
fn wav() -> Vec<u8> {
    let donnees: Vec<u8> =
        (0..24_000).flat_map(|i| ((i % 100) * 200i32 - 10_000).to_le_bytes()[..2].to_vec()).collect();
    let mut octets = b"RIFF".to_vec();
    octets.extend_from_slice(&(36 + donnees.len() as u32).to_le_bytes());
    octets.extend_from_slice(b"WAVEfmt ");
    for champ in [&16u32.to_le_bytes()[..], &1u16.to_le_bytes(), &1u16.to_le_bytes()] {
        octets.extend_from_slice(champ);
    }
    for champ in [&48_000u32.to_le_bytes()[..], &96_000u32.to_le_bytes(), &2u16.to_le_bytes(), &16u16.to_le_bytes()] {
        octets.extend_from_slice(champ);
    }
    octets.extend_from_slice(b"data");
    octets.extend_from_slice(&(donnees.len() as u32).to_le_bytes());
    octets.extend(donnees);
    octets
}

#[test]
fn given_an_mkv_mp3_or_wav_when_placed_past_the_end_then_the_stream_just_ends() {
    for (nom, octets) in [
        ("fin.mkv", fixture("ZZ-TEST-lotpiste-bipiste.mkv")),
        ("fin.mp3", fixture("ZZ-TEST-s2-sine.mp3")),
        ("fin.wav", wav()),
    ] {
        let fichier = Temporaire::new(nom, &octets);
        let mut session = fichier.ouvrir().expect(nom);
        session.seek(60_000_000).expect(nom);
        assert_eq!(session.next_block(&mut Vec::new()), Ok(None), "{nom}");
        session.seek(0).expect(nom);
        assert!(session.next_block(&mut Vec::new()).expect(nom).is_some(), "{nom}");
    }
}

#[test]
fn given_a_damaged_sound_track_when_switching_with_the_mask_on_then_the_previous_track_goes_on() {
    let mut octets = fixture("ZZ-TEST-saut-deux-pistes.mp4");
    let fichier = Temporaire::new("abimee.mp4", &octets);
    let mut session = fichier.ouvrir().expect("ouverture");
    session.seek(4_000_000).expect("saut après l'image");
    son_a(&mut session, 4_000_000);
    // Masque actif : la seconde piste son est alors abîmée (troisième `stco`, positions hors du fichier).
    let stco = octets.windows(4).enumerate().filter(|(_, w)| w == b"stco").nth(2).expect("stco").0;
    let nombre = u32::from_be_bytes(octets[stco + 8..stco + 12].try_into().unwrap()) as usize;
    octets[stco + 12..stco + 12 + 4 * nombre].fill(0xFF);
    std::fs::write(&fichier.0, &octets).expect("écriture ZZ-TEST");
    let avant = session.position_us();
    assert_eq!(session.select_track(3), Err(utsushi_ipc::ErrorCode::CorruptMedia), "piste abîmée refusée");
    assert_eq!(session.track_id(), 2);
    son_a(&mut session, avant);
    session.seek(CIBLE_US).expect("saut");
    son_a(&mut session, CIBLE_US);
}

#[test]
fn given_a_fragmented_mp4_whose_masked_view_is_refused_when_placed_past_the_end_then_the_stream_just_ends() {
    let mut octets = fixture("ZZ-TEST-saut-fragmente.mp4");
    // Le `trex` de l'image prend l'identifiant du son : la vue masquée garderait deux `trex` pour un seul `trak`.
    let trex = octets.windows(4).position(|w| w == b"trex").expect("trex");
    octets[trex + 8..trex + 12].copy_from_slice(&2u32.to_be_bytes());
    let fichier = Temporaire::new("vue-refusee.mp4", &octets);
    let mut session = fichier.ouvrir().expect("ouverture");
    session.seek(100_000_000).expect("saut au-delà de la fin");
    assert_eq!(session.next_block(&mut Vec::new()), Ok(None));
    session.seek(1_000_000).expect("retour");
    son_a(&mut session, 1_000_000);
}

/// Ouvre, saute après l'image puis lit : seuls une panique ou un blocage font échouer l'essai.
fn eprouver(fichier: &Temporaire) {
    let Ok(mut session) = fichier.ouvrir() else { return };
    if session.seek(400_000).is_ok() {
        let mut bloc = Vec::new();
        for _ in 0..64 {
            if !matches!(session.next_block(&mut bloc), Ok(Some(_))) {
                break;
            }
        }
    }
}

#[test]
fn given_a_small_mp4_truncated_or_with_one_byte_changed_then_neither_panic_nor_loop() {
    let octets = fixture("ZZ-TEST-saut-petit.mp4");
    for longueur in 0..octets.len() {
        eprouver(&Temporaire::new("tronque.mp4", &octets[..longueur]));
    }
    for position in 0..octets.len() {
        let mut change = octets.clone();
        change[position] ^= 0xFF;
        eprouver(&Temporaire::new("change.mp4", &change));
    }
}
