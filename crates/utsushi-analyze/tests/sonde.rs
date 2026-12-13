//! Sonde MP4 : critères du sous-lot 1.5 (C10, C11, C19), un comportement observable par test.

mod commun;

use std::io::{Cursor, ErrorKind};

use commun::{FailingReader, VirtualFile, assert_contract};
use utsushi_analyze::corpus::*;
use utsushi_analyze::{ProbeError, limits, probe, reply};
use utsushi_ipc::{Codec, ErrorCode, Message, ProbeInfo, TrackKind, VideoInfo};

/// Dimensions et codec de la piste vidéo, `(0, 0, Unknown)` sans vidéo.
fn video_de(info: &ProbeInfo) -> (u32, u32, Codec) {
    info.video.as_ref().map_or((0, 0, Codec::Unknown), |v: &VideoInfo| (v.width, v.height, v.codec))
}

fn sonde(bytes: &[u8]) -> Result<ProbeInfo, ProbeError> {
    probe(Cursor::new(bytes.to_vec()))
}

fn film(mvhd: &[u8], traks: &[&[u8]]) -> Vec<u8> {
    let mut enfants = vec![mvhd];
    enfants.extend_from_slice(traks);
    concat(&[&ftyp(), &container(b"moov", &enfants)])
}

#[test]
fn given_un_film_valide_when_on_le_sonde_then_on_obtient_duree_dimensions_codec_et_pistes() {
    let info = sonde(&reference_file()).expect("film valide");
    assert_eq!(info, reference_info());
    assert_contract(&info);
}

#[test]
fn given_un_film_sans_piste_video_when_on_le_sonde_then_les_dimensions_sont_nulles() {
    let info = sonde(&film(&mvhd_v0(1000, 3000), &[&audio_trak()])).unwrap();
    assert_eq!(info.video, None, "pas de piste vidéo : la sonde l'annonce sans erreur (préparation du son)");
    assert_eq!(info.tracks.len(), 1);
    assert_eq!(info.tracks[0].kind, TrackKind::Audio);
    assert_contract(&info);
}

#[test]
fn given_un_mvhd_v1_et_un_mvhd_v0_de_meme_duree_when_on_les_sonde_then_la_duree_est_la_meme() {
    let v0 = sonde(&film(&mvhd_v0(600, 1200), &[])).unwrap();
    let v1 = sonde(&film(&mvhd_v1(600, 1200), &[])).unwrap();
    assert_eq!(v0.duration_ms, 2000);
    assert_eq!(v0, v1);
}

#[test]
fn given_une_duree_non_entiere_en_millisecondes_when_on_la_sonde_then_elle_est_arrondie_vers_le_bas() {
    assert_eq!(sonde(&film(&mvhd_v0(3, 1), &[])).unwrap().duration_ms, 333);
}

#[test]
fn given_un_mkv_malforme_when_on_le_sonde_then_erreur_de_corruption_et_non_de_panique() {
    // Un en-tête EBML suivi d'octets nuls a une taille VINT invalide : média corrompu (CF2).
    let mkv = [&[0x1A, 0x45, 0xDF, 0xA3][..], &[0; 40]].concat();
    let error = sonde(&mkv).unwrap_err();
    assert_eq!(error, ProbeError::InvalidBoxSize);
    assert_eq!(error.code(), ErrorCode::CorruptMedia);
}

#[test]
fn given_un_fichier_tronque_when_on_le_sonde_then_erreur_de_corruption() {
    let error = sonde(&reference_file()[..30]).unwrap_err();
    assert_eq!(error.code(), ErrorCode::CorruptMedia);
}

#[test]
fn given_trop_de_pistes_when_on_sonde_then_erreur_de_limite_et_non_une_sonde_hors_contrat() {
    let audio = audio_trak();
    let mut traks: Vec<&[u8]> = vec![&audio; 65];
    let video = video_trak(b"avc1", 640, 480);
    traks.push(&video);
    let error = sonde(&film(&mvhd_v0(1000, 1000), &traks)).unwrap_err();
    assert_eq!(error, ProbeError::TooManyTracks);
    assert_eq!(error.code(), ErrorCode::LimitExceeded);
}

#[test]
fn given_un_fichier_illisible_when_on_le_sonde_then_erreur_io_avec_seulement_le_genre() {
    let reader = FailingReader::new(&reference_file(), 2, ErrorKind::PermissionDenied);
    let error = probe(reader).unwrap_err();
    assert_eq!(error, ProbeError::Io(ErrorKind::PermissionDenied));
    assert_eq!(error.code(), ErrorCode::OpenFailed);
}

#[test]
fn given_un_fichier_vide_when_on_le_sonde_then_erreur_de_troncature() {
    assert_eq!(sonde(&[]).unwrap_err(), ProbeError::Truncated);
}

