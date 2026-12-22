//! Protocole version 7 (lot T.2a) : drapeaux `forced` et `hearing_impaired` dans `TrackInfo`, et transport borné des
//! cues de sous-titres du processus d'analyse vers le principal, que le principal revalide (CT12, CT16, menace 2).
//! Une seule incrémentation de version pour les deux changements. Données fictives (`ZZ-TEST`).
mod commun;

use commun::*;
use utsushi_ipc::limits::*;
use utsushi_ipc::subtitle::{pack_cues, revalidate_cues, revalider_texte_cue};
use utsushi_ipc::*;

fn lire(octets: &[u8]) -> Result<Option<Message>, IpcError> {
    read_message(&mut &octets[..])
}

fn cue(start_ms: i64, end_ms: i64, texte: &str) -> SubtitleCue {
    SubtitleCue {
        alignment: 0,
        truncated: false,
        start_ms,
        end_ms,
        lines: texte.split('\n').map(|ligne| SubtitleLine { spans: vec![SubtitleSpan::plain(ligne)] }).collect(),
    }
}

fn texte_de(cue: &SubtitleCue) -> String {
    cue.lines
        .iter()
        .map(|ligne| ligne.spans.iter().map(|span| span.text.as_str()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

// ---- Version -----------------------------------------------------------------------------------

#[test]
fn given_la_version_courante_when_on_la_lit_then_c_est_la_7() {
    const { assert!(PROTOCOL_VERSION >= 7) };
}

/// 6.3 GIVEN un fils en v6 ou un principal en v7 WHEN ils se rencontrent THEN refus de version propre, dans les deux sens.
#[test]
fn given_un_hello_v6_when_lu_par_le_nouveau_pair_then_unsupported_version() {
    for role in [1u8, 2, 3, 4] {
        for version in [6u16, 7, 8] {
            let frame = trame_brute(1, &charge_hello(version, role));
            assert_eq!(lire(&frame), Err(IpcError::UnsupportedVersion(version)), "rôle {role}");
        }
    }
    let frame = trame_brute(1, &charge_hello(PROTOCOL_VERSION, 2));
    assert_eq!(lire(&frame), Ok(Some(Message::Hello { role: Role::Analyze })));
}

#[test]
fn given_un_hello_v7_when_un_ancien_pair_v6_le_lit_then_il_le_refuse() {
    let mut hello = Vec::new();
    write_message(&mut hello, &Message::Hello { role: Role::Main }).unwrap();
    assert_eq!(
        u16::from_le_bytes([hello[9], hello[10]]),
        PROTOCOL_VERSION,
        "un pair v6 ou v7 lit PROTOCOL_VERSION et refuse"
    );
}

// ---- Drapeaux de piste (6.4, côté contrat) -----------------------------------------------------------

fn sonde_avec_drapeaux(forced: bool, hearing_impaired: bool) -> ProbeInfo {
    let mut sonde = exemple_sonde();
    sonde.tracks.push(TrackInfo {
        kind: TrackKind::Subtitle,
        language: Some(*b"fra"),
        title: titre("ZZ-TEST forcés"),
        codec: Codec::Unknown,
        channels: 0,
        sample_rate: 0,
        default: true,
        track_id: 0,
        forced,
        hearing_impaired,
    });
    sonde
}

#[test]
fn given_des_drapeaux_forced_et_sdh_when_aller_retour_then_conserves() {
    for (forced, sdh) in [(false, false), (true, false), (false, true), (true, true)] {
        let sonde = sonde_avec_drapeaux(forced, sdh);
        let mut buf = Vec::new();
        write_message(&mut buf, &Message::Probe(sonde.clone())).unwrap();
        let Ok(Some(Message::Probe(relue))) = lire(&buf) else { panic!("sonde attendue") };
        assert_eq!(relue, sonde);
        let piste = relue.tracks.last().unwrap();
        assert_eq!((piste.forced, piste.hearing_impaired), (forced, sdh));
    }
}

#[test]
fn given_un_drapeau_hors_0_et_1_dans_une_sonde_forgee_when_lue_then_invalid_field() {
    let mut buf = Vec::new();
    write_message(&mut buf, &Message::Probe(sonde_avec_drapeaux(true, true))).unwrap();
    // Les deux drapeaux sont les deux octets qui suivent `default` de la dernière piste, avant le compte de chapitres.
    let fin_pistes = buf.len() - (1 + 8 + 1 + "Début".len());
    for (decalage, champ) in [(2, "forced"), (1, "hearing_impaired")] {
        let mut forgee = buf.clone();
        forgee[fin_pistes - decalage] = 2;
        assert_eq!(lire(&forgee), Err(IpcError::InvalidField(champ)), "{champ}");
    }
}

#[test]
fn given_une_piste_basique_when_construite_then_aucun_drapeau_n_est_pose() {
    let piste = TrackInfo::basic(TrackKind::Subtitle, None, Title::default());
    assert!(!piste.forced && !piste.hearing_impaired && !piste.default);
}

// ---- Transport des cues (6.1) ------------------------------------------------------------------------

#[test]
fn given_trois_cues_when_envoyees_then_le_principal_recoit_trois_cues_identiques_en_texte_brut() {
    let cues = vec![
        cue(1_000, 2_500, "ZZ-TEST premiere"),
        cue(3_000, 4_000, "ZZ-TEST seconde ligne un\nZZ-TEST seconde ligne deux"),
        SubtitleCue {
            alignment: 0,
            truncated: false,
            start_ms: 5_000,
            end_ms: 6_000,
            lines: vec![SubtitleLine {
                spans: vec![
                    SubtitleSpan { text: "gras ".into(), bold: true, italic: false, underline: false, color: None },
                    SubtitleSpan { text: "italique".into(), bold: false, italic: true, underline: true, color: None },
                ],
            }],
        },
    ];
    let messages = pack_cues(&cues);
    assert_eq!(messages.len(), 1, "trois petites cues tiennent dans une trame");
    let mut recues = Vec::new();
    for message in &messages {
        let mut buf = Vec::new();
        write_message(&mut buf, message).unwrap();
        let Ok(Some(Message::SubtitleCues { last, cues })) = lire(&buf) else { panic!("cues attendues") };
        assert!(last);
        recues.extend(cues);
    }
    assert_eq!(recues, cues);
}

#[test]
fn given_aucune_cue_when_empaquetee_then_un_seul_message_vide_marque_la_fin() {
    assert_eq!(pack_cues(&[]), vec![Message::SubtitleCues { last: true, cues: vec![] }]);
}

/// 12 : le transport n'est pas plafonné à 256 octets, et chaque trame reste sous 16 Kio.
#[test]
fn given_beaucoup_de_grosses_cues_when_empaquetees_then_chaque_trame_tient_en_16_kio_et_rien_n_est_perdu() {
    let grosse = "é".repeat(MAX_CUE_TEXT_BYTES / 2);
    let cues: Vec<SubtitleCue> = (0..300).map(|i| cue(i * 10, i * 10 + 5, &grosse)).collect();
    let messages = pack_cues(&cues);
    assert!(messages.len() > 30, "300 cues de 2 Kio font beaucoup de trames : {}", messages.len());
    let mut total = Vec::new();
    for (indice, message) in messages.iter().enumerate() {
        let mut buf = Vec::new();
        let ecrit = write_message(&mut buf, message).unwrap();
        assert!(ecrit - 4 <= MAX_FRAME_LEN, "trame {indice} : {ecrit} octets");
        let Ok(Some(Message::SubtitleCues { last, cues })) = lire(&buf) else { panic!("cues attendues") };
        assert_eq!(last, indice + 1 == messages.len());
        total.extend(cues);
    }
    assert_eq!(total, cues);
}

#[test]
fn given_une_trame_de_cues_trop_grande_when_encodee_then_refusee_sans_rien_ecrire() {
    let trop = SubtitleCue {
        alignment: 0,
        truncated: false,
        start_ms: 0,
        end_ms: 1,
        lines: vec![SubtitleLine { spans: vec![SubtitleSpan::plain(&"a".repeat(MAX_CUE_TEXT_BYTES))] }],
    };
    let message = Message::SubtitleCues { last: true, cues: vec![trop; MAX_FRAME_LEN / MAX_CUE_TEXT_BYTES + 2] };
    let mut out = vec![0xAA];
    let erreur = encode_frame(&message, &mut out).unwrap_err();
    assert!(matches!(erreur, IpcError::FrameTooLarge(_) | IpcError::InvalidField(_)), "{erreur:?}");
    assert_eq!(out, [0xAA], "le tampon est laissé tel qu'il était");
}

#[test]
fn given_une_trame_de_cues_annoncee_au_dela_de_16_kio_when_lue_then_refusee_avant_la_charge() {
    let mut trame = Vec::new();
    trame.extend_from_slice(&((MAX_FRAME_LEN as u32) + 1).to_le_bytes());
    trame.push(Kind::SubtitleCues as u8);
    assert_eq!(lire(&trame), Err(IpcError::FrameTooLarge(MAX_FRAME_LEN + 1)));
}

#[test]
fn given_les_bornes_de_forme_when_depassees_then_invalid_field() {
    let ok = cue(0, 1_000, "ZZ-TEST");
    let ligne = || SubtitleLine { spans: vec![SubtitleSpan::plain("x")] };
    let cas: Vec<(&str, SubtitleCue)> = vec![
        (
            "lines",
            SubtitleCue { alignment: 0, truncated: false, lines: vec![ligne(); MAX_CUE_LINES + 1], ..ok.clone() },
        ),
        (
            "spans",
            SubtitleCue {
                alignment: 0,
                truncated: false,
                lines: vec![SubtitleLine { spans: vec![SubtitleSpan::plain("x"); MAX_CUE_SPANS + 1] }],
                ..ok.clone()
            },
        ),
        (
            "text",
            SubtitleCue {
                alignment: 0,
                truncated: false,
                lines: vec![SubtitleLine { spans: vec![SubtitleSpan::plain(&"a".repeat(MAX_CUE_TEXT_BYTES + 1))] }],
                ..ok.clone()
            },
        ),
        (
            "text",
            SubtitleCue {
                alignment: 0,
                truncated: false,
                lines: vec![SubtitleLine { spans: vec![SubtitleSpan::plain("")] }],
                ..ok.clone()
            },
        ),
    ];
    for (champ, mauvaise) in cas {
        let message = Message::SubtitleCues { last: true, cues: vec![mauvaise] };
        assert_eq!(
            message.validate(),
            Err(IpcError::InvalidField(match champ {
                "lines" => "cue_lines",
                "spans" => "cue_spans",
                _ => "cue_text",
            })),
            "{champ}"
        );
    }
    let trop_de_cues = Message::SubtitleCues { last: true, cues: vec![ok; MAX_CUES_PER_FRAME + 1] };
    assert_eq!(trop_de_cues.validate(), Err(IpcError::InvalidField("cues")));
}

#[test]
fn given_un_octet_de_style_inconnu_ou_un_drapeau_last_hors_0_et_1_when_lu_then_invalid_field() {
    let mut buf = Vec::new();
    write_message(&mut buf, &Message::SubtitleCues { last: true, cues: vec![cue(0, 1, "a")] }).unwrap();
    let mut mauvais_last = buf.clone();
    mauvais_last[5] = 2;
    assert_eq!(lire(&mauvais_last), Err(IpcError::InvalidField("last")));
    // Dernier octet de la charge : un bit de style inconnu (au-delà de gras, italique, souligné).
    let mut mauvais_style = buf.clone();
    let dernier = mauvais_style.len() - 4;
    mauvais_style[dernier] = 0x10;
    assert_eq!(lire(&mauvais_style), Err(IpcError::InvalidField("style")));
}

#[test]
fn given_un_texte_de_cue_qui_n_est_pas_de_l_utf8_when_lu_then_invalid_field() {
    let mut buf = Vec::new();
    write_message(&mut buf, &Message::SubtitleCues { last: true, cues: vec![cue(0, 1, "a")] }).unwrap();
    let dernier = buf.len() - 1;
    buf[dernier] = 0xFF;
    assert_eq!(lire(&buf), Err(IpcError::InvalidField("cue_text")));
}

// ---- Automate : session de sous-titres ------------------------------------------------------------------

fn session_sous_titres() -> Session {
    let mut s = Session::new(Peer::Subtitles);
    s.send(&Message::Hello { role: Role::Main }).unwrap();
    s.receive(&Message::Hello { role: Role::Analyze }).unwrap();
    s.send(&Message::Open { epoch: 1, file_handle: 0x1A4, start_us: 0 }).unwrap();
    s
}

#[test]
fn given_une_session_de_sous_titres_when_les_cues_arrivent_puis_last_then_done() {
    let mut s = session_sous_titres();
    assert_eq!(s.state(), State::AwaitCues);
    let lot = |last| Message::SubtitleCues { last, cues: vec![cue(0, 1_000, "ZZ-TEST")] };
    assert_eq!(s.receive(&lot(false)), Ok(Verdict::Deliver));
    assert_eq!(s.state(), State::AwaitCues);
    assert_eq!(s.receive(&lot(true)), Ok(Verdict::Deliver));
    assert_eq!(s.state(), State::Done);
    assert!(s.receive(&lot(true)).is_err(), "rien n'est permis après la fin");
}

#[test]
fn given_des_cues_hors_session_de_sous_titres_when_recues_then_refusees() {
    let lot = Message::SubtitleCues { last: true, cues: vec![] };
    // Avant l'Open.
    let mut avant = Session::new(Peer::Subtitles);
    avant.send(&Message::Hello { role: Role::Main }).unwrap();
    avant.receive(&Message::Hello { role: Role::Analyze }).unwrap();
    assert!(matches!(avant.receive(&lot), Err(IpcError::OutOfSequence { .. })));
    // Dans une session d'analyse vidéo ou de décodage.
    for peer in [Peer::Analyze, Peer::Decode, Peer::Audio] {
        let role = match peer {
            Peer::Analyze => Role::Analyze,
            Peer::Decode => Role::Decode,
            _ => Role::Audio,
        };
        let mut s = Session::new(peer);
        s.send(&Message::Hello { role: Role::Main }).unwrap();
        s.receive(&Message::Hello { role }).unwrap();
        s.send(&Message::Open { epoch: 1, file_handle: 0x1A4, start_us: 0 }).unwrap();
        assert!(s.receive(&lot).is_err(), "{peer:?}");
        assert_eq!(s.state(), State::Closed);
    }
}

#[test]
fn given_le_principal_when_il_envoie_des_cues_then_mauvais_sens() {
    let mut s = session_sous_titres();
    let lot = Message::SubtitleCues { last: true, cues: vec![] };
    assert_eq!(s.send(&lot), Err(IpcError::WrongDirection(Kind::SubtitleCues)));
}

#[test]
fn given_une_session_de_sous_titres_when_une_sonde_arrive_then_refusee() {
    let mut s = session_sous_titres();
    assert!(s.receive(&exemple(Kind::Probe)).is_err());
    assert_eq!(s.state(), State::Closed);
}

/// Le fils ne peut pas faire avaler plus que le total convenu, même par petits lots (menace 2, mémoire).
#[test]
fn given_un_fils_qui_depasse_le_total_de_cues_when_les_lots_s_enchainent_then_la_session_est_fermee() {
    let mut s = session_sous_titres();
    let lot = Message::SubtitleCues { last: false, cues: vec![cue(0, 1, "a"); MAX_CUES_PER_FRAME] };
    let mut recus = 0;
    let erreur = loop {
        match s.receive(&lot) {
            Ok(_) => recus += MAX_CUES_PER_FRAME,
            Err(e) => break e,
        }
        assert!(recus <= MAX_SUBTITLE_CUES, "la session aurait dû refuser avant");
    };
    assert_eq!(erreur, IpcError::InvalidField("cues"));
    assert_eq!(s.state(), State::Closed);
}

// ---- Revalidation par le principal (6.2, CT16) --------------------------------------------------------------

#[test]
fn given_un_texte_hostile_when_revalide_then_les_marques_arabes_et_hebraiques_sont_gardees_et_le_reste_retire() {
    let brut = "\u{200F}مرحبا\u{061C} ZZ\u{200E}-TEST\u{202E}evil\u{202A}\u{2066}\u{2069}\u{200B}\u{200C}\u{200D}\u{2060}\u{FEFF}\u{0007}\u{0085}\t!";
    assert_eq!(revalider_texte_cue(brut), "\u{200F}مرحبا\u{061C} ZZ\u{200E}-TESTevil!");
    assert_eq!(revalider_texte_cue("a\nb"), "a\nb", "le saut de ligne est conservé");
    assert_eq!(revalider_texte_cue("\u{2028}x\u{2029}"), "x");
}

#[test]
fn given_un_texte_trop_long_when_revalide_then_borne_a_10_lignes_et_2048_octets_sur_une_frontiere_de_caractere() {
    let onze_lignes = (0..11).map(|i| format!("ligne {i}")).collect::<Vec<_>>().join("\n");
    assert_eq!(revalider_texte_cue(&onze_lignes).lines().count(), MAX_CUE_LINES);
    let long = "é".repeat(5_000);
    let borne = revalider_texte_cue(&long);
    assert!(borne.len() <= MAX_CUE_TEXT_BYTES && borne.len() >= MAX_CUE_TEXT_BYTES - 1);
    assert!(borne.chars().all(|c| c == 'é'));
}

#[test]
fn given_des_cues_forgees_when_revalidees_then_les_minutages_invalides_sont_ecartes_et_le_texte_est_assaini() {
    let cues = vec![
        cue(-1, 1_000, "negatif"),
        cue(2_000, 1_000, "fin avant debut"),
        cue(2_000, 2_000, "vide de duree"),
        cue(0, MAX_CUE_DURATION_MS + 1, "trop long"),
        cue(MAX_TIME_MS + 1, MAX_TIME_MS + 2, "hors bornes"),
        cue(0, 1_000, "\u{202E}\u{200B}\u{0007}"),
        cue(0, 1_000, "ok \u{202E}garde\u{200F}"),
        cue(1_000, 2_000, "ZZ-TEST \u{0000}suite"),
    ];
    let gardees = revalidate_cues(cues);
    let textes: Vec<String> = gardees.iter().map(texte_de).collect();
    assert_eq!(textes, ["ok garde\u{200F}", "ZZ-TEST suite"]);
    assert!(gardees.iter().all(|c| 0 <= c.start_ms && c.start_ms < c.end_ms));
}

#[test]
fn given_des_cues_a_plus_de_lignes_et_de_texte_que_permis_when_revalidees_then_elles_sont_bornees() {
    let hostile = SubtitleCue {
        alignment: 0,
        truncated: false,
        start_ms: 0,
        end_ms: 1_000,
        lines: (0..40)
            .map(|i| SubtitleLine { spans: vec![SubtitleSpan::plain(&format!("{i}{}", "z".repeat(500)))] })
            .collect(),
    };
    let sortie = revalidate_cues(vec![hostile]);
    assert_eq!(sortie.len(), 1);
    assert!(sortie[0].lines.len() <= MAX_CUE_LINES);
    let octets: usize = sortie[0].lines.iter().flat_map(|l| &l.spans).map(|s| s.text.len()).sum();
    assert!(octets <= MAX_CUE_TEXT_BYTES, "{octets}");
}

#[test]
fn given_un_saut_de_ligne_dans_un_fragment_when_revalide_then_il_devient_une_espace_et_les_styles_sont_gardes() {
    let c = SubtitleCue {
        alignment: 0,
        truncated: false,
        start_ms: 0,
        end_ms: 10,
        lines: vec![SubtitleLine {
            spans: vec![SubtitleSpan { text: "a\nb".into(), bold: true, italic: false, underline: true, color: None }],
        }],
    };
    let sortie = revalidate_cues(vec![c]);
    let span = &sortie[0].lines[0].spans[0];
    assert_eq!((span.text.as_str(), span.bold, span.italic, span.underline), ("a b", true, false, true));
}

/// Le texte des cues ne sort jamais dans un message de débogage (C29).
#[test]
fn given_une_cue_when_formatee_en_debug_then_son_texte_n_apparait_pas() {
    let message = Message::SubtitleCues { last: true, cues: vec![cue(0, 1, "ZZ-TEST-secret-de-dialogue")] };
    assert!(!format!("{message:?}").contains("secret"), "{message:?}");
    assert!(!format!("{:?}", cue(0, 1, "ZZ-TEST-secret-de-dialogue")).contains("secret"));
}

// ---- Second avis T2 : plafonds globaux, lots vides, revalidation (points 1 à 4) ---------------------------------

#[test]
fn given_un_lot_vide_non_final_when_valide_then_refuse_immediatement() {
    let vide = Message::SubtitleCues { last: false, cues: vec![] };
    assert_eq!(vide.validate(), Err(IpcError::InvalidField("cues")));
    let mut s = session_sous_titres();
    assert_eq!(s.receive(&vide), Err(IpcError::InvalidField("cues")));
    assert_eq!(s.state(), State::Closed);
    // Un lot vide final reste la fin d'une session sans cue.
    assert!(Message::SubtitleCues { last: true, cues: vec![] }.validate().is_ok());
}

#[test]
fn given_trop_de_lots_when_ils_s_enchainent_then_la_session_est_fermee_sur_batches() {
    let mut s = session_sous_titres();
    let lot = Message::SubtitleCues { last: false, cues: vec![cue(0, 1, "a")] };
    for _ in 0..MAX_SUBTITLE_BATCHES {
        assert_eq!(s.receive(&lot), Ok(Verdict::Deliver));
    }
    assert_eq!(s.receive(&lot), Err(IpcError::InvalidField("batches")));
    assert_eq!(s.state(), State::Closed);
}

#[test]
fn given_trop_d_octets_de_texte_cumules_when_les_lots_s_enchainent_then_la_session_est_fermee_sur_bytes() {
    let mut s = session_sous_titres();
    let grosse = "a".repeat(MAX_CUE_TEXT_BYTES);
    let lot = Message::SubtitleCues { last: false, cues: vec![cue(0, 1, &grosse); 7] };
    let mut octets = 0;
    let erreur = loop {
        match s.receive(&lot) {
            Ok(_) => octets += 7 * MAX_CUE_TEXT_BYTES,
            Err(e) => break e,
        }
        assert!(octets <= MAX_SUBTITLE_BYTES, "la session aurait dû refuser avant");
    };
    assert_eq!(erreur, IpcError::InvalidField("bytes"));
}

#[test]
fn given_trop_de_fragments_cumules_when_les_lots_s_enchainent_then_la_session_est_fermee_sur_spans() {
    let mut s = session_sous_titres();
    let fragments = SubtitleCue {
        alignment: 0,
        truncated: false,
        start_ms: 0,
        end_ms: 1,
        lines: vec![SubtitleLine { spans: vec![SubtitleSpan::plain("a"); MAX_CUE_SPANS] }],
    };
    let lot = Message::SubtitleCues { last: false, cues: vec![fragments; 100] };
    let mut recus = 0;
    let erreur = loop {
        match s.receive(&lot) {
            Ok(_) => recus += 100 * MAX_CUE_SPANS,
            Err(e) => break e,
        }
        assert!(recus <= MAX_SUBTITLE_SPANS + 100 * MAX_CUE_SPANS, "la session aurait dû refuser avant");
    };
    assert!(matches!(erreur, IpcError::InvalidField("spans" | "cues")), "{erreur:?}");
}

#[test]
fn given_un_fragment_saut_de_ligne_seul_when_revalide_then_il_n_est_pas_un_texte() {
    let blanc = SubtitleCue {
        alignment: 0,
        truncated: false,
        start_ms: 0,
        end_ms: 1_000,
        lines: vec![
            SubtitleLine { spans: vec![SubtitleSpan::plain("\n")] },
            SubtitleLine { spans: vec![SubtitleSpan::plain("  \u{200B} ")] },
        ],
    };
    assert!(revalidate_cues(vec![blanc]).is_empty());
    // Une espace entre deux fragments stylés d'une ligne qui a du texte reste : « gras italique » ne perd pas son espace.
    let mixte = SubtitleCue {
        alignment: 0,
        truncated: false,
        start_ms: 0,
        end_ms: 1_000,
        lines: vec![SubtitleLine {
            spans: vec![SubtitleSpan::plain("a"), SubtitleSpan::plain(" "), SubtitleSpan::plain("b")],
        }],
    };
    assert_eq!(texte_de(&revalidate_cues(vec![mixte])[0]), "a b");
}

/// Point 3 : les sauts de ligne sont normalisés avant la borne de 10 lignes, donc aucun texte n'est perdu.
#[test]
fn given_un_fragment_a_plus_de_dix_sauts_de_ligne_when_revalide_then_le_texte_n_est_pas_tronque_au_dixieme() {
    let mots: Vec<String> = (0..15).map(|i| format!("m{i}")).collect();
    let c = SubtitleCue {
        alignment: 0,
        truncated: false,
        start_ms: 0,
        end_ms: 1_000,
        lines: vec![SubtitleLine { spans: vec![SubtitleSpan::plain(&mots.join("\n"))] }],
    };
    let sortie = revalidate_cues(vec![c]);
    assert_eq!(texte_de(&sortie[0]), mots.join(" "));
}

#[test]
fn given_des_cues_desordonnees_when_revalidees_then_elles_sont_triees_par_debut_puis_fin() {
    let sortie = revalidate_cues(vec![
        cue(5_000, 6_000, "c"),
        cue(1_000, 3_000, "b"),
        cue(1_000, 2_000, "a"),
        cue(9_000, 9_500, "d"),
    ]);
    let ordre: Vec<String> = sortie.iter().map(texte_de).collect();
    assert_eq!(ordre, ["a", "b", "c", "d"]);
}

/// Point 4 : un fils qui superpose des milliers de cues ne fait pas travailler le rendu pour rien.
#[test]
fn given_des_milliers_de_cues_simultanees_when_revalidees_then_au_plus_seize_sont_actives_en_meme_temps() {
    let cues: Vec<SubtitleCue> = (0..5_000).map(|i| cue(1_000, 2_000 + i, "ZZ")).collect();
    assert_eq!(revalidate_cues(cues).len(), MAX_SIMULTANEOUS_CUES);
    // Une fois les premières finies, la place revient.
    let mut suite: Vec<SubtitleCue> = (0..100).map(|_| cue(0, 1_000, "avant")).collect();
    suite.push(cue(1_000, 2_000, "apres"));
    let sortie = revalidate_cues(suite);
    assert_eq!(sortie.len(), MAX_SIMULTANEOUS_CUES + 1);
    assert_eq!(texte_de(sortie.last().unwrap()), "apres");
}

/// Défense en profondeur : même sans l'automate, les plafonds globaux tiennent à la revalidation.
#[test]
fn given_plus_de_cues_que_le_plafond_global_when_revalidees_sans_automate_then_le_total_est_borne() {
    let cues: Vec<SubtitleCue> = (0..(MAX_SUBTITLE_CUES as i64 + 500)).map(|i| cue(i * 10, i * 10 + 5, "ZZ")).collect();
    assert_eq!(revalidate_cues(cues).len(), MAX_SUBTITLE_CUES);
    let grosse = "é".repeat(MAX_CUE_TEXT_BYTES / 2);
    let lourdes: Vec<SubtitleCue> = (0..6_000).map(|i| cue(i * 10, i * 10 + 5, &grosse)).collect();
    let octets: usize = revalidate_cues(lourdes).iter().map(|c| texte_de(c).len()).sum();
    assert!(octets <= MAX_SUBTITLE_BYTES, "{octets}");
}
