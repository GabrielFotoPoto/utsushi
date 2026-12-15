//! Protocole version 2 (sous-lot 2.1, C44 à C49) : version exacte, `Seek`, sonde sans vidéo, pistes et chapitres
//! titrés, SAR, rotation, format de pixel, messages réservés. Données fictives uniquement.
mod commun;

use commun::*;
use utsushi_ipc::limits::*;
use utsushi_ipc::*;

fn lire(octets: &[u8]) -> Result<Option<Message>, IpcError> {
    read_message(&mut &octets[..])
}

fn refuse(msg: &Message, champ: &'static str) {
    assert_eq!(msg.validate(), Err(IpcError::InvalidField(champ)), "{msg:?}");
    assert_eq!(encode_frame(msg, &mut Vec::new()), Err(IpcError::InvalidField(champ)), "{msg:?}");
}

// ---- C44 : version exacte, sans négociation ---------------------------------------------------

#[test]
fn given_la_version_courante_when_on_la_lit_then_c_est_la_4() {
    assert_eq!(PROTOCOL_VERSION, 4);
}

/// C44 (contrat). GIVEN une poignée de main d'une autre version (y compris l'ancienne version 3)
/// WHEN le principal la lit THEN `UnsupportedVersion` ; et dans l'autre sens.
#[test]
fn given_une_poignee_de_main_d_une_autre_version_when_lue_then_unsupported_version_dans_les_deux_sens() {
    for version in [0u16, 1, 2, 3, 5, u16::MAX] {
        for role in [1u8, 2, 3, 4] {
            let frame = trame_brute(1, &charge_hello(version, role));
            assert_eq!(lire(&frame), Err(IpcError::UnsupportedVersion(version)), "version {version}, rôle {role}");
        }
    }
    let frame = trame_brute(1, &charge_hello(PROTOCOL_VERSION, 3));
    assert_eq!(lire(&frame), Ok(Some(Message::Hello { role: Role::Decode })));
}

// ---- C45, C46 : Seek ------------------------------------------------------------------------------

#[test]
fn given_un_seek_when_encode_puis_decode_then_mode_et_cible_sont_conserves() {
    for mode in SeekMode::ALL {
        for target_us in [0, 90_000_000, MAX_POSITION_US] {
            let msg = Message::Seek { epoch: 7, mode: *mode, target_us };
            assert_eq!(decode_frame(&trame(&msg)[4..]).unwrap(), msg);
        }
    }
}

/// C46. GIVEN un mode inconnu WHEN le `Seek` est lu THEN refusé (le fils s'arrête, C15).
#[test]
fn given_un_seek_d_un_mode_inconnu_when_lu_then_refuse() {
    for mode in [0u8, 3, 255] {
        let mut charge = 2u32.to_le_bytes().to_vec();
        charge.push(mode);
        charge.extend_from_slice(&1_000i64.to_le_bytes());
        assert_eq!(lire(&trame_brute(9, &charge)), Err(IpcError::InvalidField("mode")), "mode {mode}");
    }
}

#[test]
fn given_un_seek_hors_bornes_when_valide_ou_lu_then_refuse() {
    for target_us in [-1, MAX_POSITION_US + 1, i64::MIN, i64::MAX] {
        refuse(&Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us }, "target_us");
        let mut charge = 2u32.to_le_bytes().to_vec();
        charge.push(1);
        charge.extend_from_slice(&target_us.to_le_bytes());
        assert_eq!(lire(&trame_brute(9, &charge)), Err(IpcError::InvalidField("target_us")), "{target_us}");
    }
}

#[test]
fn given_un_seek_tronque_ou_avec_des_octets_en_trop_when_lu_then_refuse() {
    let frame = trame(&exemple(Kind::Seek));
    for k in 1..frame.len() {
        assert_eq!(lire(&frame[..k]), Err(IpcError::Truncated), "coupé à {k}");
    }
    let charge: Vec<u8> = frame[5..].iter().copied().chain([0]).collect();
    assert_eq!(lire(&trame_brute(9, &charge)), Err(IpcError::TrailingBytes(Kind::Seek)));
}

// ---- C47 : sonde, pistes, chapitres, titres -------------------------------------------------------

