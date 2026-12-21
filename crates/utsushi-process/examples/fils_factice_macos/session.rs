//! Comportements de session (`tests/session_macos.rs`) : poignée de main, puis un écart par mode.

use std::io::{Read, Stdin, Stdout, Write};
use std::process::exit;
use std::time::Duration;

use utsushi_ipc::{
    ColorMatrix, Container, ErrorCode, Message, PixelFormat, PoolInit, ProbeInfo, Role, Rotation, encode_frame,
    read_message, write_message,
};
use utsushi_process::ChildRole;
use utsushi_process::child_side::{FILE_FROM_CHANNEL, FileChannel, ImageSender};

use objc2_io_surface::IOSurfaceLockOptions;

use crate::surface::Shape;

struct Pipes {
    input: Stdin,
    output: Stdout,
}

impl Pipes {
    fn receive(&mut self) -> Message {
        read_message(&mut self.input).ok().flatten().unwrap_or_else(|| exit(0))
    }

    /// Le principal ne lit plus : fin avec un code reconnaissable.
    fn send(&mut self, message: Message) {
        write_message(&mut self.output, &message).unwrap_or_else(|_| exit(9));
    }

    fn raw(&mut self, bytes: &[u8]) {
        self.output.write_all(bytes).and_then(|()| self.output.flush()).unwrap_or_else(|_| exit(9));
    }

    fn until_closed(mut self) -> ! {
        loop {
            self.receive();
        }
    }
}

/// Muet : ne lit plus, n'écrit plus, ne s'arrête pas.
fn park() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

fn probe() -> Message {
    Message::Probe(ProbeInfo {
        container: Container::Mp4,
        duration_ms: 1,
        video: None,
        tracks: Vec::new(),
        chapters: Vec::new(),
    })
}

fn pool(epoch: u32) -> Message {
    Message::PoolInit(PoolInit {
        epoch,
        luid: 1,
        width: 64,
        height: 64,
        matrix: ColorMatrix::Bt709,
        full_range: false,
        pixel_format: PixelFormat::Nv12,
        sar: None,
        rotation: Rotation::Deg0,
        handles: vec![101, 102],
        fence: 200,
        decoder: "Fils factice".into(),
    })
}

/// Joint une surface conforme au pool, dont la luminance vaut `fence_val`.
fn attach(images: &ImageSender, fence_val: u64) {
    let surface = Shape::default().create(fence_val as u8);
    images.send(&surface, fence_val).unwrap_or_else(|_| exit(9));
}

/// Joint à l'image 1 autre chose que la surface attendue.
fn attach_wrong(images: &ImageSender, mode: &str) {
    let shape = Shape::default();
    let sent = match mode {
        "image-sans-surface" => Ok(()),
        "image-d-un-autre-numero" => images.send(&shape.create(1), 2),
        "image-d-un-autre-port" => images.send_other_port_for_test(1),
        "image-d-un-autre-format" => images.send(&Shape { format: *b"420f", ..shape }.create(1), 1),
        "image-d-une-autre-taille" => images.send(&Shape { width: 128, ..shape }.create(1), 1),
        "image-aux-lignes-longues" => images.send(&Shape { stride: 8192, ..shape }.create(1), 1),
        "image-demesuree" => images.send(&Shape { spare: 16 << 20, ..shape }.create(1), 1),
        _ => exit(2),
    };
    sent.unwrap_or_else(|_| exit(9));
}

