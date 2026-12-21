//! T.2a : de l'analyseur SRT au principal. Les cues que produit `parse_srt` traversent le contrat IPC v8 (trames, session
//! de sous-titres) et la revalidation du principal sans rien perdre ; un fichier piégé reste borné de bout en bout.
//! Données fictives `ZZ-TEST-*`.

use utsushi_analyze::subtitles::transport::cue_messages;
use utsushi_analyze::{Cue, parse_srt};
use utsushi_ipc::limits::*;
use utsushi_ipc::subtitle::revalidate_cues;
use utsushi_ipc::{
    IpcError, Message, Peer, Role, Session, SubtitleCue, SubtitleLine, SubtitleSpan, read_message, write_message,
};

/// Fait passer les messages par le fil et par l'automate du principal, puis revalide.
fn cote_principal(messages: &[Message]) -> Result<Vec<SubtitleCue>, IpcError> {
    let mut session = Session::new(Peer::Subtitles);
    session.send(&Message::Hello { role: Role::Main })?;
    session.receive(&Message::Hello { role: Role::Analyze })?;
    session.send(&Message::Open { epoch: 1, file_handle: 0x1A4, start_us: 0 })?;
    let mut recues = Vec::new();
    for message in messages {
        let mut fil = Vec::new();
        write_message(&mut fil, message)?;
        let lu = read_message(&mut &fil[..])?.expect("un message");
        session.receive(&lu)?;
        if let Message::SubtitleCues { cues, .. } = lu {
            recues.extend(cues);
        }
    }
    Ok(revalidate_cues(recues))
}

fn texte(cue: &SubtitleCue) -> String {
    cue.lines.iter().map(|l| l.spans.iter().map(|s| s.text.as_str()).collect::<String>()).collect::<Vec<_>>().join("\n")
}

/// 6.1 GIVEN `ZZ-TEST-film.fr.srt` de 3 cues WHEN l'analyseur les envoie THEN le principal reçoit 3 cues identiques, en texte brut.
#[test]
fn given_un_srt_de_trois_cues_when_il_traverse_le_contrat_then_le_principal_recoit_les_trois_cues() {
    let srt = "1\n00:00:01,000 --> 00:00:02,500\n<b>ZZ-TEST</b> un\n\n2\n00:00:03,000 --> 00:00:04,000\ndeux\nlignes\n\n3\n00:00:05,000 --> 00:00:06,000\n<i>trois</i>\n";
    let cues = parse_srt(srt.as_bytes()).expect("SRT valide");
    assert_eq!(cues.len(), 3);
    let recues = cote_principal(&cue_messages(&cues)).expect("session valide");
    assert_eq!(recues.len(), 3);
    for (attendue, recue) in cues.iter().zip(&recues) {
        assert_eq!((recue.start_ms, recue.end_ms), (attendue.start_ms as i64, attendue.end_ms as i64));
        assert_eq!(texte(recue), attendue.plain_text());
    }
    assert!(recues[0].lines[0].spans.iter().any(|s| s.bold && s.text == "ZZ-TEST"));
    assert!(recues[2].lines[0].spans.iter().any(|s| s.italic));
}

/// Un SRT de 50 000 cues (la borne de l'analyseur) tient dans le total de la session, sans en perdre une.
#[test]
fn given_le_maximum_de_cues_when_elles_traversent_le_contrat_then_aucune_n_est_perdue() {
    let heure =
        |ms: usize| format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1_000 % 60, ms % 1_000);
    let mut srt = String::new();
    for i in 0..MAX_SUBTITLE_CUES {
        srt.push_str(&format!(
            "{}
{} --> {}
ZZ

",
            i + 1,
            heure(i * 100),
            heure(i * 100 + 50)
        ));
    }
    let cues = parse_srt(srt.as_bytes()).expect("SRT valide");
    assert_eq!(cues.len(), MAX_SUBTITLE_CUES);
    let messages = cue_messages(&cues);
    assert!(messages.iter().all(|m| matches!(m, Message::SubtitleCues { .. })));
    let recues = cote_principal(&messages).expect("session valide");
    assert_eq!(recues.len(), MAX_SUBTITLE_CUES);
}

/// Une cue à plus de fragments que le contrat n'en permet est fusionnée côté fils : le lot reste valide et le texte entier.
#[test]
fn given_une_cue_a_des_centaines_de_balises_when_empaquetee_then_le_texte_est_entier_et_les_bornes_tenues() {
    let corps: String =
        (0..300).map(|i| if i % 2 == 0 { format!("<b>a{i}</b>") } else { format!("<i>b{i}</i>") }).collect();
    let srt = format!("1\n00:00:01,000 --> 00:00:02,000\n{corps}\n");
    let cues = parse_srt(srt.as_bytes()).expect("SRT valide");
    let attendu = cues[0].plain_text();
    let recues = cote_principal(&cue_messages(&cues)).expect("session valide");
    assert_eq!(recues.len(), 1);
    assert!(recues[0].lines.iter().map(|l| l.spans.len()).sum::<usize>() <= MAX_CUE_SPANS);
    assert_eq!(texte(&recues[0]), attendu);
}

#[test]
fn given_un_srt_sans_cue_utile_when_empaquete_then_un_lot_vide_termine_la_session() {
    let messages = cue_messages(&[]);
    assert_eq!(messages, vec![Message::SubtitleCues { last: true, cues: vec![] }]);
    assert!(cote_principal(&messages).expect("session valide").is_empty());
}

/// Hostile : même un fils qui ne passe pas par `cue_messages` ne peut rien imposer au principal (menace 2).
#[test]
fn given_des_cues_forgees_a_la_main_when_elles_arrivent_au_principal_then_elles_sont_revalidees() {
    let forgee = SubtitleCue {
        alignment: 0,
        truncated: false,
        start_ms: 0,
        end_ms: 1_000,
        lines: vec![SubtitleLine { spans: vec![SubtitleSpan::plain("ZZ-TEST \u{202E}piege\u{0007}\u{200F}")] }],
    };
    let recues = cote_principal(&[Message::SubtitleCues { last: true, cues: vec![forgee] }]).expect("session valide");
    assert_eq!(texte(&recues[0]), "ZZ-TEST piege\u{200F}");
}

#[test]
fn given_un_cue_de_l_analyseur_when_convertie_then_le_minutage_est_signe_et_borne_par_le_contrat() {
    let cue = Cue { start_ms: 1_000, end_ms: 2_000, lines: vec![], alignment: None };
    let [Message::SubtitleCues { cues, .. }] = &cue_messages(&[cue])[..] else { panic!("un seul lot") };
    assert_eq!((cues[0].start_ms, cues[0].end_ms), (1_000, 2_000));
}