/// Une sonde à `n` pistes et `m` chapitres dont la trame est écrite à la main (l'encodeur refuserait).
fn sonde_forgee(pistes: u8, chapitres: u8, titre: &[u8]) -> Vec<u8> {
    let mut charge = vec![1u8]; // Container::Mp4
    charge.extend_from_slice(&10_000u64.to_le_bytes());
    charge.push(0); // pas de vidéo
    charge.push(pistes);
    for _ in 0..pistes {
        charge.extend_from_slice(&[2, b'f', b'r', b'a', titre.len() as u8]);
        charge.extend_from_slice(titre);
        charge.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0]); // codec, channels, sample_rate(4), default
    }
    charge.push(chapitres);
    for _ in 0..chapitres {
        charge.extend_from_slice(&0u64.to_le_bytes());
        charge.push(titre.len() as u8);
        charge.extend_from_slice(titre);
    }
    trame_brute(3, &charge)
}

#[test]
fn given_une_sonde_forgee_dans_les_bornes_when_lue_then_acceptee() {
    let Ok(Some(Message::Probe(sonde))) = lire(&sonde_forgee(MAX_TRACKS, MAX_CHAPTERS as u8, b"abc")) else {
        panic!("sonde forgée refusée");
    };
    assert_eq!(sonde.tracks.len(), MAX_TRACKS as usize);
    assert_eq!(sonde.chapters.len(), MAX_CHAPTERS);
}

#[test]
fn given_plus_de_pistes_que_la_borne_when_la_sonde_est_lue_ou_encodee_then_refusee() {
    // Sur le fil : refus dès le compte, sans lire les pistes (la trame n'en contient aucune).
    let mut charge = vec![1u8];
    charge.extend_from_slice(&10_000u64.to_le_bytes());
    charge.extend_from_slice(&[0, MAX_TRACKS + 1]);
    assert_eq!(lire(&trame_brute(3, &charge)), Err(IpcError::InvalidField("tracks")));
    assert_eq!(lire(&sonde_forgee(255, 0, b"")), Err(IpcError::InvalidField("tracks")));
    // À l'encodage.
    let mut sonde = exemple_sonde();
    sonde.tracks = vec![sonde.tracks[0].clone(); MAX_TRACKS as usize + 1];
    refuse(&Message::Probe(sonde), "tracks");
}

#[test]
fn given_plus_de_chapitres_que_la_borne_when_la_sonde_est_lue_ou_encodee_then_refusee() {
    let mut charge = vec![1u8];
    charge.extend_from_slice(&10_000u64.to_le_bytes());
    charge.extend_from_slice(&[0, 0, MAX_CHAPTERS as u8 + 1]);
    assert_eq!(lire(&trame_brute(3, &charge)), Err(IpcError::InvalidField("chapters")));
    assert_eq!(lire(&sonde_forgee(0, 255, b"")), Err(IpcError::InvalidField("chapters")));
    let mut sonde = exemple_sonde();
    sonde.chapters = vec![sonde.chapters[0].clone(); MAX_CHAPTERS + 1];
    refuse(&Message::Probe(sonde), "chapters");
}

#[test]
fn given_des_chapitres_hors_ordre_ou_hors_duree_when_valides_then_refuses() {
    let chapitre = |start_ms| ChapterInfo { start_ms, title: titre("x") };
    let mut sonde = exemple_sonde();
    sonde.chapters = vec![chapitre(5_000), chapitre(4_999)];
    refuse(&Message::Probe(sonde), "chapters");
    let mut sonde = exemple_sonde();
    sonde.chapters = vec![chapitre(MAX_DURATION_MS + 1)];
    refuse(&Message::Probe(sonde), "chapters");
    let mut sonde = exemple_sonde();
    sonde.chapters = vec![chapitre(1_000), chapitre(1_000), chapitre(MAX_DURATION_MS)];
    assert_eq!(Message::Probe(sonde).validate(), Ok(()));
}

#[test]
fn given_un_titre_trop_long_when_construit_ou_lu_then_refuse() {
    let trop_long = "a".repeat(MAX_TITLE_LEN + 1);
    assert_eq!(Title::new(&trop_long), Err(IpcError::InvalidField("title")));
    assert!(Title::new(&"a".repeat(MAX_TITLE_LEN)).is_ok());
    // 64 octets en caractères de 2 octets passent, 33 caractères de 2 octets (66 octets) non.
    assert!(Title::new(&"é".repeat(32)).is_ok());
    assert!(Title::new(&"é".repeat(33)).is_err());
    // Sur le fil : la longueur annoncée est contrôlée avant de lire le texte.
    let mut charge = vec![1u8];
    charge.extend_from_slice(&10_000u64.to_le_bytes());
    charge.extend_from_slice(&[0, 1, 2, b'f', b'r', b'a', MAX_TITLE_LEN as u8 + 1]);
    assert_eq!(lire(&trame_brute(3, &charge)), Err(IpcError::InvalidField("title")));
    assert_eq!(lire(&sonde_forgee(1, 0, trop_long.as_bytes())), Err(IpcError::InvalidField("title")));
}

