//! Le vrai fils de décodage sur macOS, confiné, face à de vraies vidéos de synthèse (sous-lot M.5c de
//! `docs/LOT-MACOS.md` : CM10, CM11). Le démultiplexeur du projet tourne ici dans le processus de test ; confiné, il a ses
//! propres essais (`utsushi-analyze/tests/processus_macos.rs`).
//!
//! Les tests qui décodent exigent le décodeur matériel : ils sont ignorés par défaut, car les machines de la CI n'en ont
//! pas. `scripts/verify.sh` les lance.

#![cfg(target_os = "macos")]

use std::io::Cursor;
use std::path::Path;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use utsushi_analyze::corpus::Rng;
use utsushi_analyze::corpus_avi::{SynthAviSpec, build_synth_avi};
use utsushi_analyze::corpus_mkv::{
    SynthVideoTrack, ebml_elem, ebml_header, ebml_uint, make_block_payload, make_info, make_video_track_entry,
};
use utsushi_analyze::corpus_mov::{SynthMovSpec, build_synth_mov};
use utsushi_analyze::demux_stream::{DemuxStreamConfig, serve_demux_stream};
use utsushi_ipc::{Codec, ErrorCode, Message, PixelFormat, PoolInit, Role, SeekMode, write_message};
use utsushi_media::macos::synth::{BANDS, BRIGHT, CHROMA, Clip, DARK, Recipe, number};
use utsushi_process::{Child, ChildRole, ChildSpec, Event, Failure, Launcher, Timeouts, packet_link};
use utsushi_render::matrix::yuv_to_rgb;
use utsushi_render::{Capture, Matrix, Renderer, RendererConfig};

const LIMIT: Duration = Duration::from_secs(15);
const FRAME_US: i64 = 40_000;

const FILM: Recipe = Recipe {
    codec: Codec::H264,
    format: PixelFormat::Nv12,
    width: 640,
    height: 360,
    count: 60,
    keyframe_every: 20,
    reordered: true,
};

fn launcher() -> &'static Launcher {
    static LAUNCHER: OnceLock<Launcher> = OnceLock::new();
    LAUNCHER.get_or_init(|| Launcher::start(Path::new(env!("CARGO_BIN_EXE_reaper-test-decode"))).expect("faucheur"))
}

/// Un fils de décodage confiné, prêt à recevoir ses paquets.
fn decoder() -> Child {
    let exe = env!("CARGO_BIN_EXE_utsushi-decode").into();
    let spec = ChildSpec { exe, args: Vec::new(), role: ChildRole::Decode };
    let mut child = launcher().supervise(&spec, Timeouts::default()).expect("fils confiné");
    assert_eq!(child.next_event(LIMIT), Some(Event::Message(Message::Hello { role: Role::Decode })));
    child
}

/// Un fils de décodage confiné, et le démultiplexeur qui le nourrit depuis ce processus.
struct Film {
    child: Child,
    demuxer: std::io::PipeWriter,
}

impl Film {
    fn open(file: Vec<u8>, start_us: i64) -> Film {
        let (for_demuxer, for_decoder) = packet_link().expect("liaison");
        let (packets_in, packets_out) = for_demuxer.into_files_for_test();
        let (input, mut demuxer) = std::io::pipe().expect("tube");
        thread::spawn(move || {
            let config = DemuxStreamConfig::default();
            // Une faute du démultiplexeur se voit chez le décodeur.
            let _ =
                serve_demux_stream(input, std::io::sink(), packets_in, packets_out, config, |_| Ok(Cursor::new(file)));
        });
        write_message(&mut demuxer, &Message::Hello { role: Role::Main }).expect("Hello");
        write_message(&mut demuxer, &Message::Open { epoch: 1, file_handle: 1, start_us }).expect("Open");

        let mut child = decoder();
        child.open_packets(&mut Some(for_decoder), 1, start_us).expect("ouverture");
        Film { child, demuxer }
    }

    fn pool(&mut self) -> PoolInit {
        match self.child.next_event(LIMIT) {
            Some(Event::Message(Message::PoolInit(pool))) => pool,
            other => panic!("pool attendu, reçu {other:?}"),
        }
    }

    fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) {
        self.child.seek(epoch, mode, target_us).expect("saut");
        write_message(&mut self.demuxer, &Message::Seek { epoch, mode, target_us }).expect("saut");
    }

    /// Prochaine image : son heure et le numéro lu dans ses pixels. `None` à la fin du film.
    fn next(&mut self) -> Result<Option<(i64, u32)>, Failure> {
        match self.child.next_event(LIMIT).expect("aucun événement") {
            Event::Message(Message::FrameReady { epoch, slot, fence_val, pts_us }) => {
                let image = self.child.image(slot).expect("image");
                let number = number(image.surface()).unwrap_or(u32::MAX);
                self.child.fence_signaled(fence_val);
                self.child.send(Message::FrameRelease { epoch, slot, fence_val }).expect("libération");
                Ok(Some((pts_us, number)))
            }
            Event::Message(Message::Eos { .. }) => Ok(None),
            Event::Failed(failure) => Err(failure),
            other => panic!("{other:?}"),
        }
    }

    /// Les images jusqu'à la fin.
    fn rest(&mut self) -> Vec<(i64, u32)> {
        std::iter::from_fn(|| self.next().expect("lecture")).collect()
    }
}

/// Décalage de chaque image entre l'ordre du fichier et l'affichage, en images ; jamais négatif après `delay`.
fn offsets(clip: &Clip) -> (Vec<i64>, i64) {
    let offsets: Vec<i64> = clip.frames.iter().zip(0..).map(|(frame, dts)| i64::from(frame.number) - dts).collect();
    let delay = -offsets.iter().min().unwrap();
    (offsets, delay)
}

fn mov(recipe: &Recipe, clip: &Clip) -> Vec<u8> {
    let (offsets, delay) = offsets(clip);
    let is_hevc = recipe.codec == Codec::Hevc;
    build_synth_mov(&SynthMovSpec {
        codec_fourcc: if is_hevc { *b"hvc1" } else { *b"avc1" },
        config_fourcc: if is_hevc { *b"hvcC" } else { *b"avcC" },
        config_bytes: clip.codec_private.clone(),
        width: recipe.width as u16,
        height: recipe.height as u16,
        timescale: 25_000,
        frame_delta: 1_000,
        ctts_pattern: offsets.iter().map(|offset| ((offset + delay) * 1_000) as i32).collect(),
        simple_edts_media_time: Some(delay as i32 * 1_000),
        samples: clip.frames.iter().map(|frame| (frame.data.clone(), frame.is_key)).collect(),
        ..SynthMovSpec::default()
    })
}

fn mp4(recipe: &Recipe, clip: &Clip) -> Vec<u8> {
    let mut file = mov(recipe, clip);
    for brand in [8, 16] {
        file[brand..brand + 4].copy_from_slice(b"isom");
    }
    file
}

fn mkv(recipe: &Recipe, clip: &Clip) -> Vec<u8> {
    let track = make_video_track_entry(&SynthVideoTrack {
        track_num: 1,
        codec_id: if recipe.codec == Codec::Hevc { "V_MPEGH/ISO/HEVC" } else { "V_MPEG4/ISO/AVC" },
        codec_private: &clip.codec_private,
        width: recipe.width as u64,
        height: recipe.height as u64,
        content_encodings: None,
    });
    let mut segment = make_info(1_000_000, f64::from(recipe.count) * 40.0);
    segment.extend(ebml_elem(0x1654_AE6B, &track));
    // Un groupe par image clé, daté par elle.
    let starts = clip.frames.iter().enumerate().filter(|(_, frame)| frame.is_key).map(|(index, _)| index);
    let bounds: Vec<usize> = starts.chain([clip.frames.len()]).collect();
    for group in bounds.windows(2).map(|bounds| &clip.frames[bounds[0]..bounds[1]]) {
        let start = group[0].number;
        let mut cluster = ebml_uint(0xE7, u64::from(start) * 40);
        for frame in group {
            let relative = (i64::from(frame.number) - i64::from(start)) * 40;
            let flags = if frame.is_key { 0x80 } else { 0 };
            cluster.extend(ebml_elem(0xA3, &make_block_payload(1, relative as i16, flags, &frame.data)));
        }
        segment.extend(ebml_elem(0x1F43_B675, &cluster));
    }
    [ebml_header("matroska"), ebml_elem(0x1853_8067, &segment)].concat()
}

fn avi(recipe: &Recipe, clip: &Clip) -> Vec<u8> {
    build_synth_avi(&SynthAviSpec {
        width: recipe.width as i32,
        height: recipe.height as i32,
        scale: 1,
        rate: 25,
        extra: clip.codec_private.clone(),
        frames: clip.frames.iter().map(|frame| (frame.data.clone(), frame.is_key)).collect(),
        ..Default::default()
    })
}

