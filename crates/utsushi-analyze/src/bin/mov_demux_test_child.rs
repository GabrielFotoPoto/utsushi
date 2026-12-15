//! Fils de test F.2b (feature `test-child` uniquement, absent de `cargo build --workspace --release`).
//!
//! Deux modes déterministes pour les tests d'intégration :
//! - `--signal-and-block` : ouvre `MovDemuxer` sur la vraie poignée OS reçue par `Open`, démuxe 2 paquets
//!   réels, puis entre dans `next_packet()` pour le 3e paquet : le lecteur bloquant émet `Probe` depuis
//!   l'intérieur de `read()` juste avant de se parquer indéfiniment jusqu'à `stop()`.
//! - `--block-in-serve` : exécute `utsushi_analyze::serve` sur la vraie poignée OS enveloppée dans un flux
//!   qui bloque indéfiniment dès le retour à 0 qui lance le démux MOV.

#![forbid(unsafe_code)]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::fs::File;
    use std::io::{self, Read, Seek, SeekFrom, Write};
    use std::process::ExitCode;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    use utsushi_analyze::{DemuxStreamConfig, MovDemuxer, probe, serve, serve_demux_stdio};
    use utsushi_ipc::{Message, ProbeInfo, Role, read_message, write_message};
    use utsushi_process::{AppContainerProfile, Policies, child_side};

    struct ArmedBlockingReader {
        inner: File,
        armed: Arc<AtomicBool>,
        signal: Option<(io::StdoutLock<'static>, ProbeInfo)>,
    }

    impl Read for ArmedBlockingReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.armed.load(Ordering::SeqCst) {
                if let Some((mut stdout, info)) = self.signal.take() {
                    write_message(&mut stdout, &Message::Probe(info))
                        .map_err(|_| io::Error::other("echec ecriture Probe"))?;
                    stdout.flush()?;
                }
                loop {
                    thread::park();
                }
            }
            self.inner.read(buf)
        }
    }

    impl Seek for ArmedBlockingReader {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    struct BlockAfterRewind {
        inner: File,
        rewound: bool,
    }

    impl Read for BlockAfterRewind {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.rewound {
                loop {
                    thread::park();
                }
            }
            self.inner.read(buf)
        }
    }

    impl Seek for BlockAfterRewind {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            let offset = self.inner.seek(pos)?;
            if pos == SeekFrom::Start(0) {
                self.rewound = true;
            }
            Ok(offset)
        }
    }

    if child_side::restrict_dll_search().is_err() {
        return ExitCode::from(4);
    }
    let mut args = std::env::args().skip(1);
    let Some(mode) = args.next() else {
        return ExitCode::from(2);
    };
    let extra = args.next();
    if args.next().is_some() {
        return ExitCode::from(2);
    }

    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();

    match mode.as_str() {
        "--block-in-serve" if extra.is_none() => {
            let served = serve(&mut stdin, &mut stdout, |handle| {
                let file = child_side::take_handed_file(handle)?;
                Ok(BlockAfterRewind { inner: file, rewound: false })
            });
            match served {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::from(3),
            }
        }
        "--signal-and-block" if extra.is_none() => {
            let Ok(Some(Message::Hello { role: Role::Main })) = read_message(&mut stdin) else {
                return ExitCode::from(3);
            };
            if write_message(&mut stdout, &Message::Hello { role: Role::Analyze }).is_err() || stdout.flush().is_err() {
                return ExitCode::from(3);
            }
            let Ok(Some(Message::Open { file_handle, .. })) = read_message(&mut stdin) else {
                return ExitCode::from(3);
            };
            let Ok(mut file) = child_side::take_handed_file(file_handle) else {
                return ExitCode::from(3);
            };
            let Ok(info) = probe(&mut file) else {
                return ExitCode::from(3);
            };
            if file.seek(SeekFrom::Start(0)).is_err() {
                return ExitCode::from(3);
            }
            let armed = Arc::new(AtomicBool::new(false));
            let reader = ArmedBlockingReader { inner: file, armed: Arc::clone(&armed), signal: Some((stdout, info)) };
            let Ok(mut demux) = MovDemuxer::open(reader) else {
                return ExitCode::from(3);
            };
            // Démuxe 2 paquets réels avant d'armer le blocage sur le 3e paquet.
            for _ in 0..2 {
                if !matches!(demux.next_packet(), Ok(Some(_))) {
                    return ExitCode::from(3);
                }
            }
            armed.store(true, Ordering::SeqCst);
            // Entre dans le 3e paquet : ArmedBlockingReader::read() émet Probe puis bloque jusqu'à stop().
            let _ = demux.next_packet();
            ExitCode::from(3)
        }
        "--check-confinement" => {
            let Some(disk_path) = extra else {
                return ExitCode::from(2);
            };
            if !matches!(child_side::is_confined_in_profile(&AppContainerProfile::ANALYZE), Ok(true))
                || !matches!(child_side::current_policies(), Ok(p) if p == Policies::STRICT)
            {
                return ExitCode::from(4);
            }
            // Vérifie que l'OS bloque l'accès disque par chemin (CD2, PermissionDenied) et la connexion réseau (C18 / CD4, WSAEACCES=10013)
            // dans l'AppContainer `utsushi.analyze`, avant de servir le flux continu par poignée seule.
            match File::open(&disk_path) {
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {}
                _ => return ExitCode::from(5),
            }
            match std::net::TcpStream::connect("192.0.2.1:80") {
                Err(err) if err.raw_os_error() == Some(10013) => {}
                _ => return ExitCode::from(6),
            }
            drop(stdin);
            drop(stdout);
            let served = serve_demux_stdio(
                io::stdin(),
                io::stdout(),
                DemuxStreamConfig::default(),
                child_side::take_handed_file,
            );
            match served {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::from(3),
            }
        }
        _ => ExitCode::from(2),
    }
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(1)
}
