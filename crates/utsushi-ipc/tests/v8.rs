//! Protocole version 8 : ajout de `Codec::Pgs` pour les sous-titres PGS (`S_HDMV/PGS`).
mod commun;

use commun::*;
use utsushi_ipc::*;

fn lire(octets: &[u8]) -> Result<Option<Message>, IpcError> {
    read_message(&mut &octets[..])
}

#[test]
fn given_la_version_courante_when_on_la_lit_then_c_est_la_8() {
    assert_eq!(PROTOCOL_VERSION, 8);
}

#[test]
fn given_un_hello_v7_when_lu_par_le_pair_v8_then_unsupported_version() {
    let frame = trame_brute(1, &charge_hello(7, 2));
    assert_eq!(lire(&frame), Err(IpcError::UnsupportedVersion(7)));
    let frame = trame_brute(1, &charge_hello(8, 2));
    assert_eq!(lire(&frame), Ok(Some(Message::Hello { role: Role::Analyze })));
}

#[test]
fn given_une_piste_pgs_when_encodee_puis_decodee_then_codec_pgs_conserve() {
    let mut sonde = exemple_sonde();
    sonde.tracks.push(TrackInfo {
        kind: TrackKind::Subtitle,
        language: Some(*b"fra"),
        title: Title::default(),
        codec: Codec::Pgs,
        channels: 0,
        sample_rate: 0,
        default: false,
        track_id: 3,
        forced: false,
        hearing_impaired: false,
    });
    let msg = Message::Probe(sonde);
    let bytes = trame(&msg);
    assert_eq!(lire(&bytes), Ok(Some(msg)));
}