fn numbers(images: &[(i64, u32)]) -> Vec<u32> {
    images.iter().map(|(_, number)| *number).collect()
}

/// CM10 : chaque couple conteneur et codec, toutes les images, dans l'ordre et à l'heure.
#[test]
#[ignore = "décodeur matériel exigé"]
fn chaque_couple_conteneur_et_codec_se_decode_sous_confinement() {
    let hevc = Recipe { codec: Codec::Hevc, ..FILM };
    let main10 = Recipe { format: PixelFormat::P010, ..hevc };
    type Mux = fn(&Recipe, &Clip) -> Vec<u8>;
    let cases: [(&str, Recipe, &[Mux]); 3] =
        [("H.264", FILM, &[mp4, mov, mkv, avi]), ("HEVC", hevc, &[mov, mkv]), ("HEVC Main 10", main10, &[mov, mkv])];
    for (name, recipe, muxers) in cases {
        let clip = recipe.encode();
        assert!(offsets(&clip).1 > 0, "{name} : aucune image B, l'essai ne prouve rien");
        for (index, mux) in muxers.iter().enumerate() {
            let mut film = Film::open(mux(&recipe, &clip), 0);
            let pool = film.pool();
            assert_eq!((pool.width as usize, pool.height as usize), (recipe.width, recipe.height), "{name} {index}");
            assert_eq!((pool.pixel_format, &*pool.decoder), (recipe.format, "VideoToolbox"), "{name} {index}");
            let images = film.rest();
            assert_eq!(numbers(&images), (0..recipe.count).collect::<Vec<_>>(), "{name} {index}");
            let first = images[0].0;
            for &(pts_us, number) in &images {
                let expected = first + i64::from(number) * FRAME_US;
                assert!((pts_us - expected).abs() <= 1_000, "{name} {index} : image {number} à {pts_us}");
            }
        }
    }
}

/// CM11, sans décodeur matériel : le flux est refusé d'après son en-tête.
#[test]
fn un_flux_refuse_d_apres_son_en_tete_donne_une_seule_erreur_typee() {
    let with_header = |config_bytes| build_synth_mov(&SynthMovSpec { config_bytes, ..SynthMovSpec::default() });
    let avcc = |sps: &[u8]| {
        let header = [1, sps[1], 0, 40, 0xFF, 0xE1, 0, sps.len() as u8];
        [&header, sps, &[1, 0, 4, 0x68, 0xEE, 0x3C, 0x80]].concat()
    };
    for (name, file, code) in [
        ("SPS factice", build_synth_mov(&SynthMovSpec::default()), ErrorCode::CorruptMedia),
        ("10 bits", with_header(avcc(&[0x67, 110, 0, 40, 0xA6, 0xC0])), ErrorCode::UnsupportedBitDepth),
    ] {
        let mut film = Film::open(file, 0);
        assert_eq!(film.child.next_event(LIMIT), Some(Event::Failed(Failure::Reported(code))), "{name}");
        assert!(film.child.has_exited(), "{name}");
    }
}

#[test]
fn le_fils_s_arrete_quand_le_demultiplexeur_part() {
    let (for_demuxer, for_decoder) = packet_link().expect("liaison");
    let mut child = decoder();
    child.open_packets(&mut Some(for_decoder), 1, 0).expect("ouverture");
    drop(for_demuxer);
    assert_eq!(child.next_event(LIMIT), Some(Event::Failed(Failure::Exited(0))));
}

/// Une image clé d'un vrai film dépasse souvent 64 Kio, ce que des images de synthèse n'atteignent pas.
#[test]
#[ignore = "décodeur matériel exigé"]
fn des_images_de_plusieurs_centaines_de_kio_sont_lues() {
    let mut clip = FILM.encode();
    for frame in clip.frames.iter_mut().step_by(7) {
        // Unité de bourrage (type 12), que le décodeur ignore.
        let filler = [&[0x0C][..], &[0xFF; 300 * 1024], &[0x80]].concat();
        frame.data.extend((filler.len() as u32).to_be_bytes());
        frame.data.extend(filler);
    }
    let mut film = Film::open(mov(&FILM, &clip), 0);
    film.pool();
    assert_eq!(numbers(&film.rest()), (0..FILM.count).collect::<Vec<_>>());
}

