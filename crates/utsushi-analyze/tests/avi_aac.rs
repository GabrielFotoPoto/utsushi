//! Sonde d'un AVI au son AAC : piste annoncée, image lue même si la configuration du son est abîmée.

use std::io::Cursor;

use utsushi_analyze::probe;
use utsushi_ipc::{Codec, ProbeInfo, TrackKind};

const ADTS_AVI: &[u8] = include_bytes!("../../utsushi-audio/tests/fixtures/ZZ-TEST-aac-avi-adts.avi");

fn probe_with_audio_tag(tag: u16) -> ProbeInfo {
    let mut data = ADTS_AVI.to_vec();
    // `strf` audio : le seul dont l'étiquette vaut 0x1610, juste après son en-tête de chunk.
    let strf =
        data.windows(4).enumerate().find(|(i, w)| *w == b"strf" && data[i + 8..i + 10] == [0x10, 0x16]).unwrap().0;
    data[strf + 8..strf + 10].copy_from_slice(&tag.to_le_bytes());
    probe(Cursor::new(data)).expect("sonde AVI")
}

#[test]
fn given_avi_aac_tags_when_probed_then_aac_track_and_video() {
    for tag in [0x00FF, 0x1600, 0x1610] {
        let info = probe_with_audio_tag(tag);
        assert_eq!(info.video.as_ref().map(|v| v.codec), Some(Codec::H264), "image, étiquette {tag:#x}");
        let audio = info.tracks.iter().find(|t| t.kind == TrackKind::Audio).unwrap();
        assert_eq!((audio.codec, audio.channels, audio.sample_rate), (Codec::Aac, 2, 48_000), "étiquette {tag:#x}");
    }
}
