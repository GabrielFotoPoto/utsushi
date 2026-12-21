//! Fils d'analyse en lecture continue (`--demux-stream`) : il sonde le fichier, puis envoie ses paquets directement au
//! fils de décodage tant que le principal ne l'arrête pas.

use std::fs::File;
use std::time::Duration;

use utsushi_ipc::{IpcError, Kind, Message, SeekMode, State};

use super::child::{Child, Event, SendError};
use super::launcher::{ChildSpec, Launcher, SpawnError};
use super::packets::PacketEnd;
use super::profile::ChildRole;
use crate::failure::Failure;
use crate::watchdog::Timeouts;

/// Le fils d'analyse d'une lecture. Mêmes règles que [`Child`], plus les déplacements dans le fichier après la sonde.
#[derive(Debug)]
pub struct DemuxChild {
    child: Child,
    epoch: u32,
}

impl Launcher {
    /// Lance le fils d'analyse et lui remet son extrémité de la liaison, dont l'autre va au fils de décodage
    /// ([`Child::open_packets`]). `spec.args` porte `--demux-stream`.
    pub fn supervise_demux(
        &self,
        spec: &ChildSpec,
        packets: PacketEnd,
        timeouts: Timeouts,
    ) -> Result<DemuxChild, SpawnError> {
        if spec.role != ChildRole::Analyze {
            return Err(SpawnError::InvalidExecutable);
        }
        let child = self.supervise_with(spec, timeouts, |process| process.send_packets(packets))?;
        Ok(DemuxChild { child, epoch: 0 })
    }
}

impl DemuxChild {
    pub fn pid(&self) -> i32 {
        self.child.pid()
    }

    pub fn is_running(&self) -> bool {
        self.child.is_running()
    }

    /// Voir [`Child::has_exited`].
    pub fn has_exited(&self) -> bool {
        self.child.has_exited()
    }

    pub fn failure(&self) -> Option<&Failure> {
        self.child.failure()
    }

    /// Voir [`Child::open`].
    pub fn open(&mut self, file: &File, epoch: u32, start_us: i64) -> Result<(), SendError> {
        self.child.open(file, epoch, start_us)?;
        self.epoch = epoch;
        Ok(())
    }

    /// Déplace la lecture, une fois la sonde reçue, sous une époque strictement supérieure.
    pub fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), SendError> {
        self.child.check_running()?;
        let state = self.child.session().state();
        // Pour la session, l'analyse finit avec la sonde ; ce fils continue, sans rien répondre d'autre qu'une erreur.
        if state != State::Done {
            return Err(SendError::Refused(IpcError::OutOfSequence { message: Kind::Seek, state }));
        }
        if epoch <= self.epoch {
            return Err(SendError::Refused(IpcError::EpochNotIncreasing { current: self.epoch, got: epoch }));
        }
        let message = Message::Seek { epoch, mode, target_us };
        message.validate().map_err(SendError::Refused)?;
        self.child.post(&message)?;
        self.epoch = epoch;
        Ok(())
    }

    /// Voir [`Child::next_event`]. Une fin normale du fils est un `Failed(Failure::Exited(0))`.
    pub fn next_event(&mut self, wait: Duration) -> Option<Event> {
        self.child.next_event(wait)
    }

    pub fn stop(&mut self) {
        self.child.stop();
    }
}
