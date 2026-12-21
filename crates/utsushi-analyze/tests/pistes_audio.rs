//! Sonde des pistes audio (sous-lot P.1 de `docs/LOT-PISTES-AUDIO.md`, issue #6) : codec, canaux, fréquence,
//! piste par défaut et langue pour MP4/MOV et MKV, avec des bornes qui ne refusent jamais le fichier ; une
//! structure de fichiers invalide reste une erreur typée.
//! Un comportement observable par test ; fichiers fabriqués par du code (aucun média réel).

mod commun;

use std::io::{self, Cursor, Read, Seek, SeekFrom};

use commun::assert_contract;
use utsushi_analyze::corpus::*;
use utsushi_analyze::corpus_mkv::{
    SynthAudioTrack, avcc_high_8_bit, build_reference_mkv, ebml_elem, ebml_id, ebml_size, ebml_uint,
    make_audio_track_entry,
};
use utsushi_analyze::{ProbeError, probe};
use utsushi_ipc::limits::{MAX_TITLE_LEN, MAX_TRACKS};
use utsushi_ipc::{Codec, ProbeInfo, TrackInfo, TrackKind};

// --- MP4 / MOV ------------------------------------------------------------------------------------

fn sonde_mp4(traks: &[&[u8]]) -> ProbeInfo {
    let mvhd = mvhd_v0(1000, 60_000);
    let mut enfants: Vec<&[u8]> = vec![&mvhd];
    enfants.extend_from_slice(traks);
    let film = concat(&[&ftyp(), &container(b"moov", &enfants)]);
    let info = probe(Cursor::new(film)).expect("film valide");
    assert_contract(&info);
    info
}

struct FailingReader {
    inner: Cursor<Vec<u8>>,
    fail_at: u64,
}

impl Read for FailingReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let pos = self.inner.position();
        if pos <= self.fail_at && self.fail_at < pos.saturating_add(buf.len() as u64) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "erreur d'E/S de test"));
        }
        self.inner.read(buf)
    }
}

impl Seek for FailingReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

fn piste_son(tkhd: Option<&[u8]>, langue: Option<&[u8; 3]>, stsd: Option<&[u8]>) -> Vec<u8> {
    trak_described(tkhd, &mdhd_language(langue), &hdlr_named(b"soun", b"Son\0"), stsd)
}

fn premiere_piste_son(stsd: &[u8]) -> TrackInfo {
    let info = sonde_mp4(&[&piste_son(None, None, Some(stsd))]);
    assert_eq!(info.tracks.len(), 1);
    info.tracks[0].clone()
}

/// P1. GIVEN une piste AAC stéréo 48 kHz, activée, en français WHEN on sonde THEN codec, canaux, fréquence, défaut
/// et langue sont renseignés.
#[test]
fn given_une_piste_aac_stereo_activee_en_francais_when_on_sonde_then_ses_metadonnees_sont_renseignees() {
    let tkhd = tkhd_v0_flags(1);
    let stsd = stsd_audio_with(b"mp4a", 0, 2, 48_000);
    let info = sonde_mp4(&[&piste_son(Some(&tkhd), Some(b"fra"), Some(&stsd))]);
    let piste = &info.tracks[0];
    assert_eq!(piste.kind, TrackKind::Audio);
    assert_eq!(piste.codec, Codec::Aac);
    assert_eq!((piste.channels, piste.sample_rate), (2, 48_000));
    assert_eq!(piste.language, Some(*b"fra"));
    assert!(piste.default);
}

#[test]
fn given_des_fourcc_audio_connus_when_on_sonde_then_le_codec_correspond_et_l_inconnu_reste_inconnu() {
    for (fourcc, attendu) in [
        (b"mp4a", Codec::Aac),
        (b"fLaC", Codec::Flac),
        (b"alac", Codec::Alac),
        (b"ac-3", Codec::Ac3),
        (b"ec-3", Codec::Eac3),
        (b"Opus", Codec::Opus),
        (b".mp3", Codec::Mp3),
        (b"sowt", Codec::Pcm),
        (b"twos", Codec::Pcm),
        (b"dtsc", Codec::Unknown),
        (b"xyzw", Codec::Unknown),
    ] {
        let piste = premiere_piste_son(&stsd_audio_with(fourcc, 0, 2, 48_000));
        assert_eq!(piste.codec, attendu, "{}", String::from_utf8_lossy(fourcc));
    }
}

