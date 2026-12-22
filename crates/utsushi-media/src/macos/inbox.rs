//! Ce que le fils reçoit : messages du principal et paquets du fils d'analyse, lus chacun par un fil d'exécution.
//!
//! Mêmes bornes et mêmes règles d'époque que `packet_bridge.rs` (Windows), en Rust sûr : un message d'une époque
//! abandonnée par un `Seek` est écarté dès sa lecture, sans prendre de place ni rendre de crédit.

use std::collections::VecDeque;
use std::io::{self, BufReader, Read};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use utsushi_ipc::packet::{
    MAX_PACKET_QUEUE_BYTES, MAX_PACKET_QUEUE_ITEMS, MAX_VIDEO_PACKET_LEN, PacketError, PacketMessage,
    nal_length_size_from_codec_private, read_packet_message_with_scratch_budget,
};
use utsushi_ipc::{Message, read_message};

/// Trames de contrôle (`Hello`, `Eos`, `Cancel`, `Error`) en file au plus.
const MAX_CONTROL_ITEMS: usize = 8;
/// Attente du `Seek` quand les paquets de sa nouvelle époque arrivent avant lui : les deux tubes sont indépendants.
const FUTURE_EPOCH_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) struct Packet {
    pub message: PacketMessage,
    /// Octets à rendre en crédit ; `None` pour une trame qui n'en consomme pas.
    pub credit: Option<usize>,
    received_at: Instant,
}

pub(super) enum Event {
    /// `None` : le principal est parti.
    Control(Option<Message>),
    Packet(Packet),
    /// Le canal de paquets est fermé : l'autre fils est parti.
    Closed,
    Refused(PacketError),
    /// Aucun paquet dans le délai.
    Silent,
    /// Des paquets d'une époque que le principal n'a jamais demandée.
    UnexpectedEpoch,
}

#[derive(Default)]
struct State {
    control: VecDeque<Option<Message>>,
    packets: VecDeque<Packet>,
    items: usize,
    bytes: usize,
    /// Messages et octets écartés depuis le dernier `Seek`, bornés comme la file.
    stale_items: usize,
    stale_bytes: usize,
    epoch: u32,
    /// Fin du canal de paquets, une fois la file vidée ; `None` pour une fermeture.
    end: Option<Option<PacketError>>,
    stopped: bool,
}

fn epoch_of(message: &PacketMessage) -> Option<u32> {
    match message {
        PacketMessage::StreamInit(init) => Some(init.epoch),
        PacketMessage::VideoPacket(packet) => Some(packet.epoch),
        PacketMessage::Eos { epoch } => Some(*epoch),
        _ => None,
    }
}

fn is_counted(message: &PacketMessage) -> bool {
    matches!(message, PacketMessage::StreamInit(_) | PacketMessage::VideoPacket(_))
}

impl State {
    fn admit(&mut self, message: PacketMessage) -> Result<(), PacketError> {
        let bytes = message.queued_bytes();
        if epoch_of(&message).is_some_and(|epoch| epoch < self.epoch) {
            self.stale_items += 1;
            self.stale_bytes += bytes;
            if self.stale_items > MAX_PACKET_QUEUE_ITEMS || self.stale_bytes > MAX_PACKET_QUEUE_BYTES {
                return Err(PacketError::QueueLimitExceeded {
                    queued_packets: self.stale_items,
                    queued_bytes: self.stale_bytes,
                });
            }
            return Ok(());
        }
        let counted = is_counted(&message);
        if counted {
            self.items += 1;
            self.bytes += bytes;
        } else if self.packets.len() - self.items >= MAX_CONTROL_ITEMS {
            return Err(PacketError::QueueLimitExceeded {
                queued_packets: self.packets.len(),
                queued_bytes: self.bytes,
            });
        }
        self.packets.push_back(Packet { message, credit: counted.then_some(bytes), received_at: Instant::now() });
        Ok(())
    }

    fn pop(&mut self) -> Option<Packet> {
        let packet = self.packets.pop_front()?;
        if let Some(bytes) = packet.credit {
            self.items -= 1;
            self.bytes -= bytes;
        }
        Some(packet)
    }

    /// Place libre de la file, en messages et en octets.
    fn room(&self) -> (usize, usize) {
        (MAX_PACKET_QUEUE_ITEMS.saturating_sub(self.items), MAX_PACKET_QUEUE_BYTES.saturating_sub(self.bytes))
    }

