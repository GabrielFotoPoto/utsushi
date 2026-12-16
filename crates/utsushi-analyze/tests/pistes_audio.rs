//! Sonde des pistes audio (sous-lot P.1 de `docs/LOT-PISTES-AUDIO.md`, issue #6) : codec, canaux, fréquence,
//! piste par défaut et langue pour MP4/MOV et MKV, avec des bornes qui ne refusent jamais le fichier.
//! Un comportement observable par test ; fichiers fabriqués par du code (aucun média réel).

mod commun;

use std::io::Cursor;

use commun::assert_contract;
use utsushi_analyze::corpus::*;
use utsushi_analyze::corpus_mkv::{SynthAudioTrack, avcc_high_8_bit, build_reference_mkv, make_audio_track_entry};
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
    for stsd in [None, Some(vide), Some(tronque)] {
        let info = sonde_mp4(&[&piste_son(None, None, stsd.as_deref())]);
        let piste = &info.tracks[0];
        assert_eq!(piste.kind, TrackKind::Audio);
        assert_eq!((piste.codec, piste.channels, piste.sample_rate), (Codec::Unknown, 0, 0));
    }
}

#[test]
fn given_une_piste_video_et_une_piste_texte_when_on_sonde_then_aucun_detail_audio() {
    let video =
        trak_described(None, &mdhd_language(None), &hdlr(b"vide"), Some(&stsd_video_with(b"avc1", 640, 480, &[])));
    let texte =
        trak_described(None, &mdhd_language(None), &hdlr(b"sbtl"), Some(&stsd_audio_with(b"mp4a", 0, 2, 48_000)));
    let info = sonde_mp4(&[&video, &texte]);
    assert!(info.tracks.iter().all(|t| (t.codec, t.channels, t.sample_rate) == (Codec::Unknown, 0, 0)));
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
/// est conservé et l'indice d'une piste dans `tracks` reste celui que le principal enverra à `SelectAudioTrack`.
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