/// P8. GIVEN des canaux ou une fréquence hors bornes WHEN on sonde THEN la valeur devient « inconnue » (0), le
/// fichier n'est pas refusé et la sonde reste conforme au contrat.
#[test]
fn given_des_canaux_ou_une_frequence_hors_bornes_when_on_sonde_then_inconnu_sans_erreur() {
    for canaux in [0u16, 9, 200, u16::MAX] {
        assert_eq!(premiere_piste_son(&stsd_audio_with(b"mp4a", 0, canaux, 48_000)).channels, 0, "{canaux}");
    }
    for canaux in 1u16..=8 {
        assert_eq!(premiere_piste_son(&stsd_audio_with(b"mp4a", 0, canaux, 48_000)).channels, canaux as u8);
    }
    // Le champ 16.16 ne monte pas au-dessus de 65 535 : seule la borne basse est représentable.
    for frequence in [0u32, 1, 7_999] {
        assert_eq!(premiere_piste_son(&stsd_audio_with(b"mp4a", 0, 2, frequence)).sample_rate, 0, "{frequence}");
    }
    for frequence in [8_000u32, 44_100, 48_000, 65_535] {
        assert_eq!(premiere_piste_son(&stsd_audio_with(b"mp4a", 0, 2, frequence)).sample_rate, frequence);
    }
}

#[test]
fn given_une_entree_quicktime_de_version_2_when_on_sonde_then_canaux_et_frequence_sont_inconnus() {
    let piste = premiere_piste_son(&stsd_audio_with(b"sowt", 2, 3, 48_000));
    assert_eq!((piste.codec, piste.channels, piste.sample_rate), (Codec::Pcm, 0, 0));
}

#[test]
fn given_un_tkhd_absent_ou_non_active_when_on_sonde_then_la_piste_n_est_pas_par_defaut() {
    let stsd = stsd_audio_with(b"mp4a", 0, 2, 48_000);
    let desactive = tkhd_v0_flags(0);
    let active = tkhd_v0_flags(0b111);
    let info = sonde_mp4(&[
        &piste_son(None, None, Some(&stsd)),
        &piste_son(Some(&desactive), None, Some(&stsd)),
        &piste_son(Some(&active), None, Some(&stsd)),
    ]);
    let defauts: Vec<bool> = info.tracks.iter().map(|t| t.default).collect();
    assert_eq!(defauts, [false, false, true]);
}

#[test]
fn given_un_stsd_absent_vide_ou_tronque_when_on_sonde_then_piste_audio_sans_detail_et_pas_d_erreur() {
    let vide = boxed(b"stsd", &[0; 16]);
    let tronque = boxed(b"stsd", &[0; 6]);
    // En-tête `stsd` valide, mais l'entrée audio elle-même est coupée après le fourcc.
    let mut entete_coupe = vec![0u8; 4];
    entete_coupe.extend_from_slice(&1u32.to_be_bytes());
    entete_coupe.extend_from_slice(&36u32.to_be_bytes());
    entete_coupe.extend_from_slice(b"mp4a");
    let entree_coupee = boxed(b"stsd", &entete_coupe);
    // Taille d'entrée qui dépasse le reste de `stsd`.
    let mut taille_trop_grande = stsd_audio_with(b"mp4a", 0, 2, 48_000);
    taille_trop_grande[16..20].copy_from_slice(&100u32.to_be_bytes());
    for stsd in [None, Some(vide), Some(tronque), Some(entree_coupee), Some(taille_trop_grande)] {
        let info = sonde_mp4(&[&piste_son(None, None, stsd.as_deref())]);
        let piste = &info.tracks[0];
        assert_eq!(piste.kind, TrackKind::Audio);
        assert_eq!((piste.codec, piste.channels, piste.sample_rate), (Codec::Unknown, 0, 0));
    }
}

