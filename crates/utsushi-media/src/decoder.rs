//! La boucle du processus de décodage : poignée de main, `Open` (premier fichier ou seek), `PoolInit`,
//! `FrameReady`, `FrameRelease`, `Eos` et `Error` du contrat de `utsushi-ipc`.
//!
//! - Le premier `Open` ouvre le GPU (LUID), le lecteur et le pool, puis annonce le pool **une seule fois**.
//! - Un seek est un nouvel `Open` : même poignée, époque supérieure. Le lecteur est **recréé** (fuite de
//!   `SetCurrentPosition`), tous les emplacements sont rendus, et les images **antérieures à la cible** que le
//!   lecteur décode depuis l'image clé précédente sont jetées (C3).
//! - Toute faute envoie un seul `Error` typé puis arrête le processus ; le principal ne reçoit jamais de texte.
//!
//! Le processus ne lit son entrée que dans un fil dédié : un décodage ou une attente d'emplacement ne
//! l'empêche jamais de voir un seek ou la fermeture du tube.

use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use utsushi_ipc::{ErrorCode, Message, PoolInit, Role, read_message, write_message};

use crate::error::Fail;
use crate::gpu::{Gpu, Pool, Region};
use crate::handle_stream::OwnedFile;
use crate::source::{Next, Source};

/// Taille du pool (S2 : 2 bloque, 3 marche, 5 donne la marge de soumission du principal).
pub const POOL_SLOTS: usize = 5;

/// Ce que le principal demande au lancement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// LUID de l'adaptateur du principal (C12).
    pub luid: u64,
}

/// Ajoute au fichier `path` une ligne de diagnostic (code, endroit, `HRESULT` ; jamais de chemin ni de nom).
/// Écrite **avant** l'annonce d'`Error` : le principal tue le fils dès qu'il la lit.
fn write_diag(path: &std::path::Path, fail: &Fail) {
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{fail}");
    }
}

/// Pourquoi la boucle s'arrête.
#[derive(Debug)]
pub enum Exit {
    /// Le tube est fermé ou illisible : le principal est parti ou a décidé d'arrêter le fils.
    PrincipalGone,
    /// Une faute : le code a été annoncé au principal.
    Failed(Fail),
}

impl From<Fail> for Exit {
    fn from(fail: Fail) -> Exit {
        Exit::Failed(fail)
    }
}

enum Input {
    Message(Message),
    Closed,
}

/// Lit les messages du principal dans un fil. Toute erreur de lecture (trame illisible, tube fermé) ferme l'entrée.
fn spawn_reader(mut input: impl Read + Send + 'static) -> Receiver<Input> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        loop {
            let item = match read_message(&mut input) {
                Ok(Some(message)) => Input::Message(message),
                Ok(None) | Err(_) => Input::Closed,
            };
            let last = matches!(item, Input::Closed);
            if sender.send(item).is_err() || last {
                return;
            }
        }
    });
    receiver
}

/// Sert un principal jusqu'à sa fermeture ou à la première faute (annoncée par `Error` avant de revenir).
pub fn run(
    config: Config,
    diag: Option<&std::path::Path>,
    input: impl Read + Send + 'static,
    output: &mut impl Write,
) -> Result<(), Exit> {
    let mut decoder = Decoder { output, input: spawn_reader(input), luid: config.luid, active: None };
    let result = decoder.serve();
    if let Err(Exit::Failed(fail)) = &result {
        if let Some(path) = diag {
            write_diag(path, fail);
        }
        // Au mieux : si le tube est déjà fermé, le principal sait déjà.
        let _ = write_message(decoder.output, &Message::Error { code: fail.code });
    }
    drop(decoder.active.take());
    result
}

struct Decoder<'a, W: Write> {
    output: &'a mut W,
    input: Receiver<Input>,
    luid: u64,
    active: Option<Active>,
}

/// Tout ce qui existe une fois le premier `Open` traité. L'ordre des champs est l'ordre de libération :
/// le lecteur d'abord, puis le pool, puis le GPU.
struct Active {
    source: Option<Source>,
    pool: Pool,
    gpu: Gpu,
    file: Arc<OwnedFile>,
    /// Valeur de la poignée du fichier dans ce processus : tout seek doit la répéter.
    file_handle: u64,
    epoch: u32,
    /// Position demandée par le dernier `Open` : les images antérieures sont jetées.
    start_us: i64,
    region: Region,
    /// `true` : l'emplacement est libre (rendu par le principal).
    free: [bool; POOL_SLOTS],
    fence_value: u64,
}

impl Active {
    fn first_free_slot(&self) -> Option<usize> {
        self.free.iter().position(|free| *free)
    }
}