#[test]
fn given_un_resultat_de_sonde_when_on_construit_la_reponse_then_probe_ou_error_avec_code_seul() {
    assert_eq!(reply(Ok(reference_info())), Message::Probe(reference_info()));
    assert_eq!(reply(Err(ProbeError::MissingMoov)), Message::Error { code: ErrorCode::CorruptMedia });
    // La réponse est acceptée par le contrat : encodable sans erreur.
    let mut out = Vec::new();
    utsushi_ipc::encode_frame(&reply(Err(ProbeError::NotMp4)), &mut out).unwrap();
    utsushi_ipc::encode_frame(&reply(Ok(reference_info())), &mut out).unwrap();
}

#[test]
fn given_une_erreur_when_on_l_affiche_then_ni_chemin_ni_chiffre_venu_du_fichier() {
    let erreurs = [
        ProbeError::NotMp4,
        ProbeError::BoxOverflow,
        ProbeError::DurationOutOfRange,
        ProbeError::Io(ErrorKind::NotFound),
    ];
    for error in erreurs {
        let text = error.to_string().replace("MP4", "");
        assert!(!text.contains(['\\', '/', ':']), "{text}");
        assert!(!text.chars().any(|c| c.is_ascii_digit()), "{text}");
    }
}

// --- Bornes ------------------------------------------------------------------------------------

#[test]
fn given_un_fichier_de_4_gigaoctets_et_un_moov_a_la_fin_when_on_le_sonde_then_peu_d_octets_sont_lus() {
    let moov = reference_moov();
    let mut debut = ftyp();
    // `mdat` à taille 64 bits couvrant presque tout le fichier, puis `moov` collé à la fin.
    let len: u64 = 4 * 1024 * 1024 * 1024;
    let mdat_len = len - debut.len() as u64 - moov.len() as u64;
    debut.extend(big_box(b"mdat", mdat_len, &[]));
    let mut fichier = VirtualFile::new(debut, moov, len);
    let info = probe(&mut fichier).expect("film de 4 Go");
    assert_eq!(info, reference_info());
    fichier.assert_within_budget();
    assert!(fichier.bytes_read < 1024, "{} octets lus", fichier.bytes_read);
}

#[test]
fn given_un_moov_annonce_a_plus_de_64_mo_when_on_le_sonde_then_erreur_de_limite_sans_le_lire() {
    let len: u64 = 200 * 1024 * 1024;
    let mut debut = ftyp();
    let taille = u32::try_from(len - debut.len() as u64).unwrap();
    debut.extend(raw_box(taille, b"moov", &[]));
    let mut fichier = VirtualFile::new(debut, Vec::new(), len);
    assert_eq!(probe(&mut fichier).unwrap_err(), ProbeError::MoovTooLarge);
    fichier.assert_within_budget();
    assert!(fichier.bytes_read < 64);
}

#[test]
fn given_une_inondation_de_boites_when_on_sonde_then_le_nombre_de_boites_et_d_octets_lus_est_borne() {
    let bytes = concat(&[&ftyp(), &boxed(b"free", &[]).repeat(100_000), &reference_moov()]);
    let mut fichier = VirtualFile::from_bytes(&bytes);
    assert_eq!(probe(&mut fichier).unwrap_err(), ProbeError::TooManyBoxes);
    fichier.assert_within_budget();
}

#[test]
fn given_la_limite_de_boites_when_on_ajoute_des_boites_then_une_bascule_nette_de_accepte_a_refuse() {
    let essai = |n: usize| sonde(&concat(&[&ftyp(), &boxed(b"free", &[]).repeat(n), &reference_moov()]));
    let mut limite = 0;
    while essai(limite).is_ok() {
        limite += 1;
    }
    assert!(limite > 1500 && limite <= limits::MAX_BOXES as usize, "bascule à {limite}");
    assert_eq!(essai(limite).unwrap_err(), ProbeError::TooManyBoxes);
    assert_eq!(essai(limite + 1000).unwrap_err(), ProbeError::TooManyBoxes);
}

#[test]
fn given_le_chemin_le_plus_profond_when_on_sonde_then_les_six_niveaux_sont_lus() {
    // moov/trak/mdia/minf/stbl/stsd : le chemin complet est lu, c'est la profondeur maximale de la sonde.
    assert_eq!(video_de(&sonde(&reference_file()).unwrap()).2, Codec::H264);
}

#[test]
fn given_des_dimensions_aux_bornes_when_on_sonde_then_16384_passe_et_16385_est_refuse() {
    let essai = |w: u16, h: u16| sonde(&film(&mvhd_v0(1000, 1000), &[&video_trak(b"avc1", w, h)]));
    let info = essai(16_384, 16_384).unwrap();
    assert_eq!(video_de(&info).0, 16_384);
    assert_eq!(video_de(&info).1, 16_384);
    assert_contract(&info);
    assert_eq!(essai(16_385, 16_384).unwrap_err(), ProbeError::DimensionOutOfRange);
    assert_eq!(essai(16_384, 16_385).unwrap_err(), ProbeError::DimensionOutOfRange);
}