/// P8. GIVEN une langue MP4 invalide, indéterminée ou un `mdhd` tronqué WHEN on sonde THEN aucune langue, sans
/// erreur, et les autres métadonnées audio restent lues.
#[test]
fn given_une_langue_mp4_invalide_ou_tronquee_when_on_sonde_then_aucune_langue_sans_erreur() {
    let stsd = stsd_audio_with(b"mp4a", 0, 2, 48_000);
    let mdhd_brut = |packed: u16| {
        let mut p = vec![0u8; 24];
        p[20..22].copy_from_slice(&packed.to_be_bytes());
        boxed(b"mdhd", &p)
    };
    let mdhd_coupe = boxed(b"mdhd", &[0; 21]);
    let mdhd_indetermine = mdhd_language(Some(b"und"));
    for mdhd in [&mdhd_brut(0), &mdhd_brut(0x7FFF), &mdhd_coupe, &mdhd_indetermine] {
        let info = sonde_mp4(&[&trak_described(None, mdhd, &hdlr(b"soun"), Some(&stsd))]);
        let piste = &info.tracks[0];
        assert_eq!(piste.language, None);
        assert_eq!((piste.codec, piste.channels, piste.sample_rate), (Codec::Aac, 2, 48_000));
    }
}

#[test]
fn given_une_piste_video_et_une_piste_texte_when_on_sonde_then_aucun_detail_audio() {
    let video =
        trak_described(None, &mdhd_language(None), &hdlr(b"vide"), Some(&stsd_video_with(b"avc1", 640, 480, &[])));
    let texte =
        trak_described(None, &mdhd_language(None), &hdlr(b"sbtl"), Some(&stsd_audio_with(b"mp4a", 0, 2, 48_000)));
    let info = sonde_mp4(&[&video, &texte]);
    assert_eq!((info.tracks[0].codec, info.tracks[0].channels, info.tracks[0].sample_rate), (Codec::H264, 0, 0));
    assert_eq!((info.tracks[1].codec, info.tracks[1].channels, info.tracks[1].sample_rate), (Codec::Unknown, 0, 0));
}

/// P1/P8. GIVEN un MP4 avec un `stsd` audio en double WHEN il est sondé THEN la vidéo est décrite et la piste
/// audio reste inconnue, sans refuser le fichier.
#[test]
fn given_un_mp4_avec_un_stsd_audio_en_double_when_il_est_sonde_then_la_video_est_decrite_et_la_piste_audio_est_inconnue()
 {
    let stsd = stsd_audio_with(b"mp4a", 0, 2, 48_000);
    let stbl = container(b"stbl", &[&stsd, &stsd]);
    let minf = container(b"minf", &[&stbl]);
    let mdia = container(b"mdia", &[&mdhd_language(None), &hdlr_named(b"soun", &[]), &minf]);
    let audio = container(b"trak", &[&mdia]);
    let video =
        trak_described(None, &mdhd_language(None), &hdlr(b"vide"), Some(&stsd_video_with(b"avc1", 640, 480, &[])));
    let info = sonde_mp4(&[&video, &audio]);
    let video = info.video.expect("vidéo décrite");
    assert_eq!((video.width, video.height), (640, 480));
    let audio = info.tracks.iter().find(|t| t.kind == TrackKind::Audio).expect("piste audio");
    assert_eq!((audio.codec, audio.channels, audio.sample_rate), (Codec::Unknown, 0, 0));
    assert_eq!(audio.language, None);
    assert_eq!(audio.title.as_str(), "");
    assert!(!audio.default);
}

/// P8. GIVEN une erreur d'E/S pendant la lecture du `stsd` audio WHEN on sonde THEN l'erreur remonte, elle
/// n'est pas convertie en métadonnées inconnues.
#[test]
fn given_une_erreur_d_es_sur_le_stsd_audio_when_on_sonde_then_elle_remonte() {
    let stsd = stsd_audio_with(b"mp4a", 0, 2, 48_000);
    let piste = piste_son(None, None, Some(&stsd));
    let film = concat(&[&ftyp(), &container(b"moov", &[&mvhd_v0(1000, 60_000), &piste])]);
    let stsd_pos = film.windows(4).rposition(|w| w == b"stsd").expect("stsd") as u64;
    let lecteur = FailingReader { inner: Cursor::new(film), fail_at: stsd_pos + 4 };
    assert_eq!(probe(lecteur).unwrap_err(), ProbeError::Io(io::ErrorKind::PermissionDenied));
}

