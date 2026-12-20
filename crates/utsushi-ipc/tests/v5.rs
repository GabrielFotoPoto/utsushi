//! Protocole version 5 (correctif H.264 10 bits) : les codes d'erreur `UnsupportedBitDepth` (14) et
//! `UnsupportedChroma` (15) n'existent qu'en v5. Un pair v4 doit être refusé dès la poignée de main
//! (« composant incompatible »), jamais accepté puis déstabilisé par un code inconnu.
mod commun;

use commun::*;
use utsushi_ipc::*;

fn lire(octets: &[u8]) -> Result<Option<Message>, IpcError> {
    read_message(&mut &octets[..])
}

/// Décodeur de l'ancien pair (v4) : version exacte 4 et codes d'erreur jusqu'à 13 seulement.
fn ancien_pair_v4_accepte(frame: &[u8]) -> bool {
    match frame.get(4) {
        Some(1) => u16::from_le_bytes([frame[9], frame[10]]) == 4,
        _ => false,
    }
}

#[test]
fn given_la_version_courante_when_on_la_lit_then_elle_est_au_moins_la_5() {
    // Les codes 14 et 15 existent depuis la v5 ; la version courante est la 6 (P.2b).
    const { assert!(PROTOCOL_VERSION >= 5) };
}

#[test]
fn given_un_hello_v4_when_lu_par_le_nouveau_pair_then_unsupported_version() {
    for role in [1u8, 2, 3, 4] {
        let frame = trame_brute(1, &charge_hello(4, role));
        assert_eq!(lire(&frame), Err(IpcError::UnsupportedVersion(4)), "rôle {role}");
    }
    let frame = trame_brute(1, &charge_hello(PROTOCOL_VERSION, 2));
    assert_eq!(lire(&frame), Ok(Some(Message::Hello { role: Role::Analyze })));
}

#[test]
fn given_un_ancien_pair_v4_when_il_recoit_le_hello_v5_then_il_le_refuse_avant_tout_code_14_ou_15() {
    let mut hello = Vec::new();
    write_message(&mut hello, &Message::Hello { role: Role::Decode }).unwrap();
    assert!(!ancien_pair_v4_accepte(&hello), "un pair v4 doit refuser le Hello v5");
}

#[test]
fn given_les_codes_14_et_15_when_aller_retour_then_conserves() {
    for code in [ErrorCode::UnsupportedBitDepth, ErrorCode::UnsupportedChroma] {
        let mut buf = Vec::new();
        write_message(&mut buf, &Message::Error { code }).unwrap();
        assert_eq!(lire(&buf), Ok(Some(Message::Error { code })));
    }
}