/// CM3 : la liaison reçue, le fils n'a plus aucune socket.
#[test]
#[ignore = "décodeur matériel exigé"]
fn le_fils_ferme_le_canal_du_principal_une_fois_la_liaison_recue() {
    let mut film = Film::open(mov(&FILM, &FILM.encode()), 0);
    film.pool();
    let lsof = std::process::Command::new("/usr/sbin/lsof")
        .args(["-n", "-P", "-a", "-U", "-p", &film.child.pid().to_string()])
        .output()
        .expect("lsof");
    assert_eq!(String::from_utf8_lossy(&lsof.stdout), "");
}

#[test]
fn un_argument_est_refuse() {
    let exe = env!("CARGO_BIN_EXE_utsushi-decode").into();
    let spec = ChildSpec { exe, args: vec!["ZZ-TEST".into()], role: ChildRole::Decode };
    let mut child = launcher().supervise(&spec, Timeouts::default()).expect("fils confiné");
    assert_eq!(child.next_event(LIMIT), Some(Event::Failed(Failure::Exited(2))));
}

/// Dimensions qui ne sont pas des multiples de 16 : le décodeur recadre, le principal accepte.
#[test]
#[ignore = "décodeur matériel exigé"]
fn les_dimensions_courantes_donnent_des_surfaces_conformes() {
    for (width, height) in [(1920, 1080), (854, 480), (1280, 534), (3840, 2160)] {
        for codec in [Codec::H264, Codec::Hevc] {
            let recipe = Recipe { codec, width, height, count: 6, ..FILM };
            let mut film = Film::open(mov(&recipe, &recipe.encode()), 0);
            let pool = film.pool();
            assert_eq!((pool.width as usize, pool.height as usize), (width, height), "{codec:?}");
            assert_eq!(numbers(&film.rest()), (0..6).collect::<Vec<_>>(), "{codec:?} {width} x {height}");
        }
    }
}

#[test]
#[ignore = "décodeur matériel exigé"]
fn un_saut_precis_ou_sur_image_cle_donne_la_bonne_image() {
    for recipe in [FILM, Recipe { codec: Codec::Hevc, ..FILM }] {
        let clip = recipe.encode();
        let keys: Vec<u32> = clip.frames.iter().filter(|frame| frame.is_key).map(|frame| frame.number).collect();
        assert!(keys.len() >= 3, "{keys:?}");
        // Le MKV de synthèse n'a pas d'index : le démultiplexeur y repart du début.
        let mut film = Film::open(mov(&recipe, &clip), 0);
        film.pool();
        assert_eq!(film.next().unwrap().map(|(_, number)| number), Some(0));
        for (epoch, target) in (2..).zip([47, 5, 33, 59, 0, keys[1], keys[2] - 1]) {
            let mode = if epoch % 2 == 0 { SeekMode::Precise } else { SeekMode::Keyframe };
            film.seek(epoch, mode, i64::from(target) * FRAME_US);
            let key = *keys.iter().rfind(|key| **key <= target).unwrap();
            let expected = if mode == SeekMode::Precise { target } else { key };
            let images = numbers(&film.rest());
            assert_eq!(images, (expected..recipe.count).collect::<Vec<_>>(), "{:?} {mode:?} {target}", recipe.codec);
        }
    }
}

/// CM11 : ce que le décodeur refuse donne une seule erreur typée, et le principal continue.
#[test]
#[ignore = "décodeur matériel exigé"]
fn cinquante_fichiers_corrompus_ne_font_tomber_que_leur_fils() {
    let clip = FILM.encode();
    let whole = mov(&FILM, &clip);
    let media = whole.windows(4).position(|kind| kind == b"mdat").unwrap() + 4;
    let end = media + clip.frames.iter().map(|frame| frame.data.len()).sum::<usize>();
    let refused: usize = thread::scope(|scope| {
        let damaged = |case: usize| {
            let (mut file, mut rng) = (whole.clone(), Rng::new(case as u64));
            // De quelques octets abîmés à un fichier presque entièrement faux.
            for _ in 0..1 << (case % 12) {
                file[media + rng.below(end - media)] = rng.byte();
            }
            Film::open(file, 0).ends_refused(case)
        };
        let workers: Vec<_> =
            (0..5).map(|n| scope.spawn(move || (n..50).step_by(5).filter(|case| damaged(*case)).count())).collect();
        workers.into_iter().map(|worker| worker.join().expect("cas en échec")).sum()
    });
    assert!((1..50).contains(&refused), "{refused} refusés sur 50 : l'essai ne prouve rien");
    assert_eq!(numbers(&Film::open(whole, 0).play()), (0..FILM.count).collect::<Vec<_>>());
}

