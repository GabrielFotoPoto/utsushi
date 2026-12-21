//! Sonde enrichie du sous-lot 2.1 : SAR, rotation, pistes (nature, langue, nom), chapitres, fichier sans vidéo.
//! Un comportement observable par test ; fichiers fabriqués par du code (aucun média réel).

mod commun;

use std::io::Cursor;

use commun::{VirtualFile, assert_contract};
use utsushi_analyze::corpus::*;
use utsushi_analyze::{limits, probe};
use utsushi_ipc::limits::{MAX_CHAPTERS, MAX_DURATION_MS, MAX_TITLE_LEN};
use utsushi_ipc::{Codec, ProbeInfo, Rotation, Sar, TrackKind};

fn sonde(bytes: &[u8]) -> ProbeInfo {
    let info = probe(Cursor::new(bytes.to_vec())).expect("film valide");
    assert_contract(&info);
    info
}

fn film_avec(traks: &[&[u8]], extra: &[&[u8]]) -> Vec<u8> {
    let mut enfants: Vec<&[u8]> = vec![];
    let mvhd = mvhd_v0(1000, 60_000);
    enfants.push(&mvhd);
    enfants.extend_from_slice(traks);
    enfants.extend_from_slice(extra);
    concat(&[&ftyp(), &container(b"moov", &enfants)])
}

fn video_decrite(tkhd: Option<&[u8]>, stsd: &[u8]) -> Vec<u8> {
    trak_described(tkhd, &mdhd_language(None), &hdlr(b"vide"), Some(stsd))
}

// --- C48 : rotation et SAR ----------------------------------------------------------------------

/// C48. GIVEN un fichier avec rotation de 90 degrés et SAR 4:3 THEN la sonde les porte.
#[test]
fn given_une_rotation_de_90_degres_et_un_sar_4_3_when_on_sonde_then_la_sonde_les_porte() {
    let stsd = stsd_video_with(b"avc1", 1080, 1920, &[&pasp(4, 3)]);
    let info = sonde(&film_avec(&[&video_decrite(Some(&tkhd_v0(MATRIX_90)), &stsd)], &[]));
    let video = info.video.expect("vidéo");
    assert_eq!(video.rotation, Rotation::Deg90);
    assert_eq!(video.sar, Sar::new(4, 3));
    assert_eq!((video.width, video.height), (1080, 1920));
}

#[test]
fn given_chaque_quart_de_tour_when_on_sonde_then_la_rotation_est_reconnue_en_tkhd_v0_et_v1() {
    let stsd = stsd_video_with(b"avc1", 640, 480, &[]);
    for (matrice, attendue) in [
        (MATRIX_IDENTITY, Rotation::Deg0),
        (MATRIX_90, Rotation::Deg90),
        (MATRIX_180, Rotation::Deg180),
        (MATRIX_270, Rotation::Deg270),
    ] {
        for tkhd in [tkhd_v0(matrice), tkhd_v1(matrice)] {
            let info = sonde(&film_avec(&[&video_decrite(Some(&tkhd), &stsd)], &[]));
            assert_eq!(info.video.unwrap().rotation, attendue, "{matrice:?}");
        }
    }
}

#[test]
fn given_une_matrice_de_miroir_ou_de_biais_ou_un_tkhd_absent_ou_court_when_on_sonde_then_pas_de_rotation_et_pas_d_erreur()
 {
    let stsd = stsd_video_with(b"avc1", 640, 480, &[]);
    let miroir = [-ONE, 0, 0, 0, ONE, 0, 0, 0, 0x4000_0000];
    let biais = [ONE, ONE / 2, 0, 0, ONE, 0, 0, 0, 0x4000_0000];
    let court = boxed(b"tkhd", &[0; 30]);
    let version_inconnue = boxed(b"tkhd", &[7; 90]);
    let cas: [Option<Vec<u8>>; 6] = [
        Some(tkhd_v0(miroir)),
        Some(tkhd_v0(biais)),
        Some(court),
        Some(version_inconnue),
        None,
        Some(boxed(b"tkhd", &[])),
    ];
    for tkhd in cas {
        let info = sonde(&film_avec(&[&video_decrite(tkhd.as_deref(), &stsd)], &[]));
        assert_eq!(info.video.unwrap().rotation, Rotation::Deg0);
    }
}

