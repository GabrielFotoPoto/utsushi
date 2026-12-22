//! Démultiplexeur AVI H.264 et lecture de MP4 par paquets (sous-lot M.5 de `docs/LOT-MACOS.md`). Données fictives.

use std::io::Cursor;

use utsushi_analyze::corpus::{Rng, mutate, reference_avi_file};
use utsushi_analyze::corpus_avi::{
    AviIndex, PPS, SynthAviSpec, annexb, build_synth_avi, synth_frames, synth_slice, synth_slice_with, synth_sps,
    synth_sps_with,
};
use utsushi_analyze::corpus_mov::{SynthMovSpec, build_elst, build_hdlr, build_mdhd, build_synth_mov, mov_box};
use utsushi_analyze::demux::avi::AviDemuxer;
use utsushi_analyze::demux::{DemuxError, DemuxPacket};
use utsushi_analyze::limits::MAX_VIDEO_PACKET_BYTES;
use utsushi_analyze::{DemuxError as MovError, DemuxStreamConfig, MovDemuxer, serve_demux_stream};
use utsushi_ipc::h264::avcc_sps_formats;
use utsushi_ipc::packet::{PacketMessage, read_packet_message, write_packet_message};
use utsushi_ipc::{Codec, Message, Role, read_message, write_message};

fn open(spec: &SynthAviSpec) -> Result<AviDemuxer<Cursor<Vec<u8>>>, DemuxError> {
    AviDemuxer::open(Cursor::new(build_synth_avi(spec)))
}

fn packets(demuxer: &mut AviDemuxer<Cursor<Vec<u8>>>) -> Vec<DemuxPacket> {
    std::iter::from_fn(|| demuxer.next_packet().expect("paquet")).collect()
}

fn times_ms(packets: &[DemuxPacket]) -> Vec<i64> {
    packets.iter().map(|packet| packet.pts_us / 1000).collect()
}

fn prefixed(nals: &[&[u8]]) -> Vec<u8> {
    nals.iter().flat_map(|nal| [&(nal.len() as u32).to_be_bytes(), *nal].concat()).collect()
}