#[test]
fn given_un_titre_non_utf8_when_lu_then_refuse() {
    for octets in [&[0xFF, 0xFE][..], &[b'a', 0xC3][..], &[0xED, 0xA0, 0x80][..], &[0xC0, 0xAF][..]] {
        assert_eq!(lire(&sonde_forgee(1, 0, octets)), Err(IpcError::InvalidField("title")), "{octets:?}");
        assert_eq!(lire(&sonde_forgee(0, 1, octets)), Err(IpcError::InvalidField("title")), "{octets:?}");
    }
}

/// Caractères de contrôle, séparateurs de ligne et de paragraphe, marques et isolats BiDi.
const INTERDITS: &[char] = &[
    '\u{0}', '\u{7}', '\u{8}', '\n', '\r', '\t', '\u{1B}', '\u{7F}', '\u{80}', '\u{85}', '\u{9F}', '\u{61C}',
    '\u{200E}', '\u{200F}', '\u{2028}', '\u{2029}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}',
    '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
];

#[test]
fn given_un_titre_avec_un_caractere_de_controle_ou_bidi_when_construit_ou_lu_then_refuse() {
    for c in INTERDITS {
        let texte = format!("a{c}b");
        assert_eq!(Title::new(&texte), Err(IpcError::InvalidField("title")), "U+{:04X}", *c as u32);
        assert_eq!(lire(&sonde_forgee(1, 0, texte.as_bytes())), Err(IpcError::InvalidField("title")));
        assert_eq!(lire(&sonde_forgee(0, 1, texte.as_bytes())), Err(IpcError::InvalidField("title")));
    }
}

#[test]
fn given_des_titres_ordinaires_when_construits_then_acceptes_y_compris_non_latins_et_emojis() {
    for texte in ["", "Piste 1", "Français - stéréo", "日本語 (5.1)", "🎬 Début", "e\u{0301}", "日本語\u{3000}espace"]
    {
        let title = Title::new(texte).unwrap_or_else(|_| panic!("{texte:?}"));
        assert_eq!(title.as_str(), texte);
    }
}

/// Règle du producteur : on retire les caractères interdits, on coupe sur une frontière de caractère.
#[test]
fn given_un_texte_du_fichier_when_assaini_then_il_passe_toujours_la_regle_du_principal() {
    for c in INTERDITS {
        let texte = format!("a{c}b{c}");
        assert_eq!(Title::sanitized(&texte).as_str(), "ab", "U+{:04X}", *c as u32);
    }
    let long = "é".repeat(100);
    let coupe = Title::sanitized(&long);
    assert_eq!(coupe.as_str().len(), MAX_TITLE_LEN, "coupé à 64 octets, jamais au milieu d'un caractère");
    assert_eq!(Title::new(coupe.as_str()), Ok(coupe));
    let emoji = Title::sanitized(&"🎬".repeat(30));
    assert_eq!(emoji.as_str().chars().count(), MAX_TITLE_LEN / 4);
    assert_eq!(Title::sanitized("").as_str(), "");
    let mut rng = Rng::new(0x5EED_2001);
    let alphabet: Vec<char> = INTERDITS.iter().copied().chain(['a', 'é', '日', '🎬', ' ']).collect();
    for _ in 0..2_000 {
        let texte: String = (0..rng.below(120)).map(|_| rng.pick(&alphabet)).collect();
        let propre = Title::sanitized(&texte);
        assert_eq!(Title::new(propre.as_str()).as_ref(), Ok(&propre));
    }
}

/// Le contenu d'un fichier ne doit jamais sortir dans un journal : `Debug` n'écrit que la longueur.
#[test]
fn given_une_sonde_titree_when_elle_est_ecrite_avec_debug_then_aucun_titre_n_apparait() {
    let secret = "ZZ-TEST-titre-secret";
    let mut sonde = exemple_sonde();
    sonde.tracks[0].title = titre(secret);
    sonde.chapters[0].title = titre(secret);
    let texte = format!("{:?} {:?}", sonde, Message::Probe(sonde.clone()));
    assert!(!texte.contains(secret) && !texte.contains("secret"), "{texte}");
    assert!(texte.contains("Title(20 octets)"));
}