impl<W: Write> Decoder<'_, W> {
    fn serve(&mut self) -> Result<(), Exit> {
        match self.input.recv() {
            Ok(Input::Message(Message::Hello { role: Role::Main })) => {}
            Ok(Input::Message(_)) => return Err(Fail::new(ErrorCode::Internal, "handshake expected").into()),
            Ok(Input::Closed) | Err(_) => return Err(Exit::PrincipalGone),
        }
        self.send(&Message::Hello { role: Role::Decode })?;
        loop {
            let can_decode = self.active.as_ref().is_some_and(|a| a.source.is_some() && a.first_free_slot().is_some());
            let next = if can_decode {
                match self.input.try_recv() {
                    Ok(item) => Some(item),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return Err(Exit::PrincipalGone),
                }
            } else {
                Some(self.input.recv().map_err(|_| Exit::PrincipalGone)?)
            };
            match next {
                Some(Input::Message(message)) => self.handle(message)?,
                Some(Input::Closed) => return Err(Exit::PrincipalGone),
                None => {}
            }
            if self.active.as_ref().is_some_and(|a| a.source.is_some() && a.first_free_slot().is_some()) {
                self.step()?;
            }
        }
    }

    fn send(&mut self, message: &Message) -> Result<(), Exit> {
        write_message(self.output, message).map(drop).map_err(|_| Exit::PrincipalGone)
    }

    fn handle(&mut self, message: Message) -> Result<(), Exit> {
        match message {
            Message::Open { epoch, file_handle, start_us } => self.open(epoch, file_handle, start_us),
            Message::FrameRelease { epoch, slot, .. } => {
                // Une libération d'une époque périmée (images en route au moment d'un seek) est sans objet :
                // le seek a déjà rendu tous les emplacements.
                if let Some(active) = self.active.as_mut().filter(|a| a.epoch == epoch) {
                    let free = active
                        .free
                        .get_mut(slot as usize)
                        .ok_or_else(|| Fail::new(ErrorCode::Internal, "release outside the pool"))?;
                    *free = true;
                }
                Ok(())
            }
            _ => Err(Fail::new(ErrorCode::Internal, "unexpected message").into()),
        }
    }

    fn open(&mut self, epoch: u32, file_handle: u64, start_us: i64) -> Result<(), Exit> {
        let Some(active) = self.active.as_mut() else {
            return self.first_open(epoch, file_handle, start_us);
        };
        // Seek : même fichier, époque strictement supérieure (le principal le garantit ; on le revérifie).
        if file_handle != active.file_handle || epoch <= active.epoch {
            return Err(Fail::new(ErrorCode::Internal, "seek does not follow the contract").into());
        }
        // Libérer le lecteur avant d'en ouvrir un autre : un seul décodeur vivant à la fois.
        active.source = None;
        active.free = [true; POOL_SLOTS];
        active.epoch = epoch;
        active.start_us = start_us;
        let source = Source::open(&active.file, &active.gpu, start_us)?;
        if !source.is_past_end() && source.info().display != active.region {
            return Err(Fail::new(ErrorCode::UnsupportedFormat, "frame size changed after seek").into());
        }
        active.source = Some(source);
        Ok(())
    }

    fn first_open(&mut self, epoch: u32, file_handle: u64, start_us: i64) -> Result<(), Exit> {
        let file = OwnedFile::adopt(file_handle)?;
        let gpu = Gpu::new(self.luid)?;
        let source = Source::open(&file, &gpu, start_us)?;
        let info = source.info().clone();
        let pool = gpu.create_pool(info.display.width, info.display.height, POOL_SLOTS)?;
        let init = PoolInit {
            epoch,
            luid: gpu.luid(),
            width: pool.width,
            height: pool.height,
            matrix: info.matrix,
            full_range: info.full_range,
            handles: pool.handle_values(),
            fence: pool.fence_handle_value(),
            decoder: info.decoder,
        };
        let message = Message::PoolInit(init);
        message.validate().map_err(|_| Fail::new(ErrorCode::UnsupportedFormat, "pool announcement out of bounds"))?;
        self.send(&message)?;
        self.active = Some(Active {
            source: Some(source),
            pool,
            gpu,
            file,
            file_handle,
            epoch,
            start_us,
            region: info.display,
            free: [true; POOL_SLOTS],
            fence_value: 0,
        });
        Ok(())
    }

    /// Lit un échantillon et, si c'est une image à afficher, la copie dans un emplacement libre et l'annonce.
    fn step(&mut self) -> Result<(), Exit> {
        let Some(active) = self.active.as_mut() else { return Ok(()) };
        let Some(source) = active.source.as_mut() else { return Ok(()) };
        match source.read_next()? {
            Next::Gap => Ok(()),
            Next::EndOfStream => {
                let epoch = active.epoch;
                // Plus rien à lire : le lecteur est libéré sans attendre le prochain seek.
                active.source = None;
                self.send(&Message::Eos { epoch })
            }
            Next::Frame(frame) => {
                // Image antérieure à la cible d'un seek (le lecteur repart de l'image clé précédente) : jetée (C3).
                if frame.pts_us < active.start_us {
                    return Ok(());
                }
                let slot = active.first_free_slot().ok_or_else(|| Fail::new(ErrorCode::Internal, "no free slot"))?;
                let (texture, subresource) = frame.texture(active.region)?;
                active.fence_value += 1;
                active.gpu.copy_and_signal(
                    &active.pool,
                    slot,
                    &texture,
                    subresource,
                    active.region,
                    active.fence_value,
                )?;
                active.free[slot] = false;
                let message = Message::FrameReady {
                    epoch: active.epoch,
                    slot: slot as u32,
                    fence_val: active.fence_value,
                    pts_us: frame.pts_us,
                };
                message.validate().map_err(|_| Fail::new(ErrorCode::CorruptMedia, "timestamp out of bounds"))?;
                self.send(&message)
            }
        }
    }
}