#[test]
fn given_des_sar_when_on_sonde_then_ils_sont_reduits_et_les_valeurs_douteuses_ignorees() {
    let essai = |h: u32, v: u32| {
        let stsd = stsd_video_with(b"avc1", 640, 480, &[&pasp(h, v)]);
        sonde(&film_avec(&[&video_decrite(None, &stsd)], &[])).video.unwrap().sar
    };
    assert_eq!(essai(1, 1), Sar::new(1, 1));
    assert_eq!(essai(4, 3), Sar::new(4, 3));
    assert_eq!(essai(16, 12), Sar::new(4, 3), "réduit par le plus grand diviseur commun");
    assert_eq!(essai(1_000_000, 750_000), Sar::new(4, 3), "des entiers 32 bits qui se réduisent tiennent sur 16 bits");
    assert_eq!(essai(0, 1), None);
    assert_eq!(essai(1, 0), None);
    assert_eq!(essai(0, 0), None);
    assert_eq!(essai(100, 1), None, "rapport hors des bornes du contrat : ignoré, pas refusé");
    assert_eq!(essai(u32::MAX, 1), None);
    assert_eq!(essai(u32::MAX, u32::MAX - 1), None, "premiers entre eux et trop grands pour 16 bits");
}

#[test]
fn given_un_sar_en_dehors_de_la_premiere_boite_pasp_when_on_sonde_then_la_premiere_est_retenue() {
    let stsd = stsd_video_with(
        b"avc1",
        640,
        480,
        &[&boxed(b"avcC", &utsushi_analyze::corpus_mkv::avcc_high_8_bit()), &pasp(4, 3), &pasp(1, 1)],
    );
    let info = sonde(&film_avec(&[&video_decrite(None, &stsd)], &[]));
    assert_eq!(info.video.unwrap().sar, Sar::new(4, 3));
}

#[test]
fn given_une_boite_pasp_tronquee_when_on_sonde_then_erreur_typee() {
    let stsd = stsd_video_with(b"avc1", 640, 480, &[&boxed(b"pasp", &[0, 0, 0, 4])]);
    let erreur = probe(Cursor::new(film_avec(&[&video_decrite(None, &stsd)], &[]))).unwrap_err();
    assert_eq!(erreur, utsushi_analyze::ProbeError::BoxTooShort);
}

// --- Pistes : nature, langue, nom ---------------------------------------------------------------

#[test]
fn given_des_pistes_de_toute_nature_when_on_sonde_then_chacune_est_decrite() {
    let stsd = stsd_video_with(b"avc1", 640, 480, &[]);
    let video = trak_described(None, &mdhd_language(Some(b"jpn")), &hdlr_named(b"vide", b"Image\0"), Some(&stsd));
    let son = trak_described(None, &mdhd_language(Some(b"fra")), &hdlr_named(b"soun", b"Son stereo\0"), None);
    let texte = trak_described(None, &mdhd_language(Some(b"eng")), &hdlr_named(b"sbtl", b"Sous-titres\0"), None);
    let autre = trak_described(None, &mdhd_language(None), &hdlr_named(b"hint", b"\0"), None);
    let info = sonde(&film_avec(&[&video, &son, &texte, &autre], &[]));
    let vues: Vec<_> = info.tracks.iter().map(|t| (t.kind, t.language, t.title.as_str().to_string())).collect();
    assert_eq!(
        vues,
        [
            (TrackKind::Video, Some(*b"jpn"), "Image".to_string()),
            (TrackKind::Audio, Some(*b"fra"), "Son stereo".to_string()),
            (TrackKind::Subtitle, Some(*b"eng"), "Sous-titres".to_string()),
            (TrackKind::Other, None, String::new()),
        ]
    );
}

