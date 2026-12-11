//! Sonde MP4 : critères du sous-lot 1.5 (C10, C11, C19), un comportement observable par test.

mod commun;

use std::io::{Cursor, ErrorKind};

use commun::{FailingReader, VirtualFile, assert_contract};
use utsushi_analyze::corpus::*;
use utsushi_analyze::{ProbeError, limits, probe, reply};
use utsushi_ipc::{Codec, ErrorCode, Message, ProbeInfo};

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
    assert_eq!((info.width, info.height, info.codec, info.tracks), (0, 0, Codec::Unknown, 1));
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
fn given_un_mkv_when_on_le_sonde_then_erreur_de_format_non_pris_en_charge_et_non_de_corruption() {
    // C11 : un MKV n'est pas un MP4 abîmé, le message est distinct.
    let mkv = [&[0x1A, 0x45, 0xDF, 0xA3][..], &[0; 40]].concat();
    let error = sonde(&mkv).unwrap_err();
    assert_eq!(error, ProbeError::UnsupportedContainer);
    assert_eq!(error.code(), ErrorCode::UnsupportedFormat);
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
    assert_eq!(sonde(&reference_file()).unwrap().codec, Codec::H264);
}

#[test]
fn given_des_dimensions_aux_bornes_when_on_sonde_then_16384_passe_et_16385_est_refuse() {
    let essai = |w: u16, h: u16| sonde(&film(&mvhd_v0(1000, 1000), &[&video_trak(b"avc1", w, h)]));
    let info = essai(16_384, 16_384).unwrap();
    assert_eq!((info.width, info.height), (16_384, 16_384));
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