impl Film {
    /// Lit un fichier abîmé jusqu'au bout. Seules les causes prévues sont admises.
    fn ends_refused(mut self, case: usize) -> bool {
        loop {
            match self.child.next_event(LIMIT).expect("aucun événement") {
                Event::Message(Message::FrameReady { epoch, slot, fence_val, .. }) => {
                    // Le fils a pu s'arrêter entre-temps : l'événement suivant le dira.
                    let _ = self.child.send(Message::FrameRelease { epoch, slot, fence_val });
                }
                Event::Message(Message::Eos { .. }) => return false,
                Event::Message(_) => {}
                Event::Failed(Failure::Reported(ErrorCode::CorruptMedia | ErrorCode::UnsupportedProfile)) => {
                    return true;
                }
                // Le démultiplexeur a refusé le fichier, et le décodeur l'a vu partir.
                Event::Failed(Failure::Exited(0)) => return true,
                Event::Failed(other) => panic!("cas {case} : {other:?}"),
            }
        }
    }

    fn play(mut self) -> Vec<(i64, u32)> {
        self.pool();
        self.rest()
    }
}

/// Le numéro lu dans une image affichée, si ses couleurs sont celles du motif.
fn displayed_number(capture: &Capture, matrix: Matrix) -> Option<u32> {
    let rgb = |luma| yuv_to_rgb(matrix, false, [luma, CHROMA.0, CHROMA.1]);
    let (bright, dark) = (rgb(BRIGHT), rgb(DARK));
    let bands = BANDS as u32;
    (0..bands).try_fold(0, |number, band| {
        let pixel = capture.rgb((2 * band + 1) * capture.width / (2 * bands), capture.height / 2);
        let is = |color: [u8; 3]| pixel.iter().zip(color).all(|(value, expected)| value.abs_diff(expected) <= 16);
        (is(bright) || is(dark)).then(|| number << 1 | u32::from(is(bright)))
    })
}

/// Un film plus petit collé derrière un autre, avec un SPS d'un autre identifiant : la cause annoncée est le changement
/// de dimensions, pas un fichier abîmé.
#[test]
#[ignore = "décodeur matériel exigé"]
fn un_autre_sps_avec_d_autres_dimensions_est_refuse() {
    let small = Recipe { width: 320, height: 180, count: 300, reordered: false, ..FILM };
    let (mut first, mut second) = (Recipe { count: 20, reordered: false, ..FILM }.encode(), small.encode());
    // SPS 1, et son PPS 0 : les images du second film n'y changent rien.
    let private = &second.codec_private;
    let sps = &private[8..8 + usize::from(private[7])];
    let pps = &private[8 + sps.len() + 3..][..usize::from(private[8 + sps.len() + 2])];
    let units = [with_one_more_bit_pair(sps, 4 * 8), with_one_more_bit_pair(pps, 8 + 1)];
    let units: Vec<u8> = units.iter().flat_map(|nal| [&(nal.len() as u32).to_be_bytes()[..], nal].concat()).collect();
    for (frame, number) in second.frames.iter_mut().zip(20..) {
        frame.number = number;
        if frame.is_key {
            frame.data.splice(0..0, units.iter().copied());
        }
    }
    first.frames.append(&mut second.frames);
    let mut film = Film::open(mov(&FILM, &first), 0);
    film.pool();
    let mut images = Vec::new();
    let failure = loop {
        match film.next() {
            Ok(Some((_, number))) => images.push(number),
            Ok(None) => panic!("fin sans erreur après {images:?}"),
            Err(failure) => break failure,
        }
    };
    assert_eq!(images, (0..20).collect::<Vec<_>>());
    assert_eq!(failure, Failure::Reported(ErrorCode::UnsupportedFormat));
}