/// P8. GIVEN 65 pistes audio WHEN on sonde THEN refus typé, jamais de panique (comportement existant conservé).
#[test]
fn given_plus_de_soixante_quatre_pistes_audio_when_on_sonde_then_erreur_typee() {
    let stsd = stsd_audio_with(b"mp4a", 0, 2, 48_000);
    let piste = piste_son(None, None, Some(&stsd));
    let mvhd = mvhd_v0(1000, 60_000);
    let mut enfants: Vec<&[u8]> = vec![&mvhd];
    enfants.extend(std::iter::repeat_n(piste.as_slice(), usize::from(MAX_TRACKS) + 1));
    let film = concat(&[&ftyp(), &container(b"moov", &enfants)]);
    assert_eq!(probe(Cursor::new(film)).unwrap_err(), ProbeError::TooManyTracks);
}

/// P8. GIVEN un nombre énorme de pistes audio MKV WHEN on sonde THEN refus typé, sans panique : `TooManyTracks`
/// au-delà de 64, et le budget global d'éléments EBML arrête aussi un millier de pistes avant le démultiplexeur.
#[test]
fn given_un_nombre_eleve_de_pistes_audio_mkv_when_on_sonde_then_erreur_typee() {
    let piste = audio_mkv();
    for (nombre, attendu) in [(u64::from(MAX_TRACKS) + 1, ProbeError::TooManyTracks), (1_000, ProbeError::TooManyBoxes)]
    {
        let entrees: Vec<Vec<u8>> =
            (0..nombre).map(|i| make_audio_track_entry(&SynthAudioTrack { track_num: i + 2, ..piste })).collect();
        let film = build_reference_mkv("V_MPEG4/ISO/AVC", &avcc_high_8_bit(), None, &entrees, None);
        assert_eq!(probe(Cursor::new(film)).unwrap_err(), attendu, "{nombre} pistes");
    }
}

/// P8. GIVEN une piste audio MKV dont la structure EBML n'est pas parcourable (taille déclarée au-delà du
/// parent) WHEN on sonde THEN erreur typée, jamais de panique.
#[test]
fn given_une_piste_audio_mkv_tronquee_when_on_sonde_then_erreur_typee_sans_panique() {
    let mut track_entry_tronque = ebml_id(0xAE);
    track_entry_tronque.extend_from_slice(&ebml_size(2));
    track_entry_tronque.push(0xD7);

    let mut corps = ebml_uint(0xD7, 2);
    corps.extend_from_slice(&ebml_uint(0x83, 2));
    corps.extend_from_slice(&ebml_elem(0x86, b"A_FLAC"));
    corps.extend_from_slice(&[0xE1, 0x85, 0x9F]);
    let audio_tronque = ebml_elem(0xAE, &corps);

    for piste in [track_entry_tronque, audio_tronque] {
        let film = build_reference_mkv("V_MPEG4/ISO/AVC", &avcc_high_8_bit(), None, &[piste], None);
        let err = probe(Cursor::new(film)).unwrap_err();
        assert_eq!(err, ProbeError::BoxOverflow);
    }
}

/// P1/P8. GIVEN un MKV parcourable avec une piste audio dont les métadonnées `Audio` sont tronquées WHEN on
/// sonde THEN la vidéo est décrite et les métadonnées de la piste audio restent inconnues.
#[test]
fn given_un_mkv_parcourable_avec_une_piste_audio_tronquee_when_on_sonde_then_video_decrite_et_audio_inconnu() {
    for audio_body in [&[0x9F, 0x85, 0x02][..], &[0x9F][..]] {
        let mut corps = ebml_uint(0xD7, 2);
        corps.extend_from_slice(&ebml_uint(0x83, 2));
        corps.extend_from_slice(&ebml_elem(0xE1, audio_body));
        let piste = ebml_elem(0xAE, &corps);
        let film = build_reference_mkv("V_MPEG4/ISO/AVC", &avcc_high_8_bit(), None, &[piste], None);
        let info = probe(Cursor::new(film)).expect("MKV parcourable malgré Audio tronqué");
        assert_contract(&info);
        let video = info.video.expect("vidéo décrite");
        assert_eq!((video.width, video.height), (1920, 1080));
        let audio = info.tracks.iter().find(|t| t.kind == TrackKind::Audio).expect("piste audio");
        assert_eq!((audio.codec, audio.channels, audio.sample_rate), (Codec::Unknown, 0, 0));
        assert_eq!(audio.language, None);
        assert_eq!(audio.title.as_str(), "");
    }
}

