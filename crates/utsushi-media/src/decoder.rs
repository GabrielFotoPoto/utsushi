//! La boucle du processus de décodage : poignée de main, `Open`, `Seek`, `PoolInit`, `FrameReady`,
//! `FrameRelease`, `Eos` et `Error` du contrat de `utsushi-ipc` (version 2).
//!
//! - L'unique `Open` ouvre le GPU (LUID), le lecteur et le pool, puis annonce le pool **une seule fois**. Un second
//!   `Open` est une faute du principal.
//! - Un seek est un `Seek` d'époque supérieure. Le lecteur est **recréé** (fuite de `SetCurrentPosition`), tous les
//!   emplacements sont rendus. En mode `Precise`, les images **antérieures à la cible** que le lecteur décode depuis
//!   l'image clé précédente sont jetées (C3) ; en mode `Keyframe`, la première image livrée est cette image clé.
//! - `Step` (2.9) fait décoder **une** image puis s'arrête en attendant un autre `Step` ou un `Seek` ; à la fin du
//!   flux, un `Step` est sans effet ni erreur (C67) ; hors séquence (avant `Open`, ou d'une autre époque), c'est une
//!   faute (`Error(Internal)` puis arrêt, C69).
//! - `Rate` est réservé : réponse `Error(NotSupported)` puis arrêt, comme toute faute. `Stats` (2.16) répond
//!   `StatsReply` avec le débit vidéo déclaré par le conteneur (`0` si inconnu, C75).
//! - Toute faute envoie un seul `Error` typé puis arrête le processus ; le principal ne reçoit jamais de texte.
//!
//! Le processus ne lit son entrée que dans un fil dédié : un décodage ou une attente d'emplacement ne
//! l'empêche jamais de voir un seek ou la fermeture du tube.

use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use utsushi_ipc::{ErrorCode, Message, PixelFormat, PoolInit, Role, SeekMode, read_message, write_message};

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
/// Compilée uniquement sous la fonctionnalité de développement `dev-diag` (CD12).
#[cfg(feature = "dev-diag")]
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

/// Seuil d'horodatage sous lequel les images d'un seek sont jetées : la cible en mode précis, aucun seuil sur image clé.
pub fn discard_threshold(mode: SeekMode, target_us: i64) -> i64 {
    match mode {
        SeekMode::Precise => target_us,
        SeekMode::Keyframe => i64::MIN,
    }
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
        #[cfg(feature = "dev-diag")]
        if let Some(path) = diag {
            write_diag(path, fail);
        }
        #[cfg(not(feature = "dev-diag"))]
        let _ = diag;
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
    epoch: u32,
    /// Les images dont l'horodatage est inférieur sont jetées : la cible d'un `Open` ou d'un `Seek` précis, ou
    /// `i64::MIN` (rien n'est jeté) pour un `Seek` sur image clé.
    discard_before_us: i64,
    region: Region,
    /// `true` : l'emplacement est libre (rendu par le principal).
    free: [bool; POOL_SLOTS],
    fence_value: u64,
    /// Combien d'images produire avant de s'arrêter : `None` en lecture libre, `Some(n)` en mode image par image (`Step`).
    budget: Option<u32>,
}

impl Active {
    fn first_free_slot(&self) -> Option<usize> {
        self.free.iter().position(|free| *free)
    }

