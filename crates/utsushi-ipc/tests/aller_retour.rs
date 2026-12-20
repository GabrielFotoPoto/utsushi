//! Allers-retours et forme des trames (sous-lot 1.2, C14 : aucun chemin dans les trames).
mod commun;

use commun::*;
use utsushi_ipc::limits::*;
use utsushi_ipc::*;

#[test]
fn given_chaque_message_when_encode_puis_decode_then_identique() {
    for msg in tous_les_exemples() {
        let frame = trame(&msg);
        let decoded = decode_frame(&frame[4..]).unwrap();
        assert_eq!(decoded, msg, "{:?}", msg.kind());
    }
}

#[test]
fn given_plusieurs_messages_when_lus_dans_un_flux_then_ordre_conserve_et_fin_de_flux_propre() {
    let mut flux = Vec::new();
    for msg in tous_les_exemples() {
        write_message(&mut flux, &msg).unwrap();
    }
    let mut lecteur = &flux[..];
    for attendu in tous_les_exemples() {
        assert_eq!(read_message(&mut lecteur).unwrap(), Some(attendu));
    }
    assert_eq!(read_message(&mut lecteur).unwrap(), None);
}

#[test]
fn given_write_message_when_ecrit_then_retourne_la_taille_de_la_trame() {
    for msg in tous_les_exemples() {
        let mut flux = Vec::new();
        let n = write_message(&mut flux, &msg).unwrap();
        assert_eq!(n, flux.len());
    }
}

#[test]
fn given_un_frame_ready_when_encode_then_trame_de_29_octets() {
    // S2 : 25 octets ; le champ `epoch` (menace 13) en ajoute 4.
    let frame = trame(&exemple(Kind::FrameReady));
    assert_eq!(frame.len(), 29);
    assert_eq!(trame(&exemple(Kind::FrameRelease)).len(), 21);
    assert_eq!(trame(&exemple(Kind::Eos)).len(), 9);
}

#[test]
fn given_le_plus_gros_pool_possible_when_encode_then_la_trame_tient_dans_la_borne() {
    let pool = PoolInit {
        handles: (1..=MAX_POOL_SLOTS as u64).collect(),
        fence: 100,
        decoder: "x".repeat(MAX_DECODER_NAME),
        ..exemple_pool()
    };
    let frame = trame(&Message::PoolInit(pool.clone()));
    assert_eq!(frame.len() - 4, 231);
    assert!(frame.len() - 4 <= MAX_CONTROL_FRAME_LEN);
    assert_eq!(decode_frame(&frame[4..]).unwrap(), Message::PoolInit(pool));
}

#[test]
fn given_un_message_encode_when_le_tampon_a_deja_du_contenu_then_la_trame_est_ajoutee() {
    let mut out = vec![0xAA, 0xBB];
    encode_frame(&exemple(Kind::Eos), &mut out).unwrap();
    assert_eq!(&out[..2], &[0xAA, 0xBB]);
    assert_eq!(out.len(), 2 + 9);
}

// C14 : aucun message ne porte de chemin. Le seul texte du contrat est le nom du décodeur,
// borné et limité à un alphabet sans séparateur de chemin.

#[test]
fn given_un_nom_de_decodeur_avec_separateur_de_chemin_when_encode_then_refuse() {
    for nom in ["C:\\Users\\ZZ-TEST\\a.mp4", "/home/zz-test/a.mp4", "a/b", "a\\b", "lecteur:x", "\\\\hote\\partage"] {
        let msg = Message::PoolInit(PoolInit { decoder: nom.to_string(), ..exemple_pool() });
        let mut out = Vec::new();
        assert_eq!(encode_frame(&msg, &mut out), Err(IpcError::InvalidField("decoder")), "{nom}");
        assert!(out.is_empty(), "le tampon reste inchangé après un refus");
    }
}

#[test]
fn given_un_nom_de_decodeur_avec_separateur_dans_une_trame_forgee_when_decode_then_refuse() {
    for nom in [&b"C:\\x"[..], &b"a/b"[..], &b"a\\b"[..], &b"a:b"[..]] {
        let mut frame = trame(&exemple(Kind::PoolInit));
        let fin = frame.len() - "MFT ZZ-TEST".len() - 1;
        frame.truncate(fin);
        frame.push(nom.len() as u8);
        frame.extend_from_slice(nom);
        let len = (frame.len() - 4) as u32;
        frame[..4].copy_from_slice(&len.to_le_bytes());
        assert_eq!(decode_frame(&frame[4..]), Err(IpcError::InvalidField("decoder")));
    }
}

#[test]
fn given_le_message_error_when_encode_then_il_ne_porte_qu_un_code() {
    let frame = trame(&Message::Error { code: ErrorCode::OpenFailed });
    assert_eq!(frame.len(), 6, "longueur + étiquette + un octet de code, aucun texte libre");
}

#[test]
fn given_la_poignee_de_main_when_encode_then_elle_porte_la_version_courante() {
    let frame = trame(&exemple(Kind::Hello));
    assert_eq!(&frame[5..9], b"UTSU");
    assert_eq!(u16::from_le_bytes([frame[9], frame[10]]), PROTOCOL_VERSION);
}

#[test]
fn given_chaque_message_when_encode_then_la_taille_de_trame_est_celle_du_document_ipc() {
    // docs/IPC.md, tableau des messages.
    let attendues = [
        (Kind::Hello, 12),
        (Kind::Open, 25),
        (Kind::Seek, 18),
        (Kind::Step, 9),
        (Kind::Rate, 11),
        (Kind::Stats, 9),
        (Kind::StatsReply, 17),
        (Kind::SelectAudioTrack, 13),
        (Kind::OpenAudio, 29),
        (Kind::AudioTrackReply, 19),
        (Kind::AudioBlockReady, 25),
        (Kind::AudioBlockRelease, 17),
        (Kind::FrameReady, 29),
        (Kind::FrameRelease, 21),
        (Kind::Eos, 9),
        (Kind::Error, 6),
    ];
    for (kind, taille) in attendues {
        assert_eq!(trame(&exemple(kind)).len(), taille, "{kind:?}");
    }
    let mini = PoolInit { handles: vec![1], fence: 2, decoder: "x".into(), ..exemple_pool() };
    assert_eq!(trame(&Message::PoolInit(mini)).len(), 52);
}

#[test]
fn given_la_plus_grosse_sonde_possible_when_encode_then_la_trame_tient_dans_la_borne_et_revient_identique() {
    let sonde = sonde_pleine();
    let frame = trame(&Message::Probe(sonde.clone()));
    let attendu = 1 + 1 + 8 + 1 + 15 + 1 + 64 * (1 + 3 + 1 + 64 + 1 + 1 + 4 + 1 + 4 + 1 + 1) + 1 + 128 * (8 + 1 + 64);
    assert_eq!(frame.len() - 4, attendu);
    assert!(attendu > MAX_CONTROL_FRAME_LEN && attendu <= MAX_FRAME_LEN);
    assert_eq!(decode_frame(&frame[4..]).unwrap(), Message::Probe(sonde.clone()));
    // Par le flux : la trame longue est lue en entier, le message suivant aussi.
    let mut flux = frame;
    flux.extend(trame(&exemple(Kind::Eos)));
    let mut lecteur = &flux[..];
    assert_eq!(read_message(&mut lecteur).unwrap(), Some(Message::Probe(sonde)));
    assert_eq!(read_message(&mut lecteur).unwrap(), Some(exemple(Kind::Eos)));
}