pub fn run(role: ChildRole, mode: &str, mut channel: FileChannel) -> ! {
    let images = channel.take_images();
    if images.is_some() != (role == ChildRole::Decode) {
        exit(8);
    }
    // Le fils d'analyse d'une lecture reçoit sa liaison avant tout le reste.
    let link = (mode == "envoie-des-paquets").then(|| channel.take_packets().unwrap_or_else(|_| exit(8)));
    let mut pipes = Pipes { input: std::io::stdin(), output: std::io::stdout() };
    let role = match role {
        // Les sous-titres sont une session du composant d'analyse.
        ChildRole::Analyze | ChildRole::Subtitles => Role::Analyze,
        ChildRole::Decode => Role::Decode,
        ChildRole::Audio => Role::Audio,
    };
    if mode == "sans-hello" {
        park();
    }
    pipes.receive();
    match mode {
        "part-au-hello" => exit(3),
        "se-tue-au-hello" => std::process::abort(),
        "autre-version" => {
            pipes.raw(&[8, 0, 0, 0, 1, b'U', b'T', b'S', b'U', 7, 0, role as u8]);
            park();
        }
        "autre-role" => {
            pipes.send(Message::Hello { role: if role == Role::Decode { Role::Analyze } else { Role::Decode } });
            park();
        }
        _ => pipes.send(Message::Hello { role }),
    }
    if mode == "attend" {
        pipes.until_closed();
    }
    if mode == "ferme-sa-sortie" {
        // SAFETY : sortie standard de ce processus, plus utilisée ensuite.
        unsafe { libc::close(1) };
        park();
    }

    let (epoch, file_handle) = match pipes.receive() {
        Message::Open { epoch, file_handle, .. }
        | Message::OpenAudio { epoch, file_handle, .. }
        | Message::OpenSubtitles { epoch, file_handle, .. } => (epoch, file_handle),
        _ => exit(2),
    };
    if file_handle != FILE_FROM_CHANNEL {
        exit(8);
    }
    let mut head = [0; 7];
    let mut packets = None;
    if role == Role::Decode {
        packets = Some(channel.take_packets().unwrap_or_else(|_| exit(8)));
        // Le principal ferme ensuite le canal, qui aurait pu porter un fichier : sinon cette attente ne finit pas.
        if mode == "recoit-des-paquets" && channel.take_packets().is_ok() {
            exit(8);
        }
    } else {
        let mut file = channel.take_file().unwrap_or_else(|_| exit(8));
        if file.read_exact(&mut head).is_err() || &head != b"ZZ-TEST" {
            exit(8);
        }
    }
    let image = |fence_val| Message::FrameReady { epoch, slot: 0, fence_val, pts_us: 0 };
    let attach = |fence_val| attach(images.as_ref().unwrap_or_else(|| exit(2)), fence_val);
    match mode {
        "s-arrete" => exit(7),
        "se-tue" => std::process::abort(),
        "se-suspend" => {
            // SAFETY : signal envoyé à ce seul processus.
            unsafe { libc::raise(libc::SIGSTOP) };
        }
        "annonce-une-erreur" => pipes.send(Message::Error { code: ErrorCode::CorruptMedia }),
        "erreur-puis-fin" => {
            pipes.send(pool(epoch));
            pipes.send(Message::Error { code: ErrorCode::CorruptMedia });
            exit(1);
        }
        "sourd-et-bavard" => {
            pipes.send(pool(epoch));
            attach(1);
            pipes.send(image(1));
            // Le bavardage ne commence qu'une fois ces deux messages lus.
            pipes.receive();
            // SAFETY : entrée standard de ce processus, plus utilisée ensuite.
            unsafe { libc::close(0) };
            loop {
                pipes.send(Message::StatsReply { epoch, video_bitrate_bps: 1, audio_bitrate_bps: 1 });
            }
        }
        "sans-pool" => {}
        "sans-image" => pipes.send(pool(epoch)),
        "sans-fence" => {
            pipes.send(pool(epoch));
            attach(1);
            pipes.send(image(1));
        }
        "une-image-puis-une-autre" => {
            pipes.send(pool(epoch));
            for fence_val in 1..=2 {
                attach(fence_val);
                pipes.send(image(fence_val));
                pipes.receive();
            }
        }
        "images-de-meme-surface" => {
            pipes.send(pool(epoch));
            let surface = Shape::default().create(1);
            for fence_val in 1..=2 {
                let sender = images.as_ref().unwrap_or_else(|| exit(2));
                sender.send(&surface, fence_val).unwrap_or_else(|_| exit(9));
                pipes.send(Message::FrameReady { epoch, slot: fence_val as u32 - 1, fence_val, pts_us: 0 });
            }
        }
        "surface-verrouillee" => {
            pipes.send(pool(epoch));
            let surface = Shape::default().create(1);
            // SAFETY : surface valide, gardée verrouillée en écriture jusqu'à la fin du processus.
            unsafe { surface.lock(IOSurfaceLockOptions(0), std::ptr::null_mut()) };
            let sender = images.as_ref().unwrap_or_else(|| exit(2));
            sender.send(&surface, 1).unwrap_or_else(|_| exit(9));
            pipes.send(image(1));
            park();
        }
        "images-avant-un-saut" => {
            pipes.send(pool(epoch));
            for fence_val in 1..=2 {
                attach(fence_val);
                pipes.send(Message::FrameReady { epoch, slot: fence_val as u32 - 1, fence_val, pts_us: 0 });
            }
            let Message::Seek { epoch, .. } = pipes.receive() else { exit(2) };
            attach(3);
            pipes.send(Message::FrameReady { epoch, slot: 0, fence_val: 3, pts_us: 0 });
        }
        mode if mode.starts_with("image-d") || mode.starts_with("image-s") || mode == "image-aux-lignes-longues" => {
            pipes.send(pool(epoch));
            attach_wrong(images.as_ref().unwrap_or_else(|| exit(2)), mode);
            pipes.send(image(1));
        }
        "envoie-des-paquets" => {
            let Some((mut from_decoder, mut to_decoder)) = link else { exit(2) };
            pipes.send(probe());
            to_decoder.write_all(&head).unwrap_or_else(|_| exit(9));
            let mut answer = [0; 2];
            if from_decoder.read_exact(&mut answer).is_err() || &answer != b"ok" {
                exit(8);
            }
            exit(if matches!(pipes.receive(), Message::Seek { epoch: 5, target_us: 7, .. }) { 0 } else { 8 });
        }
        "recoit-des-paquets" => {
            let Some((mut from_demuxer, mut to_demuxer)) = packets else { exit(2) };
            if from_demuxer.read_exact(&mut head).is_err() || &head != b"ZZ-TEST" {
                exit(8);
            }
            to_demuxer.write_all(b"ok").unwrap_or_else(|_| exit(9));
            // L'arrêt de l'autre fils ferme la liaison.
            exit(if matches!(from_demuxer.read(&mut head), Ok(0)) { 7 } else { 8 });
        }
        "inonde-de-perimes" | "inonde" => {
            pipes.send(pool(epoch));
            pipes.receive();
            for fence_val in (1..).take(if mode == "inonde" { usize::MAX } else { 80 }) {
                if mode != "inonde" {
                    attach(fence_val);
                }
                pipes.send(image(fence_val));
            }
        }
        "trop-long" => pipes.raw(&1_000_000u32.to_le_bytes()),
        "vide" => pipes.raw(&0u32.to_le_bytes()),
        "type-inconnu" => pipes.raw(&[2, 0, 0, 0, 99, 0]),
        "tronque" => {
            let mut bytes = Vec::new();
            encode_frame(&Message::Eos { epoch }, &mut bytes).unwrap();
            pipes.raw(&bytes[..bytes.len() - 2]);
            exit(0);
        }
        "image-avant-pool" => pipes.send(image(1)),
        "mauvais-sens" => {
            pipes.send(pool(epoch));
            pipes.send(Message::FrameRelease { epoch, slot: 0, fence_val: 1 });
        }
        _ => exit(2),
    }
    park()
}