#[test]
fn given_une_langue_indeterminee_ou_invalide_when_on_sonde_then_aucune_langue_et_pas_d_erreur() {
    let stsd = stsd_video_with(b"avc1", 640, 480, &[]);
    for mdhd in [
        mdhd_language(Some(b"und")),
        mdhd_language(None),
        boxed(b"mdhd", &[0xFF; 24]),
        boxed(b"mdhd", &[0; 3]),
        boxed(b"mdhd", &[]),
    ] {
        let video = trak_described(None, &mdhd, &hdlr(b"vide"), Some(&stsd));
        assert_eq!(sonde(&film_avec(&[&video], &[])).tracks[0].language, None);
    }
}

/// C47 côté producteur : le texte du fichier est assaini, jamais transmis tel quel.
#[test]
fn given_un_nom_de_piste_avec_controles_bidi_et_utf8_invalide_when_on_sonde_then_il_est_assaini() {
    let stsd = stsd_video_with(b"avc1", 640, 480, &[]);
    let dangereux: &[(&[u8], &str)] = &[
        (b"Piste\x07\x1B[31m rouge\0", "Piste[31m rouge"),
        ("A\u{202E}B\u{2066}C\u{200F}D\0".as_bytes(), "ABCD"),
        ("a\u{200B}b\u{200D}c\u{2060}d\u{2064}e\u{FEFF}f\0".as_bytes(), "abcdef"),
        (b"Titre\xFF\xFEfin\0", "Titre\u{FFFD}\u{FFFD}fin"),
        (b"ligne1\r\nligne2\0 apres le nul", "ligne1ligne2"),
        (b"..\\..\\Windows\\secret.mp4\0", "..\\..\\Windows\\secret.mp4"),
    ];
    for (nom, attendu) in dangereux {
        let video = trak_described(None, &mdhd_language(None), &hdlr_named(b"vide", nom), Some(&stsd));
        let info = sonde(&film_avec(&[&video], &[]));
        assert_eq!(info.tracks[0].title.as_str(), *attendu);
    }
}

#[test]
fn given_un_nom_de_piste_tres_long_when_on_sonde_then_il_est_coupe_a_64_octets_et_la_lecture_est_bornee() {
    let stsd = stsd_video_with(b"avc1", 640, 480, &[]);
    for taille in [MAX_TITLE_LEN, MAX_TITLE_LEN + 1, 255, 100_000] {
        let nom = "é".repeat(taille);
        let video = trak_described(None, &mdhd_language(None), &hdlr_named(b"vide", nom.as_bytes()), Some(&stsd));
        let mut fichier = VirtualFile::from_bytes(&film_avec(&[&video], &[]));
        let info = probe(&mut fichier).expect("film valide");
        assert_contract(&info);
        let titre = info.tracks[0].title.as_str();
        assert!(titre.len() <= MAX_TITLE_LEN && titre.chars().all(|c| c == 'é'), "{taille} : {} octets", titre.len());
        fichier.assert_within_budget();
        assert!(fichier.bytes_read < 2048, "{} octets lus pour un nom de {taille} caractères", fichier.bytes_read);
    }
}

#[test]
fn given_une_piste_sans_mdia_when_on_sonde_then_elle_est_comptee_comme_autre() {
    let sans_media = container(b"trak", &[&tkhd_v0(MATRIX_IDENTITY)]);
    let info = sonde(&film_avec(&[&sans_media], &[]));
    assert_eq!(info.tracks.len(), 1);
    assert_eq!((info.tracks[0].kind, info.tracks[0].language), (TrackKind::Other, None));
    assert_eq!(info.video, None);
}

// --- Fichier sans piste vidéo (préparation du lot son) ----------------------------------------

#[test]
fn given_un_fichier_audio_seul_when_on_sonde_then_zero_video_deux_pistes_son_et_aucune_erreur() {
    let son = |langue: &[u8; 3]| trak_described(None, &mdhd_language(Some(langue)), &hdlr(b"soun"), None);
    let info = sonde(&film_avec(&[&son(b"eng"), &son(b"fra")], &[]));
    assert_eq!(info.video, None);
    assert_eq!(info.duration_ms, 60_000);
    assert!(info.tracks.iter().all(|t| t.kind == TrackKind::Audio));
    assert_eq!(info.tracks.len(), 2);
}