#[test]
fn given_une_langue_invalide_when_validee_ou_lue_then_refusee() {
    for code in [*b"FRA", *b"fr1", *b"f r", [0xC3, 0xA9, b'a'], [b'f', 0, b'a']] {
        let mut sonde = exemple_sonde();
        sonde.tracks[1].language = Some(code);
        if code.iter().all(|b| *b == 0) {
            continue;
        }
        refuse(&Message::Probe(sonde), "language");
    }
    let mut sonde = exemple_sonde();
    sonde.tracks[1].language = None;
    let frame = trame(&Message::Probe(sonde.clone()));
    assert_eq!(decode_frame(&frame[4..]).unwrap(), Message::Probe(sonde));
}

#[test]
fn given_un_genre_de_piste_ou_un_drapeau_video_inconnu_when_lu_then_refuse() {
    let mut charge = vec![1u8];
    charge.extend_from_slice(&10_000u64.to_le_bytes());
    charge.extend_from_slice(&[2]); // drapeau vidéo ni 0 ni 1
    assert_eq!(lire(&trame_brute(3, &charge)), Err(IpcError::InvalidField("video")));
    for genre in [0u8, 5, 255] {
        let mut charge = vec![1u8];
        charge.extend_from_slice(&10_000u64.to_le_bytes());
        charge.extend_from_slice(&[0, 1, genre, b'f', b'r', b'a', 0]);
        assert_eq!(lire(&trame_brute(3, &charge)), Err(IpcError::InvalidField("track_kind")), "genre {genre}");
    }
}

// ---- Sonde sans piste vidéo (préparation du lot son) ----------------------------------------------

/// GIVEN un fichier audio seul WHEN la sonde l'annonce THEN zéro piste vidéo, sans erreur du contrat.
#[test]
fn given_une_sonde_sans_video_when_encodee_puis_decodee_then_elle_est_acceptee_et_identique() {
    let audio = ProbeInfo {
        container: Container::Mp4,
        duration_ms: 180_000,
        video: None,
        tracks: vec![TrackInfo::basic(TrackKind::Audio, Some(*b"eng"), titre(""))],
        chapters: vec![],
    };
    let msg = Message::Probe(audio);
    assert_eq!(msg.validate(), Ok(()));
    assert_eq!(decode_frame(&trame(&msg)[4..]).unwrap(), msg);
    let sans_rien = Message::Probe(ProbeInfo {
        container: Container::Unknown,
        duration_ms: 0,
        video: None,
        tracks: vec![],
        chapters: vec![],
    });
    assert_eq!(decode_frame(&trame(&sans_rien)[4..]).unwrap(), sans_rien);
}

#[test]
fn given_une_sonde_sans_video_when_la_session_la_recoit_then_elle_est_livree() {
    let mut s = Session::new(Peer::Analyze);
    s.send(&Message::Hello { role: Role::Main }).unwrap();
    s.receive(&Message::Hello { role: Role::Analyze }).unwrap();
    s.send(&Message::Open { epoch: 1, file_handle: 0x1A4, start_us: 0 }).unwrap();
    let audio = Message::Probe(ProbeInfo {
        container: Container::Mp4,
        duration_ms: 1,
        video: None,
        tracks: vec![],
        chapters: vec![],
    });
    assert_eq!(s.receive(&audio), Ok(Verdict::Deliver));
    assert_eq!(s.state(), State::Done);
}

// ---- C48 : SAR et rotation ------------------------------------------------------------------------

#[test]
fn given_un_sar_4_3_et_une_rotation_90_when_la_sonde_et_le_pool_sont_encodes_then_ils_les_portent() {
    let sar = Sar::new(4, 3);
    assert_eq!(sar, Some(Sar { num: 4, den: 3 }));
    let video = VideoInfo { sar, rotation: Rotation::Deg90, ..exemple_video() };
    let sonde = Message::Probe(ProbeInfo { video: Some(video), ..exemple_sonde() });
    let Message::Probe(retour) = decode_frame(&trame(&sonde)[4..]).unwrap() else { unreachable!() };
    let retour = retour.video.unwrap();
    assert_eq!((retour.sar, retour.rotation), (sar, Rotation::Deg90));

    let pool = Message::PoolInit(PoolInit { sar, rotation: Rotation::Deg90, ..exemple_pool() });
    let Message::PoolInit(retour) = decode_frame(&trame(&pool)[4..]).unwrap() else { unreachable!() };
    assert_eq!((retour.sar, retour.rotation), (sar, Rotation::Deg90));
}

