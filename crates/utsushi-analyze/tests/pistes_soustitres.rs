//! Sonde des pistes de sous-titres (lot T.2a, protocole v7) : drapeaux `forced` et `hearing_impaired` lus dans les
//! `TrackEntry` MKV (`FlagForced` 0x55AA, `FlagHearingImpaired` 0x55AB). Un drapeau douteux vaut sa valeur par défaut
//! (faux) sans jamais refuser le fichier. Fichiers fabriqués par du code (aucun média réel, noms `ZZ-TEST`).

mod commun;

use std::io::Cursor;

use commun::assert_contract;
use utsushi_analyze::corpus::{boxed, concat, container, ftyp, hdlr_named, mdhd_language, mvhd_v0, trak_described};
use utsushi_analyze::corpus_mkv::{
    SynthSubtitleTrack, avcc_high_8_bit, build_reference_mkv, ebml_elem, ebml_uint, make_subtitle_track_entry,
};
use utsushi_analyze::corpus_subtitles::{
    Mp4SubtitleTrack, build_mp4_subtitles, reference_mp4_clcp, reference_mp4_tx3g, reference_mp4_tx3g_duplicate_stsd,
};
use utsushi_analyze::probe;
use utsushi_ipc::{Codec, ProbeInfo, TrackInfo, TrackKind};