// --- Chapitres ------------------------------------------------------------------------------------

fn avec_chapitres(chpl: &[u8]) -> ProbeInfo {
    sonde(&film_avec(&[&audio_trak()], &[&container(b"udta", &[chpl])]))
}

#[test]
fn given_une_boite_chpl_when_on_sonde_then_les_chapitres_sont_en_millisecondes_et_nommes() {
    let chpl = chpl_v1(3, &[(0, b"Debut"), (125_000_000, b"Milieu"), (590_000_000, "Fin é".as_bytes())]);
    let info = avec_chapitres(&chpl);
    let vus: Vec<_> = info.chapters.iter().map(|c| (c.start_ms, c.title.as_str().to_string())).collect();
    assert_eq!(vus, [(0, "Debut".to_string()), (12_500, "Milieu".to_string()), (59_000, "Fin é".to_string())]);
}

#[test]
fn given_des_chapitres_hors_ordre_when_on_sonde_then_ils_sont_ranges_par_temps() {
    let info = avec_chapitres(&chpl_v1(3, &[(300_000_000, b"c"), (0, b"a"), (100_000_000, b"b")]));
    let ordre: Vec<_> = info.chapters.iter().map(|c| c.title.as_str().to_string()).collect();
    assert_eq!(ordre, ["a", "b", "c"]);
}

#[test]
fn given_plus_de_chapitres_que_la_borne_when_on_sonde_then_la_liste_est_tronquee_sans_erreur() {
    let tous: Vec<(u64, &[u8])> = (0..255u64).map(|i| (i * 10_000, &b"x"[..])).collect();
    let info = avec_chapitres(&chpl_v1(255, &tous));
    assert_eq!(info.chapters.len(), MAX_CHAPTERS);
    assert_eq!(info.chapters.last().map(|c| c.start_ms), Some(MAX_CHAPTERS as u64 - 1));
}

#[test]
fn given_un_compte_de_chapitres_qui_ment_when_on_sonde_then_on_garde_ce_qui_est_dans_la_boite() {
    let info = avec_chapitres(&chpl_v1(200, &[(0, b"seul")]));
    assert_eq!(info.chapters.len(), 1);
    let info = avec_chapitres(&chpl_v1(0, &[(0, b"ignore")]));
    assert!(info.chapters.is_empty());
}

#[test]
fn given_un_chapitre_au_dela_de_sept_jours_when_on_sonde_then_il_est_ecarte() {
    let trop_loin = (MAX_DURATION_MS + 1) * 10_000;
    let juste = MAX_DURATION_MS * 10_000;
    let info = avec_chapitres(&chpl_v1(3, &[(0, b"a"), (juste, b"b"), (trop_loin, b"c")]));
    let ordre: Vec<_> = info.chapters.iter().map(|c| c.title.as_str().to_string()).collect();
    assert_eq!(ordre, ["a", "b"]);
    let info = avec_chapitres(&chpl_v1(1, &[(u64::MAX, b"enorme")]));
    assert!(info.chapters.is_empty());
}

#[test]
fn given_des_titres_de_chapitres_dangereux_ou_enormes_when_on_sonde_then_ils_sont_assainis_et_la_lecture_bornee() {
    let enorme = "日".repeat(85); // 255 octets, la plus grande longueur d'un titre `chpl`
    let titres: Vec<(u64, &[u8])> = vec![
        (0, b"a\x00b\x07\x1Bc"),
        (10_000, "x\u{202E}y\u{2029}z".as_bytes()),
        (20_000, &[0xFF, 0xC0, 0x80]),
        (30_000, enorme.as_bytes()),
    ];
    let bytes = film_avec(&[&audio_trak()], &[&container(b"udta", &[&chpl_v1(4, &titres)])]);
    let mut fichier = VirtualFile::from_bytes(&bytes);
    let info = probe(&mut fichier).expect("film valide");
    assert_contract(&info);
    fichier.assert_within_budget();
    let vus: Vec<_> = info.chapters.iter().map(|c| c.title.as_str().to_string()).collect();
    assert_eq!(vus[0], "a", "le texte s'arrête au premier octet nul");
    assert_eq!(vus[1], "xyz");
    assert_eq!(vus[2], "\u{FFFD}\u{FFFD}\u{FFFD}");
    assert!(vus[3].len() <= MAX_TITLE_LEN && vus[3].chars().all(|c| c == '日'));
}