#[test]
fn given_un_sar_hors_bornes_when_construit_valide_ou_lu_then_refuse() {
    for (num, den) in [(0, 1), (1, 0), (17, 1), (1, 17), (65535, 1), (1, 65535), (65535, 3000)] {
        assert_eq!(Sar::new(num, den), None, "{num}:{den}");
        let sar = Some(Sar { num, den });
        refuse(&Message::PoolInit(PoolInit { sar, ..exemple_pool() }), "sar");
        refuse(
            &Message::Probe(ProbeInfo { video: Some(VideoInfo { sar, ..exemple_video() }), ..exemple_sonde() }),
            "sar",
        );
    }
    for (num, den) in [(1, 1), (16, 1), (1, 16), (65535, 65535), (4, 3), (32, 27)] {
        assert!(Sar::new(num, den).is_some(), "{num}:{den}");
    }
    // Sur le fil : un des deux seulement nul est un SAR invalide, pas un SAR inconnu.
    for (num, den) in [(0u16, 5u16), (5, 0), (100, 1)] {
        let mut frame = trame(&Message::PoolInit(exemple_pool()));
        let at = 4 + 1 + 4 + 8 + 4 + 4 + 1 + 1 + 1;
        frame[at..at + 2].copy_from_slice(&num.to_le_bytes());
        frame[at + 2..at + 4].copy_from_slice(&den.to_le_bytes());
        assert_eq!(decode_frame(&frame[4..]), Err(IpcError::InvalidField("sar")), "{num}:{den}");
    }
}

#[test]
fn given_une_rotation_inconnue_when_lue_then_refusee() {
    let mut frame = trame(&Message::PoolInit(exemple_pool()));
    let at = 4 + 1 + 4 + 8 + 4 + 4 + 1 + 1 + 1 + 4;
    for valeur in [4u8, 90, 255] {
        frame[at] = valeur;
        assert_eq!(decode_frame(&frame[4..]), Err(IpcError::InvalidField("rotation")), "{valeur}");
    }
}

// ---- C49 : format de pixel ------------------------------------------------------------------------

/// C49 (contrat). P010 est déclarable (le contrat le porte) ; c'est le principal qui répond `UnsupportedFormat`
/// (voir `map::check_pool` dans `utsushi-app`). Un format inconnu ou `Unknown` dans un pool est refusé ici.
#[test]
fn given_p010_when_le_pool_est_encode_puis_decode_then_il_est_porte_tel_quel() {
    let pool = Message::PoolInit(PoolInit { pixel_format: PixelFormat::P010, ..exemple_pool() });
    assert_eq!(decode_frame(&trame(&pool)[4..]).unwrap(), pool);
}

#[test]
fn given_un_format_de_pixel_inconnu_ou_absent_du_pool_when_lu_ou_valide_then_refuse() {
    refuse(&Message::PoolInit(PoolInit { pixel_format: PixelFormat::Unknown, ..exemple_pool() }), "pixel_format");
    let mut frame = trame(&Message::PoolInit(exemple_pool()));
    let at = 4 + 1 + 4 + 8 + 4 + 4 + 1 + 1;
    for valeur in [3u8, 100, 255] {
        frame[at] = valeur;
        assert_eq!(decode_frame(&frame[4..]), Err(IpcError::InvalidField("pixel_format")), "{valeur}");
    }
}

#[test]
fn given_un_format_de_pixel_dans_la_sonde_when_il_est_inconnu_ou_non_nv12_then_la_sonde_reste_valide() {
    for format in PixelFormat::ALL {
        let video = VideoInfo { pixel_format: *format, ..exemple_video() };
        let msg = Message::Probe(ProbeInfo { video: Some(video), ..exemple_sonde() });
        assert_eq!(decode_frame(&trame(&msg)[4..]).unwrap(), msg);
    }
}

// ---- Messages réservés : Step, Rate, Stats -------------------------------------------------------

#[test]
fn given_un_rate_hors_bornes_when_valide_ou_lu_then_refuse() {
    for rate_permille in [0, 1, MIN_RATE_PERMILLE - 1, MAX_RATE_PERMILLE + 1, u16::MAX] {
        refuse(&Message::Rate { epoch: 1, rate_permille }, "rate");
        let mut charge = 1u32.to_le_bytes().to_vec();
        charge.extend_from_slice(&rate_permille.to_le_bytes());
        assert_eq!(lire(&trame_brute(11, &charge)), Err(IpcError::InvalidField("rate")), "{rate_permille}");
    }
    for rate_permille in [MIN_RATE_PERMILLE, 1000, MAX_RATE_PERMILLE] {
        let msg = Message::Rate { epoch: 1, rate_permille };
        assert_eq!(decode_frame(&trame(&msg)[4..]).unwrap(), msg);
    }
}