    /// Passe à l'époque `epoch` : écarte les paquets plus anciens et rend la place libre.
    fn advance(&mut self, epoch: u32) -> (usize, usize) {
        self.epoch = epoch;
        (self.stale_items, self.stale_bytes) = (0, 0);
        self.packets.retain(|packet| epoch_of(&packet.message).is_none_or(|of| of >= epoch));
        let credits = self.packets.iter().filter_map(|packet| packet.credit);
        (self.items, self.bytes) = credits.fold((0, 0), |(items, bytes), credit| (items + 1, bytes + credit));
        self.room()
    }

    /// Depuis quand le prochain paquet attend-il un `Seek` ?
    fn future_since(&self) -> Option<Instant> {
        let front = self.packets.front()?;
        epoch_of(&front.message).is_some_and(|epoch| epoch > self.epoch).then_some(front.received_at)
    }
}

pub(super) struct Inbox(Arc<(Mutex<State>, Condvar)>);

fn lock(shared: &(Mutex<State>, Condvar)) -> MutexGuard<'_, State> {
    shared.0.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Inbox {
    /// Commence à lire les messages du principal.
    pub(super) fn listen(mut control: impl Read + Send + 'static) -> Inbox {
        let shared = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let inbox = Inbox(Arc::clone(&shared));
        thread::spawn(move || {
            loop {
                let message = read_message(&mut control).unwrap_or(None);
                let last = message.is_none();
                let mut state = lock(&shared);
                state.control.push_back(message);
                shared.1.notify_one();
                if last || state.stopped {
                    return;
                }
            }
        });
        inbox
    }

    /// Commence à lire les paquets, pour l'époque `epoch`.
    pub(super) fn receive_packets(&self, input: impl Read + Send + 'static, epoch: u32) {
        lock(&self.0).epoch = epoch;
        let shared = Arc::clone(&self.0);
        thread::spawn(move || {
            let mut input = BufReader::new(input);
            // Sa capacité borne aussi la taille des paquets acceptés.
            let mut scratch = Vec::with_capacity(MAX_VIDEO_PACKET_LEN);
            let mut length_size = None;
            let end = loop {
                let room = || lock(&shared).room();
                let message = match read_packet_message_with_scratch_budget(&mut input, &mut scratch, room, length_size)
                {
                    Ok(Some(message)) => message,
                    Ok(None) => break None,
                    Err(error) if is_closed(&error) => break None,
                    Err(error) => break Some(error),
                };
                if let PacketMessage::StreamInit(init) = &message {
                    length_size = nal_length_size_from_codec_private(init.codec, &init.codec_private);
                }
                let mut state = lock(&shared);
                if state.stopped {
                    return;
                }
                if let Err(error) = state.admit(message) {
                    break Some(error);
                }
                shared.1.notify_one();
            };
            lock(&shared).end = Some(end);
            shared.1.notify_one();
        });
    }

    /// Passe à l'époque d'un `Seek` et rend la fenêtre de crédits à lui ouvrir.
    pub(super) fn advance(&self, epoch: u32) -> (usize, usize) {
        lock(&self.0).advance(epoch)
    }

    /// Un message du principal déjà arrivé.
    pub(super) fn try_control(&self) -> Option<Event> {
        lock(&self.0).control.pop_front().map(Event::Control)
    }

    /// Attend un message du principal ou, avec `silence` (début de l'attente et délai), le prochain paquet.
    pub(super) fn wait(&self, silence: Option<(Instant, Duration)>) -> Event {
        let mut state = lock(&self.0);
        loop {
            if let Some(message) = state.control.pop_front() {
                return Event::Control(message);
            }
            let future = state.future_since().map(|since| (since, FUTURE_EPOCH_TIMEOUT));
            let deadline = match (future, silence) {
                (Some(deadline), _) => Some(deadline),
                (None, Some(silence)) => {
                    if let Some(packet) = state.pop() {
                        return Event::Packet(packet);
                    }
                    match state.end.take() {
                        Some(None) => return Event::Closed,
                        Some(Some(error)) => return Event::Refused(error),
                        None => Some(silence),
                    }
                }
                (None, None) => None,
            };
            state = match deadline {
                None => self.0.1.wait(state).unwrap_or_else(PoisonError::into_inner),
                Some((since, limit)) => {
                    let left = limit.saturating_sub(since.elapsed());
                    if left.is_zero() {
                        return if future.is_some() { Event::UnexpectedEpoch } else { Event::Silent };
                    }
                    self.0.1.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0
                }
            };
        }
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        lock(&self.0).stopped = true;
    }
}