#[test]
fn chaque_forme_d_index_donne_les_memes_images() {
    let reference = packets(&mut open(&SynthAviSpec::default()).expect("AVI de référence"));
    assert_eq!(times_ms(&reference), (0..12).map(|n| n * 40).collect::<Vec<_>>());
    assert_eq!(reference.iter().filter(|packet| packet.is_keyframe).count(), 2);
    assert_eq!(reference[0].data, prefixed(&[&synth_sps(), &PPS, &synth_slice(true, true, 0)]));
    assert_eq!(reference[1].data, prefixed(&[&synth_slice(false, true, 2)]));

    for index in [
        AviIndex::FromMovi,
        AviIndex::FromFile,
        AviIndex::Wrong,
        AviIndex::Partial(4),
        AviIndex::OpenDml,
        AviIndex::Missing,
    ] {
        for (sound_first, records) in [(false, false), (true, false), (false, true), (true, true)] {
            for segment in [None, Some(5)] {
                let spec = SynthAviSpec { index, sound_first, records, segment, ..Default::default() };
                if segment.is_some() && index != AviIndex::OpenDml {
                    // Multi-segment OpenDML sans `indx` : refus explicite (jamais de repli `movi`).
                    assert_eq!(
                        open(&spec).err(),
                        Some(DemuxError::UnsupportedContainer),
                        "{index:?} {sound_first} {records} {segment:?}"
                    );
                } else {
                    assert_eq!(
                        packets(&mut open(&spec).expect("AVI")),
                        reference,
                        "{index:?} {sound_first} {records} {segment:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn la_piste_est_decrite_pour_le_decodeur() {
    let demuxer = open(&SynthAviSpec { height: -360, ..Default::default() }).expect("AVI");
    let config = demuxer.video_config();
    assert_eq!((config.codec, config.width, config.height, config.duration_us), (Codec::H264, 640, 360, 480_000));
    assert_eq!(config.codec_private[..6], [1, 77, 0, 30, 0xFF, 0xE1]);
    assert!(avcc_sps_formats(&config.codec_private).is_ok_and(|formats| formats.len() == 1 && formats[0].is_nv12()));
}

/// Les paramètres peuvent n'être que dans l'en-tête, en Annex B ou en `avcC` ; avec un `avcC`, les images sont déjà
/// préfixées, et une longueur de 256 à 511 octets ressemble à un code de départ.
#[test]
fn les_parametres_viennent_de_l_en_tete_ou_du_flux() {
    let long = [synth_slice(true, true, 0), vec![0x5A; 300]].concat();
    let extra = annexb(&[&synth_sps(), &PPS]);
    let spec = SynthAviSpec { extra, frames: vec![(annexb(&[&long]), true)], ..Default::default() };
    let mut from_header = open(&spec).expect("Annex B dans l'en-tête");
    let avcc = from_header.video_config().codec_private.clone();
    assert_eq!(packets(&mut from_header)[0].data, prefixed(&[&long]));

    let spec = SynthAviSpec { extra: avcc.clone(), frames: vec![(prefixed(&[&long]), true)], ..Default::default() };
    let mut native = open(&spec).expect("avcC dans l'en-tête");
    assert_eq!(native.video_config().codec_private, avcc);
    assert_eq!(packets(&mut native)[0].data, prefixed(&[&long]));

    let nowhere = SynthAviSpec { frames: vec![(annexb(&[&long]), true)], ..Default::default() };
    assert_eq!(open(&nowhere).err(), Some(DemuxError::MalformedData));
}

/// Ordre de décodage I P B B P B B : les images B s'affichent avant la référence qui les précède dans le fichier.
#[test]
fn les_images_b_retrouvent_leur_heure_d_affichage() {
    // Le compteur avance de 2 par image chez la plupart des encodeurs, de 1 chez celui de macOS.
    [2, 1].into_iter().for_each(les_images_b_sont_a_l_heure);
}

fn les_images_b_sont_a_l_heure(step: u32) {
    let orders = [0, 3, 1, 2, 6, 4, 5];
    let group = |n: usize| -> Vec<(Vec<u8>, bool)> {
        let image = |(i, order): (usize, &u32)| {
            let slice = synth_slice(i == 0, i == 0 || i % 3 == 1, step * order);
            let frame = if i == 0 { annexb(&[&synth_sps(), &PPS, &slice]) } else { annexb(&[&slice]) };
            (frame, i == 0)
        };
        orders.iter().enumerate().map(image).cycle().take(orders.len() * n).collect()
    };
    let mut demuxer = open(&SynthAviSpec { frames: group(2), ..Default::default() }).expect("AVI");
    let expected: Vec<i64> = [0, 3, 1, 2, 6, 4, 5, 7, 10, 8, 9, 13, 11, 12].iter().map(|rank| rank * 40).collect();
    assert_eq!(times_ms(&packets(&mut demuxer)), expected);

    demuxer.seek(300_000).expect("saut");
    let after = packets(&mut demuxer);
    assert_eq!(times_ms(&after), expected[7..]);
    assert!(after[0].discontinuity && !after[1].discontinuity);
}

/// Un bit faux dans le compteur d'une image ne change pas l'heure des autres.
#[test]
fn une_image_abimee_ne_decale_pas_tout_le_film() {
    let slice = |n: u32| synth_slice(n == 0, true, if n == 5 { 11 } else { 2 * n });
    let first = annexb(&[&synth_sps(), &PPS, &slice(0)]);
    let frames = (0..30).map(|n| (if n == 0 { first.clone() } else { annexb(&[&slice(n)]) }, n == 0)).collect();
    let mut demuxer = open(&SynthAviSpec { frames, ..Default::default() }).expect("AVI");
    assert_eq!(times_ms(&packets(&mut demuxer)), (0..30).map(|n| n * 40).collect::<Vec<_>>());
}

/// Le compteur d'ordre repart de 0 toutes les 32 images avec 6 bits.
#[test]
fn un_long_groupe_d_images_garde_des_heures_croissantes() {
    let mut demuxer = open(&SynthAviSpec { frames: synth_frames(200, 200), ..Default::default() }).expect("AVI");
    assert_eq!(times_ms(&packets(&mut demuxer)), (0..200).map(|n| n * 40).collect::<Vec<_>>());
}

#[test]
fn une_image_repetee_compte_dans_le_temps_sans_paquet() {
    let mut frames = synth_frames(4, 1);
    frames[2].0.clear();
    for index in [AviIndex::FromMovi, AviIndex::Missing] {
        let mut demuxer = open(&SynthAviSpec { frames: frames.clone(), index, ..Default::default() }).expect("AVI");
        assert_eq!(times_ms(&packets(&mut demuxer)), [0, 40, 120], "{index:?}");
    }
}

/// Un bloc vide, de bourrage ou effacé au milieu d'un groupe : les images suivantes gardent leur heure.
#[test]
fn un_bloc_sans_image_dans_un_groupe_ne_decale_pas_la_suite() {
    for lost in [vec![], vec![0x7F]] {
        let mut frames = synth_frames(6, 6);
        // Un codeur ne compte pas l'image répétée : le compteur d'ordre continue sans trou.
        frames.insert(2, (lost, false));
        for index in [AviIndex::FromMovi, AviIndex::Missing] {
            let mut demuxer = open(&SynthAviSpec { frames: frames.clone(), index, ..Default::default() }).expect("AVI");
            assert_eq!(times_ms(&packets(&mut demuxer)), [0, 40, 120, 160, 200, 240], "{index:?}");
        }
    }
    // Une image effacée, elle, avait son numéro : le compteur a un trou.
    let mut frames = synth_frames(6, 6);
    frames[2].0.fill(0);
    let mut demuxer = open(&SynthAviSpec { frames, ..Default::default() }).expect("AVI");
    assert_eq!(times_ms(&packets(&mut demuxer)), [0, 40, 120, 160, 200]);

    // Une longue scène fixe se lit ; une longue suite de blocs abîmés, non.
    for (junk, end) in [(vec![0x7F], Ok(None)), (vec![0x7F; 20], Err(DemuxError::MalformedData))] {
        let frames = synth_frames(1, 1).into_iter().chain(std::iter::repeat_n((junk, false), 5_000)).collect();
        let mut endless = open(&SynthAviSpec { frames, ..Default::default() }).expect("AVI");
        endless.next_packet().expect("première image");
        assert_eq!(endless.next_packet(), end);
    }
}

/// L'image répétée suit la référence P, avant les images B qui s'affichent avant P : elle ne prolonge que P.
#[test]
fn une_repetition_apres_une_reference_ne_decale_pas_ses_images_b() {
    let image = |order: u32, reference: bool| (annexb(&[&synth_slice(false, reference, 2 * order)]), false);
    let mut frames = synth_frames(1, 1);
    frames.extend([image(3, true), (vec![], false), image(1, false), image(2, false), image(4, true)]);
    let mut demuxer = open(&SynthAviSpec { frames, ..Default::default() }).expect("AVI");
    assert_eq!(times_ms(&packets(&mut demuxer)), [0, 120, 40, 80, 200]);
}

/// Groupe ouvert : une image clé qui n'est pas une IDR, suivie d'images B qui s'affichent avant elle.
#[test]
fn un_saut_dans_un_groupe_ouvert_garde_les_memes_heures() {
    let image = |order: u32, idr: bool, reference: bool, keyframe: bool| {
        let slice = synth_slice(idr, reference, 2 * order);
        let frame = if keyframe { annexb(&[&synth_sps(), &PPS, &slice]) } else { annexb(&[&slice]) };
        (frame, keyframe)
    };
    let frames = vec![
        image(0, true, true, true),
        image(3, false, true, false),
        image(1, false, false, false),
        image(2, false, false, false),
        image(6, false, true, true),
        image(4, false, false, false),
        image(5, false, false, false),
        image(7, false, true, false),
    ];
    let mut demuxer = open(&SynthAviSpec { frames, ..Default::default() }).expect("AVI");
    let whole = times_ms(&packets(&mut demuxer));
    assert_eq!(whole, [0, 120, 40, 80, 240, 160, 200, 280]);
    demuxer.seek(250_000).expect("saut");
    assert_eq!(times_ms(&packets(&mut demuxer)), whole[4..]);
    // Les images B à 160 et 200 ms dépendent du groupe précédent.
    demuxer.seek(170_000).expect("saut");
    assert_eq!(times_ms(&packets(&mut demuxer)), whole);
}

/// Un fichier hostile ne fait pas lire plus d'un paquet à la fois.
#[test]
fn une_image_demesuree_est_refusee_sans_la_lire() {
    let frames = vec![(vec![0x5A; MAX_VIDEO_PACKET_BYTES + 1], true)];
    for index in [AviIndex::FromMovi, AviIndex::Missing] {
        let spec = SynthAviSpec { frames: frames.clone(), index, ..Default::default() };
        assert_eq!(open(&spec).err(), Some(DemuxError::PacketTooLarge), "{index:?}");
    }
}

#[test]
fn un_index_sans_image_cle_est_ignore() {
    let frames = synth_frames(12, 6).into_iter().map(|(frame, _)| (frame, false)).collect::<Vec<_>>();
    for index in [AviIndex::FromMovi, AviIndex::OpenDml] {
        let mut demuxer = open(&SynthAviSpec { frames: frames.clone(), index, ..Default::default() }).expect("AVI");
        let keyframes = packets(&mut demuxer).iter().filter(|packet| packet.is_keyframe).count();
        assert_eq!(keyframes, 2, "{index:?}");
    }
}

#[test]
fn des_octets_incoherents_apres_les_images_ne_genent_pas() {
    let mut file = build_synth_avi(&SynthAviSpec { index: AviIndex::Missing, ..Default::default() });
    file.extend_from_slice(b"\0idx1\xFF\xFF\xFF\x7F\0\0\0");
    let size = file.len() as u32 - 8;
    file[4..8].copy_from_slice(&size.to_le_bytes());
    let mut demuxer = AviDemuxer::open(Cursor::new(file)).expect("AVI");
    assert_eq!(packets(&mut demuxer).len(), 12);
}

#[test]
fn un_long_avi_coupe_n_est_pas_pris_pour_un_film_fini() {
    let file = build_synth_avi(&SynthAviSpec { segment: Some(5), index: AviIndex::Missing, ..Default::default() });
    let error = AviDemuxer::open(Cursor::new(file[..file.len() - 10].to_vec())).err();
    assert_eq!(error, Some(DemuxError::Truncated));
}

/// Un enregistrement commencé au milieu d'un groupe : la lecture part de la première image décodable.
#[test]
fn les_parametres_peuvent_arriver_apres_les_premieres_images() {
    let start = [2, 4].map(|order| (annexb(&[&synth_slice(false, true, order)]), false));
    let frames = start.into_iter().chain(synth_frames(3, 3)).collect();
    let mut demuxer = open(&SynthAviSpec { frames, ..Default::default() }).expect("AVI");
    let read = packets(&mut demuxer);
    assert!(read[0].is_keyframe);
    assert_eq!(times_ms(&read), [80, 120, 160]);
}

/// Le paquet envoyé au décodeur est toujours une suite d'unités entières.
#[test]
fn une_image_prefixee_abimee_donne_un_paquet_valide() {
    let slice = synth_slice(false, true, 2);
    let avcc = open(&SynthAviSpec::default()).expect("AVI").video_config().codec_private.clone();
    let first = prefixed(&[&synth_slice(true, true, 0)]);
    let padded = [prefixed(&[&slice]), vec![0]].concat();
    let mut cut = prefixed(&[&slice]);
    cut[3] += 50;
    for damaged in [padded, cut] {
        let frames = vec![(first.clone(), true), (damaged, false)];
        let mut demuxer = open(&SynthAviSpec { extra: avcc.clone(), frames, ..Default::default() }).expect("AVI");
        assert_eq!(packets(&mut demuxer)[1].data, prefixed(&[&slice]));
    }
}

/// Deux films mis bout à bout : le second écrit son compteur d'ordre sur plus de bits.
#[test]
fn un_nouveau_sps_change_la_lecture_du_compteur() {
    let orders = [0u32, 3, 1, 2];
    let group = |bits: u32| {
        orders.iter().enumerate().map(move |(i, order)| {
            let slice = synth_slice_with(bits, i == 0, i < 2, 2 * order);
            let sps = synth_sps_with(bits);
            (if i == 0 { annexb(&[&sps, &PPS, &slice]) } else { annexb(&[&slice]) }, i == 0)
        })
    };
    let frames = group(6).chain(group(9)).collect();
    let mut demuxer = open(&SynthAviSpec { frames, ..Default::default() }).expect("AVI");
    let whole = [0, 120, 40, 80, 160, 280, 200, 240];
    assert_eq!(times_ms(&packets(&mut demuxer)), whole);
    demuxer.seek(0).expect("saut");
    assert_eq!(times_ms(&packets(&mut demuxer)), whole);
}

#[test]
fn des_octets_apres_l_avi_ne_genent_pas() {
    let file = [build_synth_avi(&SynthAviSpec::default()), [b"TAG".to_vec(), vec![0xEE; 125]].concat()].concat();
    let mut demuxer = AviDemuxer::open(Cursor::new(file)).expect("AVI suivi d'une étiquette");
    assert_eq!(packets(&mut demuxer).len(), 12);
}

/// Images préfixées sans index : une image clé derrière un SEI, et une image P dont la longueur imite un code de départ.
#[test]
fn les_images_cles_prefixees_sont_reconnues_sans_index() {
    let avcc = open(&SynthAviSpec::default()).expect("AVI").video_config().codec_private.clone();
    let sei = [&[0x06, 5, 200][..], &[0x55; 201]].concat();
    let p_frame = |len: usize| {
        let slice = synth_slice(false, true, 2);
        (prefixed(&[&[slice.clone(), vec![0x5A; len - slice.len()]].concat()]), false)
    };
    let frames = vec![
        (prefixed(&[&sei, &synth_slice(true, true, 0)]), true),
        p_frame(0x105),
        p_frame(0x107),
        (prefixed(&[&sei, &synth_slice(true, true, 0)]), true),
    ];
    let spec = SynthAviSpec { extra: avcc, frames, index: AviIndex::Missing, ..Default::default() };
    let found = packets(&mut open(&spec).expect("AVI"));
    assert_eq!(found.iter().map(|packet| packet.is_keyframe).collect::<Vec<_>>(), [true, false, false, true]);
}

/// En-tête `avcC` gardé d'un MP4, mais images converties en Annex B.
#[test]
fn des_images_annexb_malgre_un_avcc_sont_converties() {
    let reference = packets(&mut open(&SynthAviSpec::default()).expect("AVI"));
    let mut avcc = open(&SynthAviSpec::default()).expect("AVI").video_config().codec_private.clone();
    // Préfixes de 2 octets annoncés : ceux des paquets en font 4.
    avcc[4] = 0xFD;
    let mut demuxer = open(&SynthAviSpec { extra: avcc, ..Default::default() }).expect("AVI");
    assert_eq!(demuxer.video_config().codec_private[4], 0xFF);
    assert_eq!(packets(&mut demuxer), reference);
}

/// Des octets en trop à la fin d'une liste `rec ` ne décalent pas la suite.
#[test]
fn les_listes_d_images_mal_remplies_ne_perdent_aucune_image() {
    for record_padding in [1, 2, 6, 7] {
        let spec = SynthAviSpec { records: true, record_padding, index: AviIndex::Missing, ..Default::default() };
        assert_eq!(packets(&mut open(&spec).expect("AVI")).len(), 12, "{record_padding} octets");
    }
}

#[test]
fn un_fichier_fait_de_parametres_repetes_est_vite_refuse() {
    let sets = annexb(&[&synth_sps()]).repeat(4000);
    let frames = vec![(sets, true); 300];
    let start = std::time::Instant::now();
    let error = open(&SynthAviSpec { frames, ..Default::default() }).err();
    assert_eq!(error, Some(DemuxError::MalformedData), "aucun PPS");
    assert!(start.elapsed() < std::time::Duration::from_secs(20), "{:?}", start.elapsed());
}

/// Des données quelconques peuvent ressembler à un SPS : elles ne décrivent pas la piste.
#[test]
fn un_faux_sps_n_est_pas_retenu() {
    let reference = open(&SynthAviSpec::default()).expect("AVI").video_config().codec_private.clone();
    let mut frames = synth_frames(12, 6);
    frames[0].0 = [annexb(&[&[0x67, 0xFF], &[0xE7, 1, 2, 3]]), frames[0].0.clone()].concat();
    let demuxer = open(&SynthAviSpec { frames, ..Default::default() }).expect("AVI");
    assert_eq!(demuxer.video_config().codec_private, reference);
    // Un `avcC` sans SPS ne décrit rien non plus : les paramètres du flux servent.
    let extra = vec![1, 100, 0, 40, 0xFF, 0xE0, 0];
    let demuxer = open(&SynthAviSpec { extra, ..Default::default() }).expect("AVI");
    assert_eq!(demuxer.video_config().codec_private, reference);
}

/// Une longueur de 256 à 511 octets ressemble à un code de départ, même suivie d'un octet de bourrage ; un vrai code
/// peut suivre des zéros.
#[test]
fn le_format_des_images_est_reconnu_malgre_le_bourrage() {
    let avcc = open(&SynthAviSpec::default()).expect("AVI").video_config().codec_private.clone();
    let mut slice = synth_slice(true, true, 0);
    slice.resize(300, 0x5A);
    let expected = prefixed(&[&slice]);
    for frame in [[expected.clone(), vec![0]].concat(), [vec![0, 0], annexb(&[&slice])].concat()] {
        let spec = SynthAviSpec { extra: avcc.clone(), frames: vec![(frame, true)], ..Default::default() };
        assert_eq!(packets(&mut open(&spec).expect("AVI"))[0].data, expected);
    }
}

#[test]
fn un_saut_part_de_l_image_cle_precedente() {
    let mut demuxer = open(&SynthAviSpec::default()).expect("AVI");
    for (target_ms, first_ms) in [(0, 0), (239, 0), (240, 240), (470, 240), (99_999, 240), (-5, 0)] {
        demuxer.seek(target_ms * 1000).expect("saut");
        let packet = demuxer.next_packet().expect("paquet").expect("image");
        assert_eq!((packet.pts_us / 1000, packet.is_keyframe, packet.discontinuity), (first_ms, true, true));
    }
}

#[test]
fn ce_qui_n_est_pas_lisible_est_refuse_avec_sa_cause() {
    let spec = SynthAviSpec::default;
    for bad_fourcc in [*b"DIV3", *b"DIV4", *b"DIV5", *b"MP42", *b"MP43", *b"MPG4", *b"HEVC"] {
        assert_eq!(
            open(&SynthAviSpec { fourcc: bad_fourcc, ..spec() }).err(),
            Some(DemuxError::UnsupportedCodec),
            "fourcc {bad_fourcc:?} doit etre refuse"
        );
    }
    assert_eq!(open(&SynthAviSpec { width: 0, ..spec() }).err(), Some(DemuxError::InvalidDimensions));
    assert_eq!(open(&SynthAviSpec { width: i32::MIN, ..spec() }).err(), Some(DemuxError::InvalidDimensions));
    assert_eq!(open(&SynthAviSpec { rate: 0, ..spec() }).err(), Some(DemuxError::InvalidTimestamp));
    assert_eq!(
        open(&SynthAviSpec { frames: vec![(Vec::new(), true)], ..spec() }).err(),
        Some(DemuxError::MalformedData)
    );
    assert_eq!(open(&SynthAviSpec { extra: vec![0; 70_000], ..spec() }).err(), Some(DemuxError::CodecPrivateTooLarge));
    assert_eq!(AviDemuxer::open(Cursor::new(reference_avi_file())).err(), Some(DemuxError::MalformedData));
    assert_eq!(AviDemuxer::open(Cursor::new(Vec::new())).err(), Some(DemuxError::UnsupportedContainer));
    assert_eq!(AviDemuxer::open(Cursor::new(b"RIFF\x04\0\0\0WAVE")).err(), Some(DemuxError::UnsupportedContainer));
}

/// Coupures à chaque octet et mutations au hasard : jamais de panique, jamais de paquet vide.
#[test]
fn un_fichier_abime_ne_fait_ni_panique_ni_paquet_vide() {
    let read = |bytes: Vec<u8>| {
        let Ok(mut demuxer) = AviDemuxer::open(Cursor::new(bytes)) else { return };
        assert!(!demuxer.video_config().codec_private.is_empty());
        for _ in 0..20 {
            match demuxer.next_packet() {
                Ok(Some(packet)) => assert!(!packet.data.is_empty()),
                Ok(None) | Err(_) => break,
            }
        }
        let _ = demuxer.seek(200_000);
        let _ = demuxer.next_packet();
    };
    let mut rng = Rng::new(0x4156_4900);
    for index in [AviIndex::FromMovi, AviIndex::Missing] {
        let file = build_synth_avi(&SynthAviSpec { index, records: true, segment: Some(7), ..Default::default() });
        (0..file.len()).for_each(|len| read(file[..len].to_vec()));
        (0..5_000).for_each(|_| read(mutate(&mut rng, &file)));
    }
}

// --- MP4 par paquets ---------------------------------------------------------------------------------------------

fn as_mp4(mut mov: Vec<u8>) -> Vec<u8> {
    mov[8..12].copy_from_slice(b"isom");
    mov
}

/// Un film de plus de 100 000 images (70 min à 24 images par seconde) est lu en MP4 ; la borne de MOV ne change pas.
#[test]
fn un_mp4_plus_long_que_la_borne_de_mov_est_lu() {
    let film = as_mp4(build_synth_mov(&SynthMovSpec { frame_count: 100_002, ..Default::default() }));
    assert_eq!(MovDemuxer::open(Cursor::new(&film)).err(), Some(MovError::IndexTooLarge));
    let demuxer = MovDemuxer::open_mp4(Cursor::new(&film)).expect("film");
    assert_eq!(demuxer.sample_count(), 100_002);
}

#[test]
fn un_depart_retarde_decale_les_images_d_un_mp4() {
    // Même liste d'édition que le générateur (décalage de 1 000 ticks), précédée d'une attente de 3 000 ticks à 30 000.
    let plain = build_elst(&[(4_000, 1_000, 1, 0)]);
    let base = SynthMovSpec { frame_count: 4, ctts_pattern: vec![1_000], ..Default::default() };
    let file = as_mp4(build_synth_mov(&base));
    let with = |entries: &[(u32, i32, i16, i16)]| {
        let at = file.windows(plain.len()).position(|window| window == plain).expect("liste d'édition");
        let edited = build_elst(entries);
        let grown = (edited.len() - plain.len()) as u32;
        let mut out = [&file[..at], &edited, &file[at + plain.len()..]].concat();
        for kind in [b"moov", b"trak"] {
            let kind_at = out.windows(4).position(|window| window == kind).expect("boîte");
            let size = u32::from_be_bytes(out[kind_at - 4..kind_at].try_into().unwrap()) + grown;
            out[kind_at - 4..kind_at].copy_from_slice(&size.to_be_bytes());
        }
        out
    };
    let first_pts = |bytes: Vec<u8>| {
        MovDemuxer::open_mp4(Cursor::new(bytes)).map(|mut demuxer| demuxer.next_packet().unwrap().unwrap().pts_us)
    };
    assert_eq!(first_pts(file.clone()), Ok(0));
    let late = with(&[(3_000, -1, 1, 0), (4_000, 1_000, 1, 0)]);
    assert_eq!(first_pts(late.clone()), Ok(100_000));
    assert_eq!(MovDemuxer::open(Cursor::new(late)).err(), Some(MovError::UnsupportedEditList));
    for refused in [
        &[(3_000, -1, 1, 0), (4_000, -1, 1, 0)][..],
        &[(3_000, 0, 1, 0), (4_000, 1_000, 1, 0)],
        &[(3_000, -1, 1, 0), (4_000, 1_000, 2, 0)],
        &[(3_000, -2, 1, 0), (4_000, 1_000, 1, 0)],
    ] {
        assert_eq!(first_pts(with(refused)), Err(MovError::UnsupportedEditList), "{refused:?}");
    }
}

/// La liste d'édition d'une piste de son ne concerne pas la vidéo.
#[test]
fn la_liste_d_edition_d_une_autre_piste_ne_refuse_pas_un_mp4() {
    let file = as_mp4(build_synth_mov(&SynthMovSpec { frame_count: 4, moov_at_end: true, ..Default::default() }));
    let track = |handler: &[u8; 4], edits: Vec<u8>| {
        let media = mov_box(b"mdia", &[build_mdhd(30_000, 4_000), build_hdlr(handler)].concat());
        mov_box(b"trak", &[edits, media].concat())
    };
    let sound = track(b"soun", build_elst(&[(2_000, 0, 1, 0), (2_000, 2_000, 1, 0)]));
    let trak_at = file.windows(4).position(|window| window == b"trak").expect("piste") - 4;
    let moov_at = file.windows(4).position(|window| window == b"moov").expect("moov") - 4;
    let mut file = [&file[..trak_at], &sound, &file[trak_at..]].concat();
    let size = u32::from_be_bytes(file[moov_at..moov_at + 4].try_into().unwrap()) + sound.len() as u32;
    file[moov_at..moov_at + 4].copy_from_slice(&size.to_be_bytes());
    assert_eq!(MovDemuxer::open_mp4(Cursor::new(&file)).expect("MP4").sample_count(), 4);
    // Comportement de MOV, inchangé.
    assert_eq!(MovDemuxer::open(Cursor::new(&file)).err(), Some(MovError::UnsupportedEditList));
}

/// Une image de taille nulle prolonge la précédente ; `udta` peut finir par quatre octets nuls, hérités de QuickTime.
#[test]
fn les_ecarts_courants_d_un_mp4_sont_admis() {
    let file = as_mp4(build_synth_mov(&SynthMovSpec { frame_count: 4, moov_at_end: true, ..Default::default() }));
    let times = |file: &[u8]| {
        let mut demuxer = MovDemuxer::open_mp4(Cursor::new(file)).expect("MP4");
        std::iter::from_fn(move || demuxer.next_packet().expect("paquet")).map(|p| p.pts_us).collect::<Vec<_>>()
    };
    let whole = times(&file);
    assert_eq!(whole.len(), 4);

    let sizes = file.windows(4).position(|window| window == b"stsz").expect("stsz") + 16;
    let mut empty = file.clone();
    empty[sizes + 8..sizes + 12].fill(0);
    assert_eq!(times(&empty), [whole[0], whole[1], whole[3]]);
    assert_eq!(MovDemuxer::open(Cursor::new(&empty)).err(), Some(MovError::InvalidBoxSize));

    let user = mov_box(b"udta", &[mov_box(b"name", b"ZZ-TEST"), vec![0; 4]].concat());
    let moov_at = file.windows(4).position(|window| window == b"moov").expect("moov") - 4;
    let size = u32::from_be_bytes(file[moov_at..moov_at + 4].try_into().unwrap()) + user.len() as u32;
    let mut annotated = [&file[..], &user].concat();
    annotated[moov_at..moov_at + 4].copy_from_slice(&size.to_be_bytes());
    assert_eq!(times(&annotated), whole);
    assert_eq!(MovDemuxer::open(Cursor::new(&annotated)).err(), Some(MovError::Truncated));
}

/// MP4 et AVI passent par le même service que MOV et MKV.
#[test]
fn le_service_de_paquets_sert_mp4_et_avi() {
    for file in [as_mp4(build_synth_mov(&SynthMovSpec::default())), build_synth_avi(&SynthAviSpec::default())] {
        let (control_in, mut to_control) = std::io::pipe().unwrap();
        let (mut from_control, control_out) = std::io::pipe().unwrap();
        let (packets_in, mut to_packets) = std::io::pipe().unwrap();
        let (mut from_packets, packets_out) = std::io::pipe().unwrap();
        let service = std::thread::spawn(move || {
            let config = DemuxStreamConfig::default();
            serve_demux_stream(control_in, control_out, packets_in, packets_out, config, |_| Ok(Cursor::new(file)))
        });
        write_message(&mut to_control, &Message::Hello { role: Role::Main }).unwrap();
        assert_eq!(read_message(&mut from_control), Ok(Some(Message::Hello { role: Role::Analyze })));
        write_message(&mut to_control, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).unwrap();
        assert!(matches!(read_message(&mut from_control), Ok(Some(Message::Probe(_)))));

        let mut kinds = Vec::new();
        while !matches!(kinds.last(), Some(PacketMessage::VideoPacket(_))) {
            let message = read_packet_message(&mut from_packets).unwrap().expect("message");
            if matches!(message, PacketMessage::StreamInit(_)) {
                let credit = PacketMessage::Credit { epoch: 1, packets: 4, bytes: 1 << 20 };
                write_packet_message(&mut to_packets, &credit).unwrap();
            }
            kinds.push(message);
        }
        assert!(kinds.iter().any(|kind| matches!(kind, PacketMessage::StreamInit(_))), "{kinds:?}");
        drop((to_control, to_packets, from_packets, from_control));
        let _ = service.join().expect("service sans panique");
    }
}
