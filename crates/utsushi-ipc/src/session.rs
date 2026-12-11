//! Automate d'états de la session entre le principal et un fils (analyse ou décodage).
//!
//! Il est tenu par le principal, qui y fait passer chaque message qu'il envoie ([`Session::send`]) et
//! chaque message qu'il reçoit ([`Session::receive`]). Un message valide mais hors séquence est refusé ;
//! après un refus à la réception, la session est fermée et l'appelant arrête le fils (C15).
//!
//! Déroulement d'un décodeur : `Hello` (principal), `Hello` (fils), `Open`, `PoolInit`, puis des
//! `FrameReady` et des `FrameRelease`, `Eos`. Un seek est un nouvel `Open` (même poignée, époque
//! supérieure) : les emplacements sont rendus et les messages de l'ancienne époque encore en route
//! sont jetés ([`Verdict::Stale`]). Un analyseur : `Hello`, `Hello`, `Open`, `Probe`.

use crate::error::IpcError;
use crate::limits::{MAX_POOL_SLOTS, MAX_STALE_MESSAGES};
use crate::message::{Kind, Message, Role};

/// Le fils que la session surveille.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Peer {
    Analyze,
    Decode,
}

impl Peer {
    fn role(self) -> Role {
        match self {
            Peer::Analyze => Role::Analyze,
            Peer::Decode => Role::Decode,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Le principal n'a pas encore envoyé sa poignée de main.
    AwaitMainHello,
    AwaitPeerHello,
    /// Poignées de main échangées, aucun `Open` envoyé.
    Idle,
    /// Analyse : `Open` envoyé, la sonde est attendue.
    AwaitProbe,
    /// Analyse : sonde reçue, session terminée.
    Done,
    /// Décodage : `Open` envoyé, le pool est attendu.
    AwaitPoolInit,
    Streaming,
    /// Décodage : `Eos` reçu pour l'époque courante (le principal peut encore rendre des emplacements).
    EndOfStream,
    /// Erreur du fils ou violation : plus aucun message ne passe.
    Closed,
}

/// Sort d'un message reçu et accepté.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// À traiter.
    Deliver,
    /// Message d'une époque antérieure (déjà en route au moment d'un seek) : à jeter sans effet.
    Stale,
}

#[derive(Debug, Clone)]
pub struct Session {
    peer: Peer,
    state: State,
    epoch: Option<u32>,
    file_handle: u64,
    pool_len: usize,
    /// Pour chaque emplacement tenu par le principal : la fence de l'image annoncée.
    held: [Option<u64>; MAX_POOL_SLOTS],
    last_fence: u64,
    stale: u32,
}

impl Session {
    pub fn new(peer: Peer) -> Session {
        Session {
            peer,
            state: State::AwaitMainHello,
            epoch: None,
            file_handle: 0,
            pool_len: 0,
            held: [None; MAX_POOL_SLOTS],
            last_fence: 0,
            stale: 0,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// Époque du dernier `Open` accepté.
    pub fn epoch(&self) -> Option<u32> {
        self.epoch
    }

    pub fn pool_len(&self) -> usize {
        self.pool_len
    }

    /// Nombre d'emplacements que le principal tient (images reçues et pas encore rendues).
    pub fn held_count(&self) -> usize {
        self.held.iter().flatten().count()
    }

    /// Ferme la session. À appeler quand `read_message` échoue (longueur, étiquette, troncature, rupture
    /// du tube) : toute erreur de décodage arrête le fils (C15), comme un refus de `receive`.
    pub fn close(&mut self) {
        self.state = State::Closed;
    }

    /// Message du principal vers le fils. Un refus ne change rien et le message ne doit pas être émis.
    pub fn send(&mut self, msg: &Message) -> Result<(), IpcError> {
        if self.state == State::Closed {
            return Err(IpcError::SessionClosed);
        }
        msg.validate()?;
        match msg {
            Message::Hello { role: Role::Main } if self.state == State::AwaitMainHello => {
                self.state = State::AwaitPeerHello;
                Ok(())
            }
            Message::Open { epoch, file_handle, .. } => self.send_open(*epoch, *file_handle),
            Message::FrameRelease { epoch, slot, fence_val } => self.send_release(*epoch, *slot, *fence_val),
            Message::Hello { role: Role::Main } => Err(self.out_of_sequence(msg)),
            Message::Hello { .. }
            | Message::Probe(_)
            | Message::PoolInit(_)
            | Message::FrameReady { .. }
            | Message::Eos { .. }
            | Message::Error { .. } => Err(IpcError::WrongDirection(msg.kind())),
        }
    }

    /// Message du fils vers le principal. Une erreur ferme la session : l'appelant arrête le fils.
    pub fn receive(&mut self, msg: &Message) -> Result<Verdict, IpcError> {
        if self.state == State::Closed {
            return Err(IpcError::SessionClosed);
        }
        let result = msg.validate().and_then(|()| self.receive_checked(msg));
        if result.is_err() {
            self.state = State::Closed;
        }
        result
    }

    fn receive_checked(&mut self, msg: &Message) -> Result<Verdict, IpcError> {
        match msg {
            Message::Error { .. } => {
                self.state = State::Closed;
                Ok(Verdict::Deliver)
            }
            Message::Hello { role } if self.state == State::AwaitPeerHello => {
                if *role != self.peer.role() {
                    return Err(IpcError::RoleMismatch);
                }
                self.state = State::Idle;
                Ok(Verdict::Deliver)
            }
            Message::Probe(_) if self.peer == Peer::Analyze && self.state == State::AwaitProbe => {
                self.state = State::Done;
                Ok(Verdict::Deliver)
            }
            Message::PoolInit(pool) if self.peer == Peer::Decode && self.state == State::AwaitPoolInit => {
                let current = self.epoch.unwrap_or_default();
                if pool.epoch != current {
                    return Err(IpcError::EpochMismatch { expected: current, got: pool.epoch });
                }
                self.pool_len = pool.handles.len();
                self.state = State::Streaming;
                Ok(Verdict::Deliver)
            }
            Message::FrameReady { epoch, slot, fence_val, .. } if self.is_streaming() => {
                if self.is_stale(*epoch)? {
                    return self.count_stale();
                }
                self.accept_frame(*slot, *fence_val)
            }
            Message::Eos { epoch } if self.is_streaming() => {
                if self.is_stale(*epoch)? {
                    return self.count_stale();
                }
                if self.state == State::EndOfStream {
                    return Err(self.out_of_sequence(msg));
                }
                self.state = State::EndOfStream;
                Ok(Verdict::Deliver)
            }
            Message::Open { .. } | Message::FrameRelease { .. } => Err(IpcError::WrongDirection(msg.kind())),
            _ => Err(self.out_of_sequence(msg)),
        }
    }

    fn is_streaming(&self) -> bool {
        matches!(self.state, State::Streaming | State::EndOfStream)
    }

    /// `Ok(true)` : époque antérieure ; `Ok(false)` : époque courante ; erreur : époque postérieure.
    fn is_stale(&self, epoch: u32) -> Result<bool, IpcError> {
        let current = self.epoch.unwrap_or_default();
        match epoch.cmp(&current) {
            std::cmp::Ordering::Less => Ok(true),
            std::cmp::Ordering::Equal => Ok(false),
            std::cmp::Ordering::Greater => Err(IpcError::EpochFromFuture { current, got: epoch }),
        }
    }

    fn count_stale(&mut self) -> Result<Verdict, IpcError> {
        self.stale += 1;
        if self.stale > MAX_STALE_MESSAGES {
            return Err(IpcError::StaleFlood);
        }
        Ok(Verdict::Stale)
    }

    fn accept_frame(&mut self, slot: u32, fence_val: u64) -> Result<Verdict, IpcError> {
        if self.state == State::EndOfStream {
            return Err(IpcError::OutOfSequence { message: Kind::FrameReady, state: self.state });
        }
        let entry = self.held.get_mut(slot as usize).filter(|_| (slot as usize) < self.pool_len);
        let Some(entry) = entry else {
            return Err(IpcError::SlotOutOfPool { slot, pool_len: self.pool_len });
        };
        if entry.is_some() {
            return Err(IpcError::SlotBusy(slot));
        }
        if fence_val <= self.last_fence {
            return Err(IpcError::FenceRegression { last: self.last_fence, got: fence_val });
        }
        *entry = Some(fence_val);
        self.last_fence = fence_val;
        Ok(Verdict::Deliver)
    }

    fn send_open(&mut self, epoch: u32, file_handle: u64) -> Result<(), IpcError> {
        match self.state {
            State::Idle => {
                self.epoch = Some(epoch);
                self.file_handle = file_handle;
                self.state = if self.peer == Peer::Analyze { State::AwaitProbe } else { State::AwaitPoolInit };
                Ok(())
            }
            State::Streaming | State::EndOfStream => {
                let current = self.epoch.unwrap_or_default();
                if epoch <= current {
                    return Err(IpcError::EpochNotIncreasing { current, got: epoch });
                }
                if file_handle != self.file_handle {
                    return Err(IpcError::DifferentFile);
                }
                self.epoch = Some(epoch);
                // Les emplacements sont rendus sans `FrameRelease` : le principal doit avoir cessé de lire
                // les textures tenues avant d'émettre cet `Open` (à respecter par le rendu, sous-lot 1.6).
                self.held = [None; MAX_POOL_SLOTS];
                self.stale = 0;
                self.state = State::Streaming;
                Ok(())
            }
            state => Err(IpcError::OutOfSequence { message: Kind::Open, state }),
        }
    }

    fn send_release(&mut self, epoch: u32, slot: u32, fence_val: u64) -> Result<(), IpcError> {
        if !self.is_streaming() {
            return Err(IpcError::OutOfSequence { message: Kind::FrameRelease, state: self.state });
        }
        let current = self.epoch.unwrap_or_default();
        if epoch != current {
            return Err(IpcError::EpochMismatch { expected: current, got: epoch });
        }
        if slot as usize >= self.pool_len {
            return Err(IpcError::SlotOutOfPool { slot, pool_len: self.pool_len });
        }
        match self.held[slot as usize] {
            None => Err(IpcError::SlotNotHeld(slot)),
            Some(held_fence) if held_fence != fence_val => Err(IpcError::FenceMismatch { slot }),
            Some(_) => {
                self.held[slot as usize] = None;
                Ok(())
            }
        }
    }

    fn out_of_sequence(&self, msg: &Message) -> IpcError {
        IpcError::OutOfSequence { message: msg.kind(), state: self.state }
    }
}