/// L'autre fils a fermé le tube, par opposition à une trame illisible.
fn is_closed(error: &PacketError) -> bool {
    use io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, UnexpectedEof};
    matches!(
        error,
        PacketError::Closed | PacketError::Io(BrokenPipe | ConnectionAborted | ConnectionReset | UnexpectedEof)
    )
}

#[cfg(test)]
mod tests {
    use utsushi_ipc::packet::{StreamInit, VideoPacket};
    use utsushi_ipc::{Codec, ColorMatrix, Rotation};

    use super::*;

    const WINDOW: (usize, usize) = (MAX_PACKET_QUEUE_ITEMS, MAX_PACKET_QUEUE_BYTES);

    fn video(epoch: u32, len: usize) -> PacketMessage {
        PacketMessage::VideoPacket(VideoPacket {
            epoch,
            pts_us: 0,
            dts_us: None,
            is_keyframe: false,
            discontinuity: false,
            data: vec![0x65; len],
        })
    }

    fn init(epoch: u32) -> PacketMessage {
        PacketMessage::StreamInit(StreamInit {
            epoch,
            codec: Codec::H264,
            width: 64,
            height: 64,
            matrix: ColorMatrix::Bt709,
            full_range: false,
            sar: None,
            rotation: Rotation::Deg0,
            codec_private: vec![1, 2, 3],
        })
    }

    #[test]
    fn a_seek_opens_the_whole_window_when_the_queue_is_full_of_old_packets() {
        let mut state = State::default();
        (0..MAX_PACKET_QUEUE_ITEMS).for_each(|_| state.admit(video(1, 1_500)).unwrap());
        assert_eq!(state.room().0, 0);
        assert_eq!(state.advance(2), WINDOW);
        assert!(state.packets.is_empty());
    }

    #[test]
    fn a_seek_keeps_the_packets_of_its_own_epoch() {
        let mut state = State::default();
        for message in [video(1, 1_000), PacketMessage::Eos { epoch: 1 }, init(2), video(2, 4_000)] {
            state.admit(message).unwrap();
        }
        assert_eq!(state.advance(2), (WINDOW.0 - 2, WINDOW.1 - 4_003));
        assert_eq!(state.pop().and_then(|packet| packet.credit), Some(3));
        assert_eq!(state.pop().and_then(|packet| packet.credit), Some(4_000));
        assert_eq!(state.room(), WINDOW);
    }

    #[test]
    fn old_packets_still_in_the_pipe_take_no_room_but_a_flood_is_refused() {
        let mut state = State::default();
        state.advance(2);
        (0..MAX_PACKET_QUEUE_ITEMS).for_each(|_| state.admit(video(1, 10)).unwrap());
        assert_eq!((state.room(), state.packets.len()), (WINDOW, 0));
        assert!(matches!(state.admit(video(1, 10)), Err(PacketError::QueueLimitExceeded { .. })));

        state.advance(3);
        (0..2).for_each(|_| state.admit(video(1, 16 << 20)).unwrap());
        assert!(matches!(state.admit(video(1, 1)), Err(PacketError::QueueLimitExceeded { .. })));
    }

    #[test]
    fn control_frames_are_bounded_too() {
        let mut state = State::default();
        (0..MAX_CONTROL_ITEMS).for_each(|_| state.admit(PacketMessage::Eos { epoch: 0 }).unwrap());
        assert!(state.admit(PacketMessage::Eos { epoch: 0 }).is_err());
        state.admit(video(0, 10)).unwrap();
    }

    #[test]
    fn silence_and_an_epoch_nobody_asked_for_are_told_apart() {
        let inbox = Inbox(Arc::default());
        let short = Duration::from_millis(20);
        assert!(matches!(inbox.wait(Some((Instant::now(), short))), Event::Silent));
        lock(&inbox.0).admit(init(1)).unwrap();
        lock(&inbox.0).packets[0].received_at = Instant::now().checked_sub(FUTURE_EPOCH_TIMEOUT).unwrap();
        assert!(matches!(inbox.wait(None), Event::UnexpectedEpoch));
        inbox.advance(1);
        assert!(matches!(inbox.wait(Some((Instant::now(), short))), Event::Packet(_)));
        lock(&inbox.0).end = Some(None);
        assert!(matches!(inbox.wait(Some((Instant::now(), short))), Event::Closed));
    }
}
