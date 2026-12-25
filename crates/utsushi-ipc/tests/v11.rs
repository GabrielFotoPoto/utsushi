//! IPC v11 : les trois plafonds d'une piste de sous-titres intégrée (événements, balises, éléments) ont chacun leur code.

use utsushi_ipc::{ErrorCode, IpcError, Message, PROTOCOL_VERSION, Role, decode_frame, encode_frame};

#[test]
fn given_the_new_cap_codes_when_encoded_then_they_round_trip_and_an_unknown_code_is_refused() {
    const { assert!(PROTOCOL_VERSION >= 11) };
    for (wire, code) in
        [(18, ErrorCode::SubtitleEventLimit), (19, ErrorCode::SubtitleTagLimit), (20, ErrorCode::SubtitleElementLimit)]
    {
        let message = Message::Error { code };
        let mut frame = Vec::new();
        encode_frame(&message, &mut frame).unwrap();
        assert_eq!(frame.last(), Some(&wire));
        assert_eq!(decode_frame(&frame[4..]), Ok(message));
    }
    let mut frame = Vec::new();
    encode_frame(&Message::Error { code: ErrorCode::SubtitleElementLimit }, &mut frame).unwrap();
    *frame.last_mut().unwrap() = 21;
    assert_eq!(decode_frame(&frame[4..]), Err(IpcError::InvalidField("code")));
}

#[test]
fn given_a_version_10_hello_when_decoded_then_it_is_refused() {
    let mut frame = vec![1];
    frame.extend_from_slice(b"UTSU");
    frame.extend_from_slice(&10u16.to_le_bytes());
    frame.push(Role::Analyze as u8);
    assert_eq!(decode_frame(&frame), Err(IpcError::UnsupportedVersion(10)));
}