#[test]
fn given_les_messages_reserves_when_encodes_puis_decodes_then_identiques_et_sans_octet_en_trop() {
    for kind in [Kind::Step, Kind::Rate, Kind::Stats, Kind::StatsReply] {
        let msg = exemple(kind);
        let frame = trame(&msg);
        assert_eq!(decode_frame(&frame[4..]).unwrap(), msg);
        let charge: Vec<u8> = frame[5..].iter().copied().chain([7]).collect();
        assert_eq!(lire(&trame_brute(kind as u8, &charge)), Err(IpcError::TrailingBytes(kind)));
    }
}

// ---- StatsReply (2.16) -------------------------------------------------------------------------

/// C75. `0` est le débit vidéo « inconnu », pas une valeur de débit valide à masquer : la trame porte toujours
/// le même nombre d'octets, que le débit soit connu ou non.
#[test]
fn given_un_debit_video_inconnu_or_connu_when_encode_puis_decode_then_conserve() {
    for video_bitrate_bps in [0u32, 1, 2_500_000, u32::MAX] {
        let msg = Message::StatsReply { epoch: 1, video_bitrate_bps, audio_bitrate_bps: 0 };
        assert_eq!(decode_frame(&trame(&msg)[4..]).unwrap(), msg);
        assert_eq!(trame(&msg).len(), 17);
    }
}

#[test]
fn given_le_code_not_supported_when_error_est_encode_then_il_voyage_et_aucun_texte_avec() {
    let msg = Message::Error { code: ErrorCode::NotSupported };
    let frame = trame(&msg);
    assert_eq!(frame.len(), 6);
    assert_eq!(decode_frame(&frame[4..]).unwrap(), msg);
}

#[test]
fn given_un_rapport_lu_dans_un_fichier_when_il_est_ramene_a_un_sar_then_reduit_borne_ou_ignore() {
    assert_eq!(Sar::from_ratio(16, 12), Sar::new(4, 3));
    assert_eq!(Sar::from_ratio(1_000_000, 750_000), Sar::new(4, 3));
    assert_eq!(Sar::from_ratio(u32::MAX, u32::MAX), Sar::new(1, 1));
    for (h, v) in [(0, 0), (0, 5), (5, 0), (100, 1), (1, 100), (u32::MAX, 1), (u32::MAX, u32::MAX - 1)] {
        assert_eq!(Sar::from_ratio(h, v), None, "{h}:{v}");
    }
}

/// Zéro-largeur et contrôles de direction : une plage par test (U+200B à U+200F, U+202A à U+202E, U+2060 à U+2064,
/// U+2066 à U+2069, U+FEFF), bornes comprises ; les caractères voisins assignés (espaces fines, tiret, espace
/// insécable étroite...) restent permis.
#[test]
fn given_chaque_plage_de_zero_largeur_ou_de_direction_when_un_titre_la_contient_then_refuse_et_assaini() {
    let plages: [(u32, u32); 5] =
        [(0x200B, 0x200F), (0x202A, 0x202E), (0x2060, 0x2064), (0x2066, 0x2069), (0xFEFF, 0xFEFF)];
    for (debut, fin) in plages {
        for code in debut..=fin {
            let c = char::from_u32(code).unwrap();
            let texte = format!("a{c}b");
            assert_eq!(Title::new(&texte), Err(IpcError::InvalidField("title")), "U+{code:04X} accepté");
            assert_eq!(Title::sanitized(&texte).as_str(), "ab", "U+{code:04X} non retiré");
            assert_eq!(
                lire(&sonde_forgee(1, 0, texte.as_bytes())),
                Err(IpcError::InvalidField("title")),
                "U+{code:04X}"
            );
            assert_eq!(
                lire(&sonde_forgee(0, 1, texte.as_bytes())),
                Err(IpcError::InvalidField("title")),
                "U+{code:04X}"
            );
        }
    }
    for permis in [0x200A, 0x2010, 0x202F, 0x205F, 0x2070, 0x3000, 0xFF21] {
        let c = char::from_u32(permis).unwrap();
        assert!(Title::new(&format!("a{c}b")).is_ok(), "U+{permis:04X} refusé à tort");
    }
}