/// L'unité NAL dont l'entier Exp-Golomb à la position `at` passe de 0 (`1`) à 1 (`010`).
fn with_one_more_bit_pair(nal: &[u8], at: usize) -> Vec<u8> {
    let mut plain: Vec<u8> = Vec::new();
    for &byte in nal {
        if !(byte == 3 && plain.ends_with(&[0, 0])) {
            plain.push(byte);
        }
    }
    let mut bits: Vec<u8> = plain.iter().flat_map(|byte| (0..8).rev().map(move |bit| byte >> bit & 1)).collect();
    assert_eq!(bits[at], 1);
    bits.splice(at..=at, [0, 1, 0]);
    // Rien que des zéros après le bit d'arrêt.
    bits.truncate(bits.iter().rposition(|bit| *bit == 1).unwrap() + 1);
    bits.resize(bits.len().next_multiple_of(8), 0);
    let mut escaped: Vec<u8> = Vec::new();
    for byte in bits.chunks(8).map(|bits| bits.iter().fold(0, |byte, bit| byte << 1 | bit)) {
        if byte <= 3 && escaped.ends_with(&[0, 0]) {
            escaped.push(3);
        }
        escaped.push(byte);
    }
    escaped
}

/// CM12 et CM14 : du fichier à l'écran, avec le vrai décodeur confiné. Le rendu ne libère que ce qu'il ne montre plus, et
/// le décodeur continue avec ses cinq surfaces.
#[test]
#[ignore = "décodeur matériel exigé"]
fn un_film_decode_sous_confinement_s_affiche_avec_ses_couleurs() {
    let main10 = Recipe { codec: Codec::Hevc, format: PixelFormat::P010, ..FILM };
    for recipe in [FILM, main10] {
        let mut film = Film::open(mov(&recipe, &recipe.encode()), 0);
        let mut renderer = Renderer::new(RendererConfig::default(), None).expect("GPU");
        let matrix = renderer.import_pool(&film.pool()).expect("pool").matrix.matrix;
        for (epoch, first) in [(1, 0), (2, 31)] {
            if epoch > 1 {
                renderer.quiesce_for_seek().expect("saut");
                film.seek(epoch, SeekMode::Precise, i64::from(first) * FRAME_US);
            }
            let mut shown = Vec::new();
            loop {
                let (slot, fence_val) = match film.child.next_event(LIMIT).expect("aucun événement") {
                    Event::Message(Message::FrameReady { slot, fence_val, .. }) => (slot, fence_val),
                    Event::Message(Message::Eos { .. }) => break,
                    other => panic!("{:?}, après {} images : {other:?}", recipe.codec, shown.len()),
                };
                renderer.show(slot, fence_val, film.child.image(slot).expect("image")).expect("affichage");
                shown.push(displayed_number(&renderer.capture().expect("relecture"), matrix));
                film.child.fence_signaled(fence_val);
                for release in renderer.take_releasable().expect("libérations") {
                    let (slot, fence_val) = (release.slot, release.fence_val);
                    film.child.send(Message::FrameRelease { epoch, slot, fence_val }).expect("libération");
                }
            }
            assert_eq!(shown, (first..recipe.count).map(Some).collect::<Vec<_>>(), "{:?}", recipe.codec);
        }
    }
}

/// Plus vite que le temps réel, et sans mémoire qui s'accumule dans le fils.
#[test]
#[ignore = "décodeur matériel exigé"]
fn un_long_film_se_decode_plus_vite_que_sa_duree_sans_gonfler() {
    let recipe = Recipe { width: 1920, height: 1080, count: 250, keyframe_every: 50, ..FILM };
    let mut film = Film::open(mov(&recipe, &recipe.encode()), 0);
    film.pool();
    let mut sizes = Vec::new();
    let start = Instant::now();
    for epoch in 2..14 {
        assert_eq!(film.rest().len(), recipe.count as usize);
        sizes.push(resident_kib(film.child.pid()));
        film.seek(epoch, SeekMode::Precise, 0);
    }
    let rate = f64::from(recipe.count) * 12.0 / start.elapsed().as_secs_f64();
    eprintln!("{rate:.0} images/s en 1080p, mémoire du fils : {sizes:?} Kio");
    assert!(rate > 60.0, "{rate:.0} images/s");
    let (first, last) = (sizes[2], sizes[11]);
    assert!(last < first + 20 * 1024, "mémoire du fils : {sizes:?} Kio");
}

fn resident_kib(pid: i32) -> u64 {
    let output = std::process::Command::new("/bin/ps").args(["-o", "rss=", "-p", &pid.to_string()]).output().unwrap();
    String::from_utf8(output.stdout).unwrap().trim().parse().unwrap()
}