    fn can_decode(&self) -> bool {
        self.source.is_some() && self.first_free_slot().is_some() && self.budget != Some(0)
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
            let can_decode = self.active.as_ref().is_some_and(Active::can_decode);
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
            if self.active.as_ref().is_some_and(Active::can_decode) {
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
            Message::Seek { epoch, mode, target_us } => self.seek(epoch, mode, target_us),
            Message::Step { epoch } => self.step_one(epoch),
            // Réservé (2.14) : pas encore exécuté, et le dire vaut mieux que de l'ignorer.
            Message::Rate { .. } => Err(Fail::new(ErrorCode::NotSupported, "reserved message").into()),
            Message::Stats { epoch } => self.stats(epoch),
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

    /// L'unique `Open` de la session : un second est hors contrat (le principal n'en envoie pas, on le revérifie).
    fn open(&mut self, epoch: u32, file_handle: u64, start_us: i64) -> Result<(), Exit> {
        if self.active.is_some() {
            return Err(Fail::new(ErrorCode::Internal, "open after the first open").into());
        }
        self.first_open(epoch, file_handle, start_us)
    }

    /// Seek : époque strictement supérieure, après l'annonce du pool (le principal le garantit ; on le revérifie).
    fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), Exit> {
        let Some(active) = self.active.as_mut() else {
            return Err(Fail::new(ErrorCode::Internal, "seek before open").into());
        };
        if epoch <= active.epoch {
            return Err(Fail::new(ErrorCode::Internal, "seek epoch does not increase").into());
        }
        active.free = [true; POOL_SLOTS];
        active.epoch = epoch;
        active.discard_before_us = discard_threshold(mode, target_us);
        let reused = match active.source.as_mut() {
            Some(source) => source.seek_in_place(&active.gpu, target_us)?,
            None => false,
        };
        if reused {
            if let Some(source) = active.source.as_ref()
                && !source.is_past_end()
                && source.info().display != active.region
            {
                return Err(Fail::new(ErrorCode::UnsupportedFormat, "frame size changed after seek").into());
            }
        } else {
            // Libérer le lecteur avant d'en ouvrir un autre : un seul décodeur vivant à la fois.
            active.source = None;
            let source = Source::open(&active.file, &active.gpu, target_us)?;
            if !source.is_past_end() && source.info().display != active.region {
                return Err(Fail::new(ErrorCode::UnsupportedFormat, "frame size changed after seek").into());
            }
            active.source = Some(source);
        }
        active.budget = None;
        Ok(())
    }

    /// Image par image (2.9, C66 à C69) : après l'`Open` et sous l'époque courante, autorise la production d'**une**
    /// image puis s'arrête. À la fin du flux (`active.source` est déjà libéré), rien ne change et aucune erreur n'est
    /// annoncée (C67).
    fn step_one(&mut self, epoch: u32) -> Result<(), Exit> {
        let Some(active) = self.active.as_mut() else {
            return Err(Fail::new(ErrorCode::Internal, "step before open").into());
        };
        if epoch != active.epoch {
            return Err(Fail::new(ErrorCode::Internal, "step epoch mismatch").into());
        }
        if active.source.is_some() {
            active.budget = Some(active.budget.unwrap_or(0).saturating_add(1));
        }
        Ok(())
    }

    /// Stats (2.16) : répond le débit vidéo déclaré par le conteneur, `0` si le flux ne le dit pas (C75). Une fin de
    /// flux (lecteur libéré) répond aussi `0` : il n'y a plus de débit à montrer.
    fn stats(&mut self, epoch: u32) -> Result<(), Exit> {
        let Some(active) = self.active.as_ref() else {
            return Err(Fail::new(ErrorCode::Internal, "stats before open").into());
        };
        if epoch != active.epoch {
            return Err(Fail::new(ErrorCode::Internal, "stats epoch mismatch").into());
        }
        let video_bitrate_bps = active.source.as_ref().map_or(0, |source| source.info().video_bitrate_bps);
        self.send(&Message::StatsReply { epoch, video_bitrate_bps, audio_bitrate_bps: 0 })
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
            // Le pool est fait de textures NV12 (`Gpu::create_pool`) : c'est le format annoncé, quel que soit le fichier.
            pixel_format: PixelFormat::Nv12,
            sar: info.sar,
            rotation: info.rotation,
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
            epoch,
            discard_before_us: start_us,
            region: info.display,
            free: [true; POOL_SLOTS],
            fence_value: 0,
            budget: None,
        });
        Ok(())
    }

    /// Lit un échantillon et, si c'est une image à afficher, la copie dans un emplacement libre et l'annonce.
    fn step(&mut self) -> Result<(), Exit> {
        let Some(active) = self.active.as_mut() else { return Ok(()) };
        let Some(source) = active.source.as_mut() else { return Ok(()) };
        match source.read_next(&active.gpu)? {
            Next::Gap => Ok(()),
            Next::EndOfStream => {
                let epoch = active.epoch;
                // Plus rien à lire : le lecteur est libéré sans attendre le prochain seek.
                active.source = None;
                active.budget = None;
                self.send(&Message::Eos { epoch })
            }
            Next::Frame(frame) => {
                // Image antérieure à la cible d'un seek (le lecteur repart de l'image clé précédente) : jetée (C3).
                if frame.pts_us < active.discard_before_us {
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
                if let Some(remaining) = active.budget.as_mut() {
                    *remaining = remaining.saturating_sub(1);
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_seek_mode_when_the_threshold_is_chosen_then_precise_keeps_the_target_and_keyframe_discards_nothing() {
        assert_eq!(discard_threshold(SeekMode::Precise, 90_000_000), 90_000_000);
        assert_eq!(discard_threshold(SeekMode::Keyframe, 90_000_000), i64::MIN);
        assert!((-7_000_000..=7_000_000).all(|pts| pts >= discard_threshold(SeekMode::Keyframe, 5)));
    }

    #[cfg(feature = "dev-diag")]
    #[test]
    fn cd6_diag_file_output_never_contains_username_or_paths() {
        let diag_path = std::env::temp_dir().join(format!("ZZ-TEST-cd6-diag-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&diag_path);
        let fail = Fail {
            code: ErrorCode::DecoderFailed,
            at: "read_sample",
            hresult: Some(windows::Win32::Foundation::ERROR_ACCESS_DENIED.to_hresult().0),
        };
        write_diag(&diag_path, &fail);
        let content = std::fs::read_to_string(&diag_path).expect("lecture --diag");
        let _ = std::fs::remove_file(&diag_path);

        assert!(content.contains("code=DecoderFailed"), "CD6 : champ code attendu dans --diag");
        assert!(content.contains("at=read_sample"), "CD6 : champ at attendu dans --diag");
        assert!(!content.contains('\\'), "CD6 : separateur de chemin dans --diag");
        assert!(!content.contains(":/"), "CD6 : chemin dans --diag");

        let lower = content.to_ascii_lowercase();
        for var in ["USERNAME", "LOCALAPPDATA", "USERPROFILE"] {
            if let Ok(val) = std::env::var(var) {
                let needle = val.to_ascii_lowercase();
                if !needle.is_empty() {
                    assert!(!lower.contains(&needle), "CD6 : fuite d'environnement dans la sortie --diag");
                }
            }
        }
    }
}
