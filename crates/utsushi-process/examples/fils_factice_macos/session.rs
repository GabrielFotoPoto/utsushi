//! Comportements de session (`tests/session_macos.rs`) : poignée de main, puis un écart par mode.

use std::io::{Read, Stdin, Stdout, Write};
use std::process::exit;
use std::time::Duration;

use utsushi_ipc::{
    ColorMatrix, ErrorCode, Message, PixelFormat, PoolInit, Role, Rotation, encode_frame, read_message, write_message,
};
use utsushi_process::ChildRole;
use utsushi_process::child_side::{FILE_FROM_CHANNEL, FileChannel};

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

pub fn run(role: ChildRole, mode: &str, channel: FileChannel) -> ! {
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
    let mut file = channel.take_file().unwrap_or_else(|_| exit(8));
    let mut head = [0; 7];
    if file_handle != FILE_FROM_CHANNEL || file.read_exact(&mut head).is_err() || &head != b"ZZ-TEST" {
        exit(8);
    }
    let image = |fence_val| Message::FrameReady { epoch, slot: 0, fence_val, pts_us: 0 };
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
            pipes.send(image(1));
        }
        "inonde-de-perimes" | "inonde" => {
            pipes.send(pool(epoch));
            pipes.receive();
            for fence_val in (1..).take(if mode == "inonde" { usize::MAX } else { 80 }) {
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
