//! Protocole version 3 (sous-lot F.1) : `Container` dans la sonde, extension de `Codec` (VP8, MPEG-2 et codecs
//! audio de base), et codes d'erreur distincts (`SystemExtensionMissing`, `UnsupportedProfile`, `DecoderFailed`).
mod commun;

use commun::*;
use utsushi_ipc::*;

fn lire(octets: &[u8]) -> Result<Option<Message>, IpcError> {
    read_message(&mut &octets[..])
}

#[test]
fn given_la_version_courante_when_on_la_lit_then_elle_est_au_moins_la_4() {
    for version in [0u16, 1, 2, 3, 4, 5, 6, 7, 8, PROTOCOL_VERSION + 1, u16::MAX] {
        let frame = trame_brute(1, &charge_hello(version, 2));
        assert_eq!(lire(&frame), Err(IpcError::UnsupportedVersion(version)), "version {version}");
    }
    let frame = trame_brute(1, &charge_hello(PROTOCOL_VERSION, 2));
    assert_eq!(lire(&frame), Ok(Some(Message::Hello { role: Role::Analyze })));
}

#[test]
fn given_chaque_conteneur_when_encode_puis_decode_then_le_conteneur_est_conserve() {
    for &container in Container::ALL {
        let msg = Message::Probe(ProbeInfo { container, ..exemple_sonde() });
        let bytes = trame(&msg);
        assert_eq!(lire(&bytes), Ok(Some(msg)), "{container:?}");
    }
}

#[test]
fn given_un_conteneur_inconnu_sur_le_fil_when_la_sonde_est_lue_then_refuse() {
    let mut charge = vec![255u8]; // container inconnu
    charge.extend_from_slice(&10_000u64.to_le_bytes());
    charge.extend_from_slice(&[0, 0, 0]); // pas de video, 0 piste, 0 chapitre
    assert_eq!(lire(&trame_brute(3, &charge)), Err(IpcError::InvalidField("container")));
}

#[test]
fn given_chaque_codec_etendu_when_encode_puis_decode_then_le_codec_est_conserve() {
    for codec in [
        Codec::Vp8,
        Codec::Mpeg2,
        Codec::Aac,
        Codec::Flac,
        Codec::Vorbis,
        Codec::Opus,
        Codec::Mp3,
        Codec::Pcm,
        Codec::Alac,
        Codec::Ac3,
        Codec::Eac3,
    ] {
        let msg = Message::Probe(ProbeInfo { video: Some(VideoInfo { codec, ..exemple_video() }), ..exemple_sonde() });
        assert_eq!(lire(&trame(&msg)), Ok(Some(msg)), "{codec:?}");
    }
}

#[test]
fn given_les_nouveaux_codes_d_erreur_when_encodes_puis_decodes_then_distincts_et_valides() {
    let codes = [ErrorCode::SystemExtensionMissing, ErrorCode::UnsupportedProfile, ErrorCode::DecoderFailed];
    for code in codes {
        let msg = Message::Error { code };
        assert_eq!(lire(&trame(&msg)), Ok(Some(msg)), "{code:?}");
    }
    assert_eq!(lire(&trame_brute(8, &[99])), Err(IpcError::InvalidField("code")));
}
