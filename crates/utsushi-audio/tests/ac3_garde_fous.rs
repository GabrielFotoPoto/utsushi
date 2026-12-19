//! Tests des garde-fous du lot AC-3 (revue T2) : décodeur factice (évènements non audio, canaux changeants, 5 et
//! 7 canaux) et session sur fichiers synthétiques modifiés. Données fictives `ZZ-TEST-lotac3-*`.
use std::collections::VecDeque;
use std::fs::{self, File};
use std::path::PathBuf;

use oxideav_core::{AudioFrame, CodecId, CodecParameters, Decoder, Error, Frame, Packet};
use utsushi_audio::AudioDecoderSession;
use utsushi_audio::ac3::{Ac3Decoder, Ac3Error, MAX_OUTPUTS_PER_PACKET};
use utsushi_ipc::ErrorCode;

struct Fake {
    id: CodecId,
    script: fn() -> Vec<Frame>,
    queue: VecDeque<Frame>,
}

impl Decoder for Fake {
    fn codec_id(&self) -> &CodecId {
        &self.id
    }
    fn send_packet(&mut self, _packet: &Packet) -> oxideav_core::Result<()> {
        self.queue = (self.script)().into();
        Ok(())
    }
    fn receive_frame(&mut self) -> oxideav_core::Result<Frame> {
        self.queue.pop_front().ok_or(Error::NeedMore)
    }
    fn flush(&mut self) -> oxideav_core::Result<()> {
        Ok(())
    }
}

fn fake(script: fn() -> Vec<Frame>) -> Ac3Decoder {
    Ac3Decoder::from_decoder(Box::new(Fake { id: CodecId::new("eac3"), script, queue: VecDeque::new() }), 48_000)
}

fn audio(channels: usize) -> Frame {
    Frame::Audio(AudioFrame { samples: 256, pts: None, data: vec![vec![0u8; 256 * channels * 4]] })
}

/// Paquet minimal avec en-tête E-AC-3 à 48 kHz.
fn header_packet() -> Vec<u8> {
    let mut p = vec![0u8; 64];
    p[0] = 0x0B;
    p[1] = 0x77;
    p[5] = 0x80;
    p
}

/// GIVEN un décodeur qui n'émet que des évènements non audio WHEN un paquet est décodé THEN la boucle s'arrête à
/// `MAX_OUTPUTS_PER_PACKET` avec `LimitExceeded`.
#[test]
fn given_decoder_flooding_non_audio_events_when_decoding_then_loop_is_bounded() {
    let mut dec = fake(|| {
        (0..MAX_OUTPUTS_PER_PACKET * 4)
            .map(|_| Frame::StreamParams(Box::new(CodecParameters::audio(CodecId::new("eac3")))))
            .collect()
    });
    let mut out = Vec::new();
    assert_eq!(dec.decode_packet(&header_packet(), &mut out), Err(Ac3Error::Fatal(ErrorCode::LimitExceeded)));
    assert!(out.is_empty());
}

/// GIVEN un décodeur qui passe de 6 à 2 canaux WHEN le paquet suivant est décodé THEN `StreamChanged`.
#[test]
fn given_channel_count_change_when_decoding_then_stream_changed() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let mut dec = fake(|| vec![audio(if CALLS.fetch_add(1, Ordering::SeqCst) == 0 { 6 } else { 2 })]);
    let mut out = Vec::new();
    dec.decode_packet(&header_packet(), &mut out).expect("premier paquet");
    assert_eq!(dec.channels(), Some(6));
    assert_eq!(dec.decode_packet(&header_packet(), &mut out), Err(Ac3Error::StreamChanged));
}

/// GIVEN un décodeur qui sort 5 ou 7 canaux WHEN la première trame est décodée THEN `UnsupportedAudio`.
#[test]
fn given_five_or_seven_decoded_channels_when_decoding_then_unsupported_audio() {
    let mut five = fake(|| vec![audio(5)]);
    let mut seven = fake(|| vec![audio(7)]);
    let mut out = Vec::new();
    assert_eq!(five.decode_packet(&header_packet(), &mut out), Err(Ac3Error::Fatal(ErrorCode::UnsupportedAudio)));
    assert_eq!(seven.decode_packet(&header_packet(), &mut out), Err(Ac3Error::Fatal(ErrorCode::UnsupportedAudio)));
}