// --- MKV --------------------------------------------------------------------------------------------

fn audio_mkv() -> SynthAudioTrack<'static> {
    SynthAudioTrack {
        track_num: 2,
        codec_id: "A_FLAC",
        language: Some(b"fra"),
        name: Some(b"Version originale"),
        flag_default: None,
        channels: Some(6),
        sampling_frequency: Some(48_000.0),
    }
}

fn sonde_mkv(pistes: &[SynthAudioTrack<'_>]) -> ProbeInfo {
    let entrees: Vec<Vec<u8>> = pistes.iter().map(make_audio_track_entry).collect();
    let film = build_reference_mkv("V_MPEG4/ISO/AVC", &avcc_high_8_bit(), None, &entrees, None);
    let info = probe(Cursor::new(film)).expect("mkv valide");
    assert_contract(&info);
    info
}

fn premiere_piste_audio_mkv(piste: SynthAudioTrack<'_>) -> TrackInfo {
    let info = sonde_mkv(&[piste]);
    info.tracks.into_iter().find(|t| t.kind == TrackKind::Audio).expect("piste audio")
}

/// P1. GIVEN une piste FLAC 5.1 48 kHz nommée et en français, sans `FlagDefault` WHEN on sonde THEN tout est
/// renseigné et la piste est par défaut (valeur par défaut de Matroska : 1).
#[test]
fn given_une_piste_flac_mkv_when_on_sonde_then_ses_metadonnees_sont_renseignees() {
    let piste = premiere_piste_audio_mkv(audio_mkv());
    assert_eq!(piste.codec, Codec::Flac);
    assert_eq!((piste.channels, piste.sample_rate), (6, 48_000));
    assert_eq!(piste.language, Some(*b"fra"));
    assert_eq!(piste.title.as_str(), "Version originale");
    assert!(piste.default);
}

#[test]
fn given_flagdefault_a_zero_when_on_sonde_then_la_piste_n_est_pas_par_defaut() {
    let piste = premiere_piste_audio_mkv(SynthAudioTrack { flag_default: Some(0), ..audio_mkv() });
    assert!(!piste.default);
}

#[test]
fn given_un_flagdefault_mkv_de_taille_zero_when_on_sonde_then_la_piste_est_par_defaut() {
    let mut corps = ebml_uint(0xD7, 2);
    corps.extend_from_slice(&ebml_uint(0x83, 2));
    corps.extend_from_slice(&ebml_elem(0x86, b"A_FLAC"));
    corps.extend_from_slice(&ebml_elem(0x88, &[]));
    let piste = ebml_elem(0xAE, &corps);
    let film = build_reference_mkv("V_MPEG4/ISO/AVC", &avcc_high_8_bit(), None, &[piste], None);
    let info = probe(Cursor::new(film)).expect("mkv valide");
    assert_contract(&info);
    let audio = info.tracks.iter().find(|t| t.kind == TrackKind::Audio).expect("piste audio");
    assert!(audio.default, "FlagDefault de taille 0 vaut la valeur par défaut EBML 1");
}

#[test]
fn given_des_identifiants_de_codec_matroska_when_on_sonde_then_le_codec_correspond() {
    for (id, attendu) in [
        ("A_AAC", Codec::Aac),
        ("A_AAC/MPEG4/LC", Codec::Aac),
        ("A_FLAC", Codec::Flac),
        ("A_VORBIS", Codec::Vorbis),
        ("A_OPUS", Codec::Opus),
        ("A_MPEG/L3", Codec::Mp3),
        ("A_AC3", Codec::Ac3),
        ("A_EAC3", Codec::Eac3),
        ("A_ALAC", Codec::Alac),
        ("A_PCM/INT/LIT", Codec::Pcm),
        ("A_PCM/FLOAT/IEEE", Codec::Pcm),
        ("A_DTS", Codec::Unknown),
        ("A_TRUEHD", Codec::Unknown),
    ] {
        let piste = premiere_piste_audio_mkv(SynthAudioTrack { codec_id: id, ..audio_mkv() });
        assert_eq!(piste.codec, attendu, "{id}");
    }
}

#[test]
fn given_une_langue_absente_indeterminee_ou_invalide_when_on_sonde_then_aucune_langue_et_pas_d_erreur() {
    let absente = SynthAudioTrack { language: None, ..audio_mkv() };
    assert_eq!(premiere_piste_audio_mkv(absente).language, None);
    for langue in [&b"und"[..], b"FRA", b"fr", b"fran", b"f1a", b"", b"\xff\xfe\x00"] {
        let piste = premiere_piste_audio_mkv(SynthAudioTrack { language: Some(langue), ..audio_mkv() });
        assert_eq!(piste.language, None, "{langue:?}");
    }
}

/// P8. GIVEN un nom de piste avec contrôles, BiDi, UTF-8 invalide ou très long WHEN on sonde THEN il est assaini et
/// borné, le fichier n'est pas refusé.
#[test]
fn given_un_nom_de_piste_hostile_when_on_sonde_then_il_est_assaini_et_le_fichier_reste_lisible() {
    let hostile = "Ori\u{202e}gi\u{0007}nal\u{200b}".as_bytes().to_vec();
    let piste = premiere_piste_audio_mkv(SynthAudioTrack { name: Some(&hostile), ..audio_mkv() });
    assert_eq!(piste.title.as_str(), "Original");

    let invalide = premiere_piste_audio_mkv(SynthAudioTrack { name: Some(b"Fr\xffan\xc3"), ..audio_mkv() });
    assert!(!invalide.title.as_str().is_empty());

    let long = vec![b'a'; 100_000];
    let piste = premiere_piste_audio_mkv(SynthAudioTrack { name: Some(&long), ..audio_mkv() });
    assert_eq!(piste.title.as_str().len(), MAX_TITLE_LEN);
}

/// P8. GIVEN des canaux ou une fréquence hors bornes (ou non finie) WHEN on sonde THEN inconnu, sans erreur.
#[test]
fn given_des_valeurs_audio_hors_bornes_when_on_sonde_then_inconnu_sans_erreur() {
    for canaux in [0u64, 9, 255, u64::MAX] {
        let piste = premiere_piste_audio_mkv(SynthAudioTrack { channels: Some(canaux), ..audio_mkv() });
        assert_eq!(piste.channels, 0, "{canaux}");
    }
    for frequence in [0.0, -1.0, 7_999.0, 384_001.0, 1e12, f64::NAN, f64::INFINITY] {
        let piste = premiere_piste_audio_mkv(SynthAudioTrack { sampling_frequency: Some(frequence), ..audio_mkv() });
        assert_eq!(piste.sample_rate, 0, "{frequence}");
    }
    let piste = premiere_piste_audio_mkv(SynthAudioTrack { sampling_frequency: Some(44_100.0), ..audio_mkv() });
    assert_eq!(piste.sample_rate, 44_100);
}

#[test]
fn given_une_piste_audio_sans_canaux_ni_frequence_when_on_sonde_then_inconnu() {
    let piste = premiere_piste_audio_mkv(SynthAudioTrack { channels: None, sampling_frequency: None, ..audio_mkv() });
    assert_eq!((piste.channels, piste.sample_rate), (0, 0));
}

/// P1. GIVEN deux pistes audio (FR défaut, EN non défaut) derrière la vidéo WHEN on sonde THEN l'ordre du fichier
/// est conservé ; la piste se désigne par son `track_id` (le `TrackNumber`), plus par son rang dans `tracks`.
#[test]
fn given_deux_pistes_audio_when_on_sonde_then_l_ordre_du_fichier_est_conserve() {
    let anglais = SynthAudioTrack {
        track_num: 3,
        codec_id: "A_OPUS",
        language: Some(b"eng"),
        name: Some(b"Commentary"),
        flag_default: Some(0),
        channels: Some(2),
        sampling_frequency: Some(48_000.0),
    };
    let info = sonde_mkv(&[audio_mkv(), anglais]);
    let vues: Vec<_> = info.tracks.iter().map(|t| (t.kind, t.language, t.default)).collect();
    assert_eq!(
        vues,
        [
            (TrackKind::Video, None, true),
            (TrackKind::Audio, Some(*b"fra"), true),
            (TrackKind::Audio, Some(*b"eng"), false),
        ]
    );
}

// --- Identifiant de piste du conteneur (P.2b) -------------------------------------------------------------

/// GIVEN des tkhd v0 et v1 d'identifiants 7 et 4000000000, un tkhd absent WHEN on sonde un MP4 THEN `track_id` vaut
/// l'identifiant du `tkhd` (0 = inconnu quand il manque).
#[test]
fn given_des_tkhd_avec_identifiant_when_on_sonde_mp4_then_track_id_est_celui_du_conteneur() {
    let stsd = stsd_audio_with(b"mp4a", 0, 2, 48_000);
    let v0 = tkhd_with_track_id(0, 7);
    let v1 = tkhd_with_track_id(1, 4_000_000_000);
    let info = sonde_mp4(&[
        &piste_son(Some(&v0), None, Some(&stsd)),
        &piste_son(Some(&v1), None, Some(&stsd)),
        &piste_son(None, None, Some(&stsd)),
    ]);
    let ids: Vec<u32> = info.tracks.iter().map(|t| t.track_id).collect();
    assert_eq!(ids, [7, 4_000_000_000, 0]);
}

/// GIVEN un tkhd tronque avant son identifiant WHEN on sonde THEN `track_id` vaut 0, sans erreur.
#[test]
fn given_un_tkhd_tronque_when_on_sonde_mp4_then_track_id_est_inconnu_sans_erreur() {
    let stsd = stsd_audio_with(b"mp4a", 0, 2, 48_000);
    let court = boxed(b"tkhd", &[0, 0, 0, 1, 0, 0]);
    let info = sonde_mp4(&[&piste_son(Some(&court), None, Some(&stsd))]);
    assert_eq!(info.tracks[0].track_id, 0);
}

/// GIVEN deux pistes MKV de TrackNumber 2 et 5, puis un TrackNumber hors u32 WHEN on sonde THEN `track_id` = numero,
/// 0 s'il ne tient pas dans un u32.
#[test]
fn given_des_tracknumber_mkv_when_on_sonde_then_track_id_est_le_numero_de_piste() {
    let mut a = audio_mkv();
    a.track_num = 2;
    let mut b = audio_mkv();
    b.track_num = 5;
    let mut c = audio_mkv();
    c.track_num = u64::from(u32::MAX) + 1;
    let info = sonde_mkv(&[a, b, c]);
    let ids: Vec<u32> = info.tracks.iter().filter(|t| t.kind == TrackKind::Audio).map(|t| t.track_id).collect();
    assert_eq!(ids, [2, 5, 0]);
}

/// GIVEN deux pistes MP4 ou MKV de même identifiant WHEN on sonde THEN les deux passent à 0 (inconnu), sans erreur,
/// et la sonde reste valide pour le principal.
#[test]
fn given_des_identifiants_de_piste_en_double_when_on_sonde_then_ils_sont_oublies_sans_erreur() {
    let stsd = stsd_audio_with(b"mp4a", 0, 2, 48_000);
    let (a, b, c) = (tkhd_with_track_id(0, 7), tkhd_with_track_id(0, 7), tkhd_with_track_id(0, 9));
    let info = sonde_mp4(&[
        &piste_son(Some(&a), None, Some(&stsd)),
        &piste_son(Some(&b), None, Some(&stsd)),
        &piste_son(Some(&c), None, Some(&stsd)),
    ]);
    let ids: Vec<u32> = info.tracks.iter().map(|t| t.track_id).collect();
    assert_eq!(ids, [0, 0, 9]);
    let mut x = audio_mkv();
    x.track_num = 4;
    let mut y = audio_mkv();
    y.track_num = 4;
    let info = sonde_mkv(&[x, y]);
    let ids: Vec<u32> = info.tracks.iter().filter(|t| t.kind == TrackKind::Audio).map(|t| t.track_id).collect();
    assert_eq!(ids, [0, 0]);
}