#[test]
fn given_la_plus_grosse_liste_de_chapitres_when_on_sonde_then_les_lectures_restent_dans_le_budget() {
    let titre = "é".repeat(120);
    let tous: Vec<(u64, &[u8])> = (0..255u64).map(|i| (i * 10_000, titre.as_bytes())).collect();
    let pistes = vec![audio_trak(); 64];
    let refs: Vec<&[u8]> = pistes.iter().map(Vec::as_slice).collect();
    let bytes = film_avec(&refs, &[&container(b"udta", &[&chpl_v1(255, &tous)])]);
    let mut fichier = VirtualFile::from_bytes(&bytes);
    let info = probe(&mut fichier).expect("film valide");
    assert_contract(&info);
    assert_eq!((info.tracks.len(), info.chapters.len()), (64, MAX_CHAPTERS));
    fichier.assert_within_budget();
    assert!(fichier.bytes_read <= limits::MAX_BYTES_READ);
}

#[test]
fn given_une_udta_sans_chpl_ou_deux_udta_when_on_sonde_then_les_chapitres_viennent_de_la_premiere_qui_en_a() {
    let sans = container(b"udta", &[&boxed(b"free", &[0; 8])]);
    let avec = container(b"udta", &[&chpl_v1(1, &[(0, b"un")])]);
    let autre = container(b"udta", &[&chpl_v1(1, &[(0, b"deux")])]);
    let info = sonde(&film_avec(&[&audio_trak()], &[&sans, &avec, &autre]));
    assert_eq!(info.chapters.len(), 1);
    assert_eq!(info.chapters[0].title.as_str(), "un");
}

#[test]
fn given_un_chpl_de_version_0_ou_court_ou_inconnu_when_on_sonde_then_pas_d_erreur() {
    let v0 = boxed(b"chpl", &[0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, b'z']);
    let info = avec_chapitres(&v0);
    assert_eq!(info.chapters.len(), 1);
    assert_eq!(info.chapters[0].title.as_str(), "z");
    assert!(avec_chapitres(&boxed(b"chpl", &[])).chapters.is_empty());
    assert!(avec_chapitres(&boxed(b"chpl", &[1, 0, 0, 0])).chapters.is_empty());
    assert!(
        avec_chapitres(&boxed(b"chpl", &[9, 0, 0, 0, 1, 0])).chapters.is_empty(),
        "version inconnue : lue comme la 0"
    );
}

#[test]
fn given_un_mp4_avec_piste_video_when_on_sonde_then_le_codec_de_la_piste_video_est_renseigne() {
    for (fourcc, attendu) in [(b"avc1", Codec::H264), (b"hvc1", Codec::Hevc)] {
        let stsd = stsd_video_with(fourcc, 1280, 720, &[]);
        let video = video_decrite(None, &stsd);
        let sous_titres = trak_described(None, &mdhd_language(Some(b"fra")), &hdlr(b"sbtl"), None);
        let info = sonde(&film_avec(&[&video, &sous_titres], &[]));
        assert_eq!(info.tracks.len(), 2);
        assert_eq!(info.tracks[0].kind, TrackKind::Video);
        assert_eq!(info.tracks[0].codec, attendu);
        assert_eq!(info.tracks[1].kind, TrackKind::Subtitle);
        assert_eq!(info.tracks[1].codec, Codec::Unknown);
    }
}