/// GIVEN un décodeur qui sort 8 canaux WHEN il est décodé THEN 8 canaux négociés, ordre WAVE.
#[test]
fn given_eight_decoded_channels_when_decoding_then_wave_order() {
    let mut dec = fake(|| {
        let mut bytes = Vec::new();
        for _ in 0..256 {
            for v in [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0] {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
        vec![Frame::Audio(AudioFrame { samples: 256, pts: None, data: vec![bytes] })]
    });
    let mut out = Vec::new();
    dec.decode_packet(&header_packet(), &mut out).expect("décodage");
    assert_eq!(dec.channels(), Some(8));
    assert_eq!(&out[..8], &[1.0, 3.0, 2.0, 6.0, 7.0, 8.0, 4.0, 5.0]);
}

fn fixture() -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ZZ-TEST-lotac3-eac3-51.mkv");
    fs::read(path).expect("lecture de la fixture")
}

/// Ouvre une copie temporaire de la fixture modifiée par `patch`.
fn open_patched(name: &str, patch: impl FnOnce(&mut Vec<u8>)) -> (Result<AudioDecoderSession, ErrorCode>, PathBuf) {
    let mut bytes = fixture();
    patch(&mut bytes);
    let path = std::env::temp_dir().join(format!("ZZ-TEST-lotac3-{name}-{}.mkv", std::process::id()));
    fs::write(&path, &bytes).expect("écriture");
    (AudioDecoderSession::open(File::open(&path).expect("ouverture"), 0), path)
}

fn set_declared_channels(bytes: &mut [u8], count: u8) {
    // Élément `Channels` (0x9F) de la piste, valeur sur un octet : 6 dans la fixture.
    let at = bytes.windows(3).take(800).position(|w| w == [0x9F, 0x81, 0x06]).expect("élément Channels");
    bytes[at + 2] = count;
}

/// GIVEN un E-AC-3 déclaré 8, 5 ou 7 canaux par le conteneur mais décodé sur 6 WHEN la session s'ouvre THEN elle
/// suit le chemin 5.1 (6 canaux), sans erreur.
#[test]
fn given_container_declaring_other_channel_counts_but_six_decoded_when_opening_then_session_uses_six() {
    for declared in [8u8, 5, 7] {
        let (result, path) = open_patched(&format!("declare{declared}"), |b| set_declared_channels(b, declared));
        let mut session = result.unwrap_or_else(|e| panic!("déclaré {declared} : {e:?}"));
        assert_eq!(session.channels(), 6, "déclaré {declared}");
        let mut block = Vec::new();
        assert!(session.next_block(&mut block).expect("bloc").is_some());
        assert_eq!(block.len() % 6, 0);
        drop(session);
        let _ = fs::remove_file(path);
    }
}

/// GIVEN une trame dont le fscod est réécrit en cours de flux WHEN la session lit THEN `CorruptMedia` dès cette
/// trame (aucune tolérance de 8 paquets), après des blocs valides.
#[test]
fn given_sample_rate_change_mid_stream_when_reading_session_then_corrupt_media_immediately() {
    let (result, path) = open_patched("fscod", |bytes| {
        let mut seen = 0;
        for at in 700..bytes.len() - 8 {
            // En-tête E-AC-3 plausible : syncword, bsid 16, fscod 48 kHz.
            if bytes[at] == 0x0B && bytes[at + 1] == 0x77 && bytes[at + 5] >> 3 == 16 && bytes[at + 4] >> 6 == 0 {
                seen += 1;
                if seen == 6 {
                    bytes[at + 4] |= 0x40; // 44,1 kHz
                    return;
                }
            }
        }
        panic!("trame à modifier introuvable");
    });
    let mut session = result.expect("ouverture");
    let mut block = Vec::new();
    let mut good = 0;
    let err = loop {
        match session.next_block(&mut block) {
            Ok(Some(_)) => good += 1,
            Ok(None) => panic!("la fin du flux ne doit pas masquer le changement de fréquence"),
            Err(e) => break e,
        }
    };
    drop(session);
    let _ = fs::remove_file(path);
    assert_eq!(err, ErrorCode::CorruptMedia);
    assert!(good > 0, "des blocs valides précèdent l'erreur");
}