fn sonde_mkv(pistes: &[SynthSubtitleTrack<'_>]) -> ProbeInfo {
    let entrees: Vec<Vec<u8>> = pistes.iter().map(make_subtitle_track_entry).collect();
    let film = build_reference_mkv("V_MPEG4/ISO/AVC", &avcc_high_8_bit(), None, &entrees, None);
    let info = probe(Cursor::new(film)).expect("un drapeau douteux ne refuse jamais le fichier");
    assert_contract(&info);
    info
}

fn pistes_sous_titres(info: ProbeInfo) -> Vec<TrackInfo> {
    info.tracks.into_iter().filter(|t| t.kind == TrackKind::Subtitle).collect()
}

fn piste(langue: &'static [u8], numero: u64) -> SynthSubtitleTrack<'static> {
    SynthSubtitleTrack {
        track_num: numero,
        codec_id: "S_TEXT/UTF8",
        language: Some(langue),
        name: Some(b"ZZ-TEST sous-titres"),
        flag_default: None,
        flag_forced: None,
        flag_hearing_impaired: None,
        raw_flags: Vec::new(),
    }
}

/// 6.4 GIVEN `ZZ-TEST-eac3-hevc.mkv` (trois pistes de sous-titres) WHEN la sonde l'analyse THEN la piste FR est
/// `forced` et `default`, la piste EN est `hearing_impaired`, la troisième n'a ni l'une ni l'autre des propriétés.
#[test]
fn given_trois_pistes_de_sous_titres_when_on_sonde_then_forced_et_sdh_sont_lus_piste_par_piste() {
    let pistes = pistes_sous_titres(sonde_mkv(&[
        SynthSubtitleTrack { flag_default: Some(1), flag_forced: Some(1), ..piste(b"fra", 2) },
        SynthSubtitleTrack { flag_default: Some(0), flag_hearing_impaired: Some(1), ..piste(b"eng", 3) },
        SynthSubtitleTrack { flag_default: Some(0), ..piste(b"deu", 4) },
    ]));
    assert_eq!(pistes.len(), 3);
    let drapeaux: Vec<(bool, bool, bool)> = pistes.iter().map(|p| (p.default, p.forced, p.hearing_impaired)).collect();
    assert_eq!(drapeaux, [(true, true, false), (false, false, true), (false, false, false)]);
    assert_eq!(pistes[0].language, Some(*b"fra"));
}

#[test]
fn given_aucun_drapeau_when_on_sonde_then_la_piste_n_est_ni_forcee_ni_sdh() {
    let pistes = pistes_sous_titres(sonde_mkv(&[piste(b"fra", 2)]));
    assert_eq!((pistes[0].forced, pistes[0].hearing_impaired), (false, false));
}

/// 6.4 hostile : un drapeau vide, hors 0 et 1, ou répété deux fois vaut faux, et le fichier reste lu.
#[test]
fn given_des_drapeaux_vides_hors_bornes_ou_repetes_when_on_sonde_then_ils_valent_faux_sans_refuser_le_fichier() {
    let vide = |id| ebml_elem(id, &[]);
    let deux = |id| ebml_uint(id, 2);
    let grand = |id| ebml_uint(id, u64::MAX);
    let repete = |id| [ebml_uint(id, 1), ebml_uint(id, 1)].concat();
    type Fabrique = Box<dyn Fn(u32) -> Vec<u8>>;
    let cas: Vec<(&str, Fabrique)> = vec![
        ("vide", Box::new(vide)),
        ("2", Box::new(deux)),
        ("u64::MAX", Box::new(grand)),
        ("répété", Box::new(repete)),
    ];
    for (nom, fabrique) in cas {
        let mut raw = fabrique(0x55AA);
        raw.extend(fabrique(0x55AB));
        let pistes = pistes_sous_titres(sonde_mkv(&[SynthSubtitleTrack { raw_flags: raw, ..piste(b"fra", 2) }]));
        assert_eq!((pistes[0].forced, pistes[0].hearing_impaired), (false, false), "{nom}");
        assert_eq!(pistes[0].language, Some(*b"fra"), "{nom} : le reste de la piste est lu");
    }
}

#[test]
fn given_un_drapeau_a_1_puis_un_autre_drapeau_valide_when_on_sonde_then_chacun_compte_a_part() {
    let mut raw = ebml_uint(0x55AA, 1);
    raw.extend(ebml_uint(0x55AB, 0));
    let pistes = pistes_sous_titres(sonde_mkv(&[SynthSubtitleTrack { raw_flags: raw, ..piste(b"fra", 2) }]));
    assert_eq!((pistes[0].forced, pistes[0].hearing_impaired), (true, false));
}

/// Une piste vidéo ou audio n'est jamais déclarée forcée ou SDH par erreur de lecture.
#[test]
fn given_une_piste_video_when_on_sonde_then_les_drapeaux_de_sous_titres_restent_faux() {
    let film = build_reference_mkv("V_MPEG4/ISO/AVC", &avcc_high_8_bit(), None, &[], None);
    let info = probe(Cursor::new(film)).expect("film valide");
    assert!(info.tracks.iter().all(|t| !t.forced && !t.hearing_impaired));
}

/// Second avis : un drapeau de 9 octets (trop long pour un entier de 8) vaut faux, sans refuser le fichier.
#[test]
fn given_un_drapeau_de_9_octets_when_on_sonde_then_il_vaut_faux_sans_refuser_le_fichier() {
    let neuf = [0, 0, 0, 0, 0, 0, 0, 0, 1];
    let mut raw = ebml_elem(0x55AA, &neuf);
    raw.extend(ebml_elem(0x55AB, &neuf));
    let pistes = pistes_sous_titres(sonde_mkv(&[SynthSubtitleTrack { raw_flags: raw, ..piste(b"fra", 2) }]));
    assert_eq!((pistes[0].forced, pistes[0].hearing_impaired), (false, false));
    assert_eq!(pistes[0].language, Some(*b"fra"));
}

// --- Pistes de sous-titres MP4 (tx3g) -----------------------------------------------------------

fn sonde_mp4(bytes: Vec<u8>) -> ProbeInfo {
    let info = probe(Cursor::new(bytes)).expect("MP4 valide");
    assert_contract(&info);
    info
}

fn mp4_piste_texte_stsd(handler: &[u8; 4], stsd: &[u8]) -> Vec<u8> {
    let trak = trak_described(None, &mdhd_language(Some(b"fra")), &hdlr_named(handler, b"ZZ-TEST-texte\0"), Some(stsd));
    let mvhd = mvhd_v0(1000, 10_000);
    concat(&[&ftyp(), &container(b"moov", &[&mvhd, &trak])])
}

/// GIVEN un MP4 avec une piste `tx3g` WHEN on le sonde THEN la piste a `Codec::Tx3g`.
#[test]
fn given_un_mp4_avec_piste_tx3g_when_on_sonde_then_le_codec_est_tx3g() {
    let pistes = pistes_sous_titres(sonde_mp4(reference_mp4_tx3g()));
    assert_eq!(pistes.len(), 1);
    assert_eq!(pistes[0].codec, Codec::Tx3g);

    for handler in [*b"sbtl", *b"subt", *b"text"] {
        let mut track = Mp4SubtitleTrack::tx3g(2, "fra", "ZZ-TEST-tx3g");
        track.handler = handler;
        let pistes = pistes_sous_titres(sonde_mp4(build_mp4_subtitles(&track)));
        assert_eq!(pistes.len(), 1, "handler {handler:?}");
        assert_eq!(pistes[0].codec, Codec::Tx3g, "handler {handler:?}");
    }
}

/// GIVEN une piste texte d'un autre format (ex. `clcp`) WHEN on le sonde THEN elle reste `Codec::Unknown`.
#[test]
fn given_un_mp4_avec_piste_texte_autre_format_when_on_sonde_then_elle_reste_unknown() {
    let pistes = pistes_sous_titres(sonde_mp4(reference_mp4_clcp()));
    assert_eq!(pistes.len(), 1);
    assert_eq!(pistes[0].codec, Codec::Unknown);

    for (handler, fourcc) in [(*b"text", *b"wvtt"), (*b"sbtl", *b"stpp"), (*b"text", *b"text"), (*b"clcp", *b"tx3g")] {
        let mut track = Mp4SubtitleTrack::tx3g(2, "eng", "ZZ-TEST-autre");
        track.handler = handler;
        track.sample_entry = fourcc;
        let pistes = pistes_sous_titres(sonde_mp4(build_mp4_subtitles(&track)));
        assert_eq!(pistes.len(), 1, "handler {handler:?}, fourcc {fourcc:?}");
        assert_eq!(pistes[0].codec, Codec::Unknown, "handler {handler:?}, fourcc {fourcc:?}");
    }
}

/// GIVEN une entree `stsd` tronquee WHEN on le sonde THEN erreur ou `Codec::Unknown` comme aujourd'hui, sans panique.
#[test]
fn given_un_mp4_avec_stsd_tronquee_when_on_sonde_then_erreur_ou_unknown_sans_panique() {
    let stsd_vide = boxed(b"stsd", &[]);
    let stsd_sans_compte = boxed(b"stsd", &[0, 0, 0, 0]);
    let stsd_sans_entree = boxed(b"stsd", &[0, 0, 0, 0, 0, 0, 0, 1]);
    let stsd_entree_4o = boxed(b"stsd", &[0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 16]);
    let stsd_entree_deborde = boxed(b"stsd", &[0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 64, b't', b'x', b'3', b'g']);
    let stsd_taille_invalide = boxed(b"stsd", &[0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 4, b't', b'x', b'3', b'g']);
    let stsd_compte_zero = boxed(b"stsd", &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, b't', b'x', b'3', b'g']);

    let cas: Vec<(&str, Vec<u8>)> = vec![
        ("ZZ-TEST-stsd-vide", mp4_piste_texte_stsd(b"text", &stsd_vide)),
        ("ZZ-TEST-stsd-sans-compte", mp4_piste_texte_stsd(b"text", &stsd_sans_compte)),
        ("ZZ-TEST-stsd-sans-entree", mp4_piste_texte_stsd(b"text", &stsd_sans_entree)),
        ("ZZ-TEST-stsd-entree-4o", mp4_piste_texte_stsd(b"text", &stsd_entree_4o)),
        ("ZZ-TEST-stsd-entree-deborde", mp4_piste_texte_stsd(b"text", &stsd_entree_deborde)),
        ("ZZ-TEST-stsd-taille-invalide", mp4_piste_texte_stsd(b"text", &stsd_taille_invalide)),
        ("ZZ-TEST-stsd-compte-zero", mp4_piste_texte_stsd(b"text", &stsd_compte_zero)),
        ("ZZ-TEST-stsd-double", reference_mp4_tx3g_duplicate_stsd()),
    ];

    for (nom, octets) in cas {
        if let Ok(info) = probe(Cursor::new(octets)) {
            assert_contract(&info);
            let pistes = pistes_sous_titres(info);
            assert_eq!(pistes.len(), 1, "{nom}");
            assert_eq!(pistes[0].codec, Codec::Unknown, "{nom}");
        }
    }
}