#[test]
fn given_la_duree_maximale_when_on_sonde_then_7_jours_passent_et_7_jours_plus_une_seconde_non() {
    let essai = |d: u32| sonde(&film(&mvhd_v0(1, d), &[]));
    assert_eq!(essai(7 * 24 * 3600).unwrap().duration_ms, 7 * 24 * 3600 * 1000);
    assert_eq!(essai(7 * 24 * 3600 + 1).unwrap_err(), ProbeError::DurationOutOfRange);
}

#[test]
fn given_une_taille_de_boite_qui_deborde_a_l_addition_when_on_sonde_then_pas_de_panic_et_erreur_typee() {
    let bytes = concat(&[&ftyp(), &big_box(b"free", u64::MAX - 20, &[0; 4])]);
    assert_eq!(sonde(&bytes).unwrap_err(), ProbeError::BoxOverflow);
}

// --- Durée inconnue, doublons, tailles particulières -------------------------------------------

#[test]
fn given_une_duree_toutes_valeurs_a_un_when_on_sonde_then_duree_0_sans_erreur_et_le_reste_est_lu() {
    // ISO 14496-12 : 0xFFFFFFFF (v0) ou 0xFFFFFFFFFFFFFFFF (v1) = durée inconnue. 0 veut dire « inconnue ».
    let video = video_trak(b"avc1", 640, 480);
    for mvhd in [mvhd_v0(1000, u32::MAX), mvhd_v0(1, u32::MAX), mvhd_v1(1000, u64::MAX)] {
        let info = sonde(&film(&mvhd, &[&video])).expect("durée inconnue");
        assert_eq!((info.duration_ms, video_de(&info), info.tracks.len()), (0, (640, 480, Codec::H264), 1));
        assert_contract(&info);
    }
}

#[test]
fn given_une_duree_juste_sous_la_valeur_inconnue_when_on_sonde_then_erreur_de_limite() {
    assert_eq!(sonde(&film(&mvhd_v0(1, u32::MAX - 1), &[])).unwrap_err(), ProbeError::DurationOutOfRange);
    assert_eq!(sonde(&film(&mvhd_v1(1, u64::MAX - 1), &[])).unwrap_err(), ProbeError::DurationOutOfRange);
}

#[test]
fn given_un_mvhd_en_double_when_on_sonde_then_refus_et_non_la_premiere_valeur_en_silence() {
    let video = video_trak(b"avc1", 640, 480);
    let error = sonde(&film(&mvhd_v0(1000, 1000), &[&mvhd_v0(5000, 5000), &video])).unwrap_err();
    assert_eq!(error, ProbeError::DuplicateBox);
    assert_eq!(error.code(), ErrorCode::CorruptMedia);
}

#[test]
fn given_un_hdlr_en_double_when_on_sonde_then_refus() {
    let corpus = samples();
    for name in ["hdlr-duplique", "hdlr-duplique-de-types-differents", "hdlr-duplique-dans-une-piste-audio"] {
        let sample = corpus.iter().find(|s| s.name == name).expect(name);
        assert_eq!(sonde(&sample.bytes).unwrap_err(), ProbeError::DuplicateBox, "{name}");
    }
}

#[test]
fn given_64_pistes_when_on_sonde_then_accepte_et_une_65e_est_refusee() {
    let audio = audio_trak();
    let video = video_trak(b"avc1", 640, 480);
    let mut limite: Vec<&[u8]> = vec![&audio; 63];
    limite.push(&video);
    let info = sonde(&film(&mvhd_v0(1000, 1000), &limite)).unwrap();
    assert_eq!((info.tracks.len(), video_de(&info).0), (64, 640));
    limite.push(&audio);
    assert_eq!(sonde(&film(&mvhd_v0(1000, 1000), &limite)).unwrap_err(), ProbeError::TooManyTracks);
}

#[test]
fn given_une_boite_enfant_de_taille_zero_when_on_sonde_then_elle_va_jusqu_a_la_fin_du_parent() {
    let video = video_trak(b"avc1", 640, 480);
    let info = sonde(&film(&mvhd_v0(1000, 1000), &[&with_size_zero(&video), &audio_trak()])).unwrap();
    // La piste audio est avalée par la piste vidéo de taille 0 : une seule piste est comptée.
    assert_eq!((info.tracks.len(), video_de(&info).0), (1, 640));
}

#[test]
fn given_une_boite_enfant_a_taille_64_bits_when_on_sonde_then_lue_comme_une_taille_32_bits() {
    let video = video_trak(b"avc1", 640, 480);
    let normal = sonde(&film(&mvhd_v0(1000, 1000), &[&video])).unwrap();
    let grande = sonde(&film(&mvhd_v0(1000, 1000), &[&with_big_size(&video)])).unwrap();
    assert_eq!(normal, grande);
}
