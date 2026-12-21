//! La session du fils de décodage, sans rien du système : messages du principal, paquets du fils d'analyse, ordre
//! d'affichage, emplacements du pool. Mêmes règles que le pont de Windows (`packet_bridge.rs`).

use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use utsushi_ipc::h264::MAX_REORDER;
use utsushi_ipc::packet::{PacketMessage, PacketSession, StreamInit, VideoPacket, write_packet_message};
use utsushi_ipc::{ErrorCode, Message, PoolInit, Role, SeekMode, write_message};
use utsushi_process::child_side::{FILE_FROM_CHANNEL, FileChannel};

use super::bitrate::Bitrate;
use super::inbox::{Event, Inbox, Packet};
use super::parameters::{Entry, Parameters};
use super::reorder::Reorder;
use super::video_toolbox::VideoToolbox;

/// Images tenues par le principal au plus, comme sous Windows.
const POOL_SLOTS: usize = 5;
/// Attente de l'en-tête d'une époque : le fils d'analyse peut avoir à parcourir l'index du fichier.
const INIT_TIMEOUT: Duration = Duration::from_secs(12);
const PACKET_TIMEOUT: Duration = Duration::from_secs(4);
/// Images indécodables de suite avant de renoncer. En deçà elles sont sautées : un fichier abîmé reste lisible.
const MAX_BAD_IMAGES: u32 = 30;
/// Renonce aussi après `MAX_FAILED_RESTARTS` échecs étalés sur plus de `MAX_FROZEN_US` : l'écran est figé depuis.
const MAX_FAILED_RESTARTS: u32 = 3;
const MAX_FROZEN_US: i64 = 10_000_000;

/// Pourquoi la session s'arrête.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Le principal ou le fils d'analyse est parti : rien à annoncer.
    PeerGone,
    /// Faute annoncée au principal par un `Error`.
    Failed(ErrorCode),
}

impl From<ErrorCode> for Exit {
    fn from(code: ErrorCode) -> Exit {
        Exit::Failed(code)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Undecoded {
    /// Ce paquet seul.
    Image,
    /// Le décodeur s'est arrêté : à reconfigurer, puis à reprendre sur une image clé.
    Session,
    /// Format refusé : rien de ce flux ne se décodera, sauf si l'en-tête était abîmé.
    Stream(ErrorCode),
}

impl From<ErrorCode> for Undecoded {
    /// Paramètres abîmés, ou décodeur pas encore redevenu libre : la prochaine image clé peut mieux faire.
    fn from(code: ErrorCode) -> Undecoded {
        match code {
            ErrorCode::CorruptMedia | ErrorCode::DecoderFailed => Undecoded::Session,
            code => Undecoded::Stream(code),
        }
    }
}

pub(super) trait Decoder {
    type Image;

    /// Se prépare pour `parameters` et rend les dimensions des images. `restart` : ne rien garder de ce qui précède.
    fn configure(&mut self, parameters: &Parameters, full_range: bool, restart: bool) -> Result<(u32, u32), ErrorCode>;

    /// Décode un paquet. `None` : le décodeur n'en tire aucune image.
    fn decode(&mut self, data: &[u8], pts_us: i64) -> Result<Option<Self::Image>, Undecoded>;

    /// Transmet l'image au principal, avant son `FrameReady`.
    fn share(&self, image: &Self::Image, fence_val: u64) -> io::Result<()>;
}

/// Sert le principal jusqu'à son départ ou une faute, qu'il annonce lui-même.
pub fn run(mut channel: FileChannel, input: impl Read + Send + 'static, output: impl Write) -> Exit {
    let Some(images) = channel.take_images() else { return Exit::PeerGone };
    // `move` : le canal est fermé dès la liaison reçue.
    serve(VideoToolbox::new(images), input, output, move |handle| {
        if handle != FILE_FROM_CHANNEL {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        channel.take_packets()
    })
}

fn serve<D: Decoder, R: Read + Send + 'static, P: Write>(
    decoder: D,
    input: impl Read + Send + 'static,
    mut output: impl Write,
    connect: impl FnOnce(u64) -> io::Result<(R, P)>,
) -> Exit {
    let inbox = Inbox::listen(input);
    let exit = match open(&inbox, &mut output, connect) {
        Ok((packets, epoch, start_us)) => {
            let playback = Playback::new(epoch, start_us);
            let session = PacketSession::new();
            Player { decoder, inbox, output: &mut output, packets, session, playback, stream: None, fence_val: 0 }
                .play()
        }
        Err(exit) => exit,
    };
    if let Exit::Failed(code) = exit {
        // Le principal est peut-être déjà parti.
        let _ = write_message(&mut output, &Message::Error { code });
    }
    exit
}

/// Poignée de main, puis l'unique `Open`. Rend le tube vers le fils d'analyse, l'époque et le début demandés.
fn open<R: Read + Send + 'static, P: Write>(
    inbox: &Inbox,
    output: &mut impl Write,
    connect: impl FnOnce(u64) -> io::Result<(R, P)>,
) -> Result<(P, u32, i64), Exit> {
    let next = || match inbox.wait(None) {
        Event::Control(Some(message)) => Ok(message),
        _ => Err(Exit::PeerGone),
    };
    if next()? != (Message::Hello { role: Role::Main }) {
        return Err(ErrorCode::Internal.into());
    }
    write_message(output, &Message::Hello { role: Role::Decode }).map_err(|_| Exit::PeerGone)?;
    let Message::Open { epoch, file_handle, start_us } = next()? else { return Err(ErrorCode::Internal.into()) };
    let (reader, mut packets) = connect(file_handle).map_err(|_| ErrorCode::OpenFailed)?;
    inbox.receive_packets(reader, epoch);
    // Un refus veut dire que l'autre fils est parti : la lecture le verra.
    let _ = write_packet_message(&mut packets, &PacketMessage::Hello { role: Role::Decode });
    Ok((packets, epoch, start_us))
}

/// Le flux annoncé au principal par `PoolInit`, et ses images.
struct Stream<I> {
    parameters: Parameters,
    full_range: bool,
    size: (u32, u32),
    images: Reorder<I>,
    /// Images tenues par le principal : jamais réécrites avant leur retour.
    slots: [Option<(u64, I)>; POOL_SLOTS],
    /// Une image au moins a été décodée : le flux est lisible, une faute ne vient plus que de ses données.
    has_decoded: bool,
}

impl<I> Stream<I> {
    /// Décode un paquet, avec un décodeur neuf si `is_fresh`, et suit les paramètres qu'il apporte.
    fn decode(
        &mut self,
        decoder: &mut impl Decoder<Image = I>,
        packet: &VideoPacket,
        is_fresh: bool,
    ) -> Result<(), Undecoded> {
        let updated = self.parameters.updated_by(&packet.data)?;
        if updated.is_some() || is_fresh {
            let parameters = updated.unwrap_or_else(|| self.parameters.clone());
            if decoder.configure(&parameters, self.full_range, is_fresh)? != self.size {
                return Err(Undecoded::Stream(ErrorCode::UnsupportedFormat));
            }
            self.images.grow(parameters.reorder_depth());
            self.parameters = parameters;
        }
        if let Some(image) = decoder.decode(&packet.data, packet.pts_us)? {
            self.images.push(packet.pts_us, image);
            self.has_decoded = true;
        }
        Ok(())
    }

    fn free_slot(&self) -> Option<usize> {
        self.slots.iter().position(Option::is_none)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    NotYet,
    Received,
    Announced,
}

/// État d'une époque : tout repart de zéro à chaque `Seek`.
struct Playback {
    epoch: u32,
    /// Les images plus anciennes sont décodées sans être montrées.
    show_from_us: i64,
    /// Images que `Step` autorise encore ; `None` en lecture normale.
    budget: Option<u32>,
    awaits_init: bool,
    /// Rien à décoder avant la prochaine image clé.
    needs_key: bool,
    /// Le décodeur s'est arrêté : il en faut un neuf.
    has_lost_decoder: bool,
    /// Les paquets plus anciens dépendent d'images jamais reçues.
    decodable_from_us: i64,
    last_shown_us: i64,
    /// Images de suite arrivées après leur tour.
    late_images: usize,
    end: End,
    has_received: bool,
    /// Images indécodables de suite, et l'heure de la première.
    bad_images: u32,
    failing_since_us: i64,
    waits_since: Option<Instant>,
    bitrate: Bitrate,
}

impl Playback {
    fn new(epoch: u32, show_from_us: i64) -> Playback {
        Playback {
            epoch,
            show_from_us,
            budget: None,
            awaits_init: true,
            needs_key: true,
            has_lost_decoder: false,
            decodable_from_us: i64::MIN,
            last_shown_us: i64::MIN,
            late_images: 0,
            end: End::NotYet,
            has_received: false,
            bad_images: 0,
            failing_since_us: 0,
            waits_since: None,
            bitrate: Bitrate::default(),
        }
    }

    /// Saute une image que le décodeur n'a pas su lire, tant qu'elles ne s'accumulent pas. `is_readable` : le flux a
    /// déjà donné des images, donc même un refus du format peut venir de données abîmées.
    fn skip(&mut self, cause: Undecoded, pts_us: i64, is_readable: bool) -> Result<(), Exit> {
        if self.bad_images == 0 {
            self.failing_since_us = pts_us;
        }
        self.bad_images += 1;
        let is_frozen =
            self.bad_images >= MAX_FAILED_RESTARTS && pts_us.saturating_sub(self.failing_since_us) > MAX_FROZEN_US;
        let is_refused = matches!(cause, Undecoded::Stream(_)) && !is_readable;
        if is_refused || is_frozen || self.bad_images > MAX_BAD_IMAGES {
            let code = if let Undecoded::Stream(code) = cause { code } else { ErrorCode::CorruptMedia };
            return Err(code.into());
        }
        if cause != Undecoded::Image {
            (self.needs_key, self.has_lost_decoder) = (true, true);
        }
        Ok(())
    }
}

struct Player<'a, D: Decoder, W: Write, P: Write> {
    decoder: D,
    inbox: Inbox,
    output: &'a mut W,
    packets: P,
    session: PacketSession,
    playback: Playback,
    /// `None` avant le premier en-tête.
    stream: Option<Stream<D::Image>>,
    fence_val: u64,
}

impl<D: Decoder, W: Write, P: Write> Player<'_, D, W, P> {
    fn play(mut self) -> Exit {
        loop {
            if let Err(exit) = self.advance() {
                return exit;
            }
        }
    }

    /// Une étape : un message du principal d'abord, puis une image prête, puis un paquet.
    fn advance(&mut self) -> Result<(), Exit> {
        if let Some(event) = self.inbox.try_control() {
            return self.handle(event);
        }
        let paused = self.playback.budget == Some(0);
        let ready = self.stream.as_ref().is_some_and(|stream| stream.images.next_pts().is_some());
        let has_slot = self.stream.as_ref().is_some_and(|stream| stream.free_slot().is_some());
        if ready && has_slot && !paused {
            return self.show_next();
        }
        if self.playback.end == End::Received && !ready && !paused {
            return self.announce_end();
        }
        let wants_images = self.playback.end == End::NotYet && !ready && has_slot && !paused;
        let silence = (self.playback.awaits_init || wants_images).then(|| {
            let limit = if self.playback.awaits_init { INIT_TIMEOUT } else { PACKET_TIMEOUT };
            (*self.playback.waits_since.get_or_insert_with(Instant::now), limit)
        });
        if silence.is_none() {
            self.playback.waits_since = None;
        }
        let event = self.inbox.wait(silence);
        self.handle(event)
    }

    fn handle(&mut self, event: Event) -> Result<(), Exit> {
        match event {
            Event::Control(Some(message)) => self.obey(message),
            Event::Control(None) | Event::Closed => Err(Exit::PeerGone),
            Event::Packet(packet) => self.receive(packet),
            Event::Refused(error) => Err(error.to_error_code().into()),
            Event::Silent | Event::UnexpectedEpoch => Err(ErrorCode::CorruptMedia.into()),
        }
    }

    fn send(&mut self, message: &Message) -> Result<(), Exit> {
        write_message(self.output, message).map(drop).map_err(|_| Exit::PeerGone)
    }

    /// Un refus veut dire que l'autre fils est parti : la lecture le verra.
    fn grant(&mut self, items: usize, bytes: usize) {
        if let (Ok(packets @ 1..), Ok(bytes @ 1..)) = (u32::try_from(items), u32::try_from(bytes)) {
            let credit = PacketMessage::Credit { epoch: self.playback.epoch, packets, bytes };
            let _ = write_packet_message(&mut self.packets, &credit);
        }
    }

    fn obey(&mut self, message: Message) -> Result<(), Exit> {
        let Some(stream) = &mut self.stream else { return Err(ErrorCode::Internal.into()) };
        let current = self.playback.epoch;
        match message {
            Message::Seek { epoch, mode, target_us } if epoch > current => {
                // Le principal a cessé de lire toutes ses images avant d'envoyer ce message.
                stream.slots = Default::default();
                stream.images.clear();
                self.playback = Playback::new(epoch, if mode == SeekMode::Precise { target_us } else { i64::MIN });
                let (items, bytes) = self.inbox.advance(epoch);
                self.grant(items, bytes);
                Ok(())
            }
            Message::Step { epoch } if epoch == current => {
                if self.playback.end != End::Announced {
                    self.playback.budget = Some(self.playback.budget.unwrap_or(0).saturating_add(1));
                }
                Ok(())
            }
            Message::Stats { epoch } if epoch == current => {
                let video_bitrate_bps = self.playback.bitrate.bits_per_second().unwrap_or(0);
                self.send(&Message::StatsReply { epoch, video_bitrate_bps, audio_bitrate_bps: 0 })
            }
            Message::FrameRelease { epoch, .. } if epoch < current => Ok(()),
            Message::FrameRelease { epoch, slot, fence_val } if epoch == current => {
                match stream.slots.get_mut(slot as usize) {
                    Some(held) if held.as_ref().is_some_and(|(fence, _)| *fence == fence_val) => *held = None,
                    _ => return Err(ErrorCode::Internal.into()),
                }
                Ok(())
            }
            Message::Rate { .. } => Err(ErrorCode::NotSupported.into()),
            _ => Err(ErrorCode::Internal.into()),
        }
    }

    fn receive(&mut self, packet: Packet) -> Result<(), Exit> {
        self.playback.waits_since = None;
        self.session.receive(&packet.message).map_err(|error| error.to_error_code())?;
        match packet.message {
            PacketMessage::Hello { .. } => {}
            PacketMessage::StreamInit(init) => self.begin(init)?,
            PacketMessage::VideoPacket(packet) => {
                self.playback.bitrate.add(packet.pts_us, packet.data.len());
                self.decode(&packet)?;
            }
            PacketMessage::Eos { .. } => self.finish()?,
            PacketMessage::Cancel { .. } => return Err(Exit::PeerGone),
            PacketMessage::Error { code } => return Err(code.into()),
            PacketMessage::Credit { .. } => return Err(ErrorCode::CorruptMedia.into()),
        }
        if let Some(bytes) = packet.credit {
            self.grant(1, bytes);
        }
        Ok(())
    }

    /// En-tête d'une époque. Le premier fixe le pool ; les suivants doivent annoncer le même.
    fn begin(&mut self, init: StreamInit) -> Result<(), Exit> {
        let parameters = Parameters::parse(init.codec, &init.codec_private)?;
        let changed = |stream: &Stream<D::Image>| {
            stream.parameters.codec != parameters.codec || stream.parameters.format != parameters.format
        };
        if self.stream.as_ref().is_some_and(changed) {
            return Err(ErrorCode::UnsupportedFormat.into());
        }
        self.playback.awaits_init = false;
        let configured = self.decoder.configure(&parameters, init.full_range, false);
        if let Some(stream) = &mut self.stream {
            stream.images.grow(parameters.reorder_depth());
            stream.parameters = parameters;
            return match configured {
                Ok(size) if size == stream.size => Ok(()),
                Ok(_) => Err(ErrorCode::UnsupportedFormat.into()),
                // Pas encore redevenu libre après un arrêt : la première image clé réessaiera.
                Err(ErrorCode::DecoderFailed) => {
                    self.playback.has_lost_decoder = true;
                    Ok(())
                }
                Err(code) => Err(code.into()),
            };
        }
        let size = configured?;
        let pool = Message::PoolInit(PoolInit {
            epoch: self.playback.epoch,
            luid: 0,
            width: size.0,
            height: size.1,
            matrix: init.matrix,
            full_range: init.full_range,
            pixel_format: parameters.format,
            sar: init.sar,
            rotation: init.rotation,
            // Rien à désigner ici : chaque image arrive par le port Mach.
            handles: (1..=POOL_SLOTS as u64).collect(),
            fence: POOL_SLOTS as u64 + 1,
            decoder: "VideoToolbox".into(),
        });
        pool.validate().map_err(|_| ErrorCode::UnsupportedFormat)?;
        self.stream = Some(Stream {
            images: Reorder::new(parameters.reorder_depth()),
            parameters,
            full_range: init.full_range,
            size,
            slots: Default::default(),
            has_decoded: false,
        });
        self.send(&pool)
    }

    fn decode(&mut self, packet: &VideoPacket) -> Result<(), Exit> {
        let (Some(stream), playback) = (&mut self.stream, &mut self.playback) else {
            return Err(ErrorCode::CorruptMedia.into());
        };
        playback.has_received = true;
        playback.needs_key |= packet.discontinuity;
        // Le fichier peut mal marquer ses images clés, le flux non.
        let entry = stream.parameters.entry(&packet.data);
        if playback.needs_key && !packet.is_keyframe && entry == Entry::Dependent {
            return Ok(());
        }
        if entry != Entry::Dependent {
            stream.images.flush();
        }
        let restarts = std::mem::take(&mut playback.needs_key);
        match entry {
            Entry::Clean => playback.decodable_from_us = i64::MIN,
            Entry::Broken => playback.decodable_from_us = packet.pts_us,
            Entry::Dependent if restarts => playback.decodable_from_us = packet.pts_us,
            Entry::Dependent => {}
        }
        if packet.pts_us < playback.decodable_from_us {
            return Ok(());
        }
        let has_lost_decoder = std::mem::take(&mut playback.has_lost_decoder);
        let is_fresh = has_lost_decoder || (restarts && entry == Entry::Dependent);
        match stream.decode(&mut self.decoder, packet, is_fresh) {
            Ok(()) => {
                playback.bad_images = 0;
                Ok(())
            }
            Err(cause) => {
                // Sans image de départ, les suivantes seraient refusées une à une, ou décodées d'après une autre scène.
                playback.needs_key |= restarts || entry != Entry::Dependent;
                playback.skip(cause, packet.pts_us, stream.has_decoded)
            }
        }
    }

    fn finish(&mut self) -> Result<(), Exit> {
        let is_readable = self.stream.as_ref().is_some_and(|stream| stream.has_decoded);
        if self.playback.has_received && !is_readable {
            return Err(ErrorCode::CorruptMedia.into());
        }
        if let Some(stream) = &mut self.stream {
            stream.images.flush();
        }
        self.playback.end = End::Received;
        Ok(())
    }

    fn show_next(&mut self) -> Result<(), Exit> {
        let (Some(stream), playback) = (&mut self.stream, &mut self.playback) else { return Ok(()) };
        let (Some(slot), Some((pts_us, image))) = (stream.free_slot(), stream.images.pop()) else { return Ok(()) };
        if pts_us < playback.last_shown_us {
            // Le flux réordonne plus qu'il ne l'annonce, ou une heure était trop avancée : la lecture reprend d'elle-même.
            // Sauf si l'écart est tel que l'écran resterait figé.
            stream.images.deepen();
            playback.late_images += 1;
            let is_frozen = playback.last_shown_us.saturating_sub(pts_us) > MAX_FROZEN_US;
            let is_wrong = playback.late_images > MAX_REORDER && is_frozen;
            return if is_wrong { Err(ErrorCode::CorruptMedia.into()) } else { Ok(()) };
        }
        (playback.last_shown_us, playback.late_images) = (pts_us, 0);
        if pts_us < playback.show_from_us {
            return Ok(());
        }
        self.fence_val += 1;
        let fence_val = self.fence_val;
        self.decoder.share(&image, fence_val).map_err(|_| Exit::PeerGone)?;
        stream.slots[slot] = Some((fence_val, image));
        playback.budget = playback.budget.map(|left| left.saturating_sub(1));
        let epoch = playback.epoch;
        self.send(&Message::FrameReady { epoch, slot: slot as u32, fence_val, pts_us })
    }

    fn announce_end(&mut self) -> Result<(), Exit> {
        self.playback.end = End::Announced;
        self.playback.budget = None;
        let epoch = self.playback.epoch;
        self.send(&Message::Eos { epoch })
    }
}

#[cfg(test)]
mod tests {
    use std::io::{PipeReader, PipeWriter};
    use std::thread::{self, JoinHandle};

    use utsushi_ipc::packet::{MAX_PACKET_QUEUE_BYTES, MAX_PACKET_QUEUE_ITEMS, read_packet_message};
    use utsushi_ipc::{Codec, ColorMatrix, PixelFormat, Rotation, read_message};

    use super::*;

    const SPS: [u8; 9] = [0x67, 77, 0, 30, 0xF4, 0x05, 0x01, 0x7F, 0xCA];
    const PPS: [u8; 4] = [0x68, 0xEE, 0x3C, 0x80];
    const IDR: u8 = 0x65;
    const SLICE: u8 = 0x41;
    /// Image clé d'un groupe ouvert : marquée par le fichier, mais pas une IDR.
    const OPEN: u8 = 0x21;
    /// Unité que le faux décodeur ne sait pas lire.
    const BAD: u8 = 0x42;
    /// Unité qui l'arrête.
    const FATAL: u8 = 0x43;
    /// Pareil, et il refuse la configuration suivante.
    const BUSY: u8 = 0x44;
    /// IDR qu'il ne sait pas lire.
    const IDR_BAD: u8 = 0x45;

    /// Rend chaque paquet comme image, sauf `BAD` et `FATAL` ; arrêté, il ne décode plus rien avant `configure`.
    #[derive(Default)]
    struct Fake {
        is_stopped: bool,
        is_busy: bool,
    }

    impl Decoder for Fake {
        type Image = ();

        fn configure(&mut self, parameters: &Parameters, _: bool, _: bool) -> Result<(u32, u32), ErrorCode> {
            if std::mem::take(&mut self.is_busy) {
                return Err(ErrorCode::DecoderFailed);
            }
            self.is_stopped = false;
            // Le niveau du SPS sert de largeur : un test peut ainsi changer de dimensions.
            Ok((u32::from(parameters.sets[0][3]) * 2, 64))
        }

        fn decode(&mut self, data: &[u8], _: i64) -> Result<Option<()>, Undecoded> {
            // L'image suit les jeux de paramètres.
            let kind = data[data.len() - 2];
            self.is_busy |= kind == BUSY;
            self.is_stopped |= matches!(kind, FATAL | BUSY);
            match kind {
                _ if self.is_stopped => Err(Undecoded::Session),
                BAD | IDR_BAD => Err(Undecoded::Image),
                _ => Ok(Some(())),
            }
        }

        fn share(&self, (): &(), _: u64) -> io::Result<()> {
            Ok(())
        }
    }

    /// Le principal et le fils d'analyse, face à une session.
    struct Bench {
        control: PipeWriter,
        output: PipeReader,
        packets: Option<PipeWriter>,
        credits: PipeReader,
        session: JoinHandle<Exit>,
    }

    fn codec_private(level: u8) -> Vec<u8> {
        let mut sps = SPS;
        sps[3] = level;
        [&[1, 77, 0, level, 0xFF, 0xE1, 0, 9], &sps[..], &[1, 0, 4], &PPS].concat()
    }

    fn init(epoch: u32) -> PacketMessage {
        PacketMessage::StreamInit(StreamInit {
            epoch,
            codec: Codec::H264,
            width: 60,
            height: 64,
            matrix: ColorMatrix::Bt709,
            full_range: false,
            sar: None,
            rotation: Rotation::Deg0,
            codec_private: codec_private(30),
        })
    }

    fn picture(epoch: u32, kind: u8, pts_us: i64) -> PacketMessage {
        PacketMessage::VideoPacket(VideoPacket {
            epoch,
            pts_us,
            dts_us: None,
            is_keyframe: matches!(kind, IDR | OPEN),
            discontinuity: false,
            data: vec![0, 0, 0, 2, kind, 0x88],
        })
    }

    impl Bench {
        fn new(start_us: i64) -> Bench {
            let (input, control) = io::pipe().unwrap();
            let (output, to_main) = io::pipe().unwrap();
            let (packets_in, packets) = io::pipe().unwrap();
            let (credits, credits_out) = io::pipe().unwrap();
            let session =
                thread::spawn(move || serve(Fake::default(), input, to_main, |_| Ok((packets_in, credits_out))));
            let mut bench = Bench { control, output, packets: Some(packets), credits, session };
            bench.say(Message::Hello { role: Role::Main });
            assert_eq!(bench.hear(), Message::Hello { role: Role::Decode });
            bench.say(Message::Open { epoch: 1, file_handle: FILE_FROM_CHANNEL, start_us });
            assert_eq!(bench.answer(), PacketMessage::Hello { role: Role::Decode });
            bench.feed([PacketMessage::Hello { role: Role::Analyze }, init(1)]);
            assert!(matches!(bench.answer(), PacketMessage::Credit { epoch: 1, packets: 1, .. }));
            let Message::PoolInit(pool) = bench.hear() else { panic!("pool attendu") };
            assert_eq!((pool.width, pool.height, pool.pixel_format), (60, 64, PixelFormat::Nv12));
            assert_eq!(pool.handles.len(), POOL_SLOTS);
            bench
        }

        fn say(&mut self, message: Message) {
            write_message(&mut self.control, &message).unwrap();
        }

        fn hear(&mut self) -> Message {
            read_message(&mut self.output).unwrap().expect("session terminée")
        }

        fn answer(&mut self) -> PacketMessage {
            read_packet_message(&mut self.credits).unwrap().expect("tube fermé")
        }

        fn feed(&mut self, messages: impl IntoIterator<Item = PacketMessage>) {
            let packets = self.packets.as_mut().unwrap();
            messages.into_iter().for_each(|message| write_packet_message(packets, &message).unwrap());
        }

        /// Les heures des `count` images suivantes, rendues aussitôt.
        fn shown(&mut self, count: usize) -> Vec<i64> {
            (0..count)
                .map(|_| {
                    let Message::FrameReady { epoch, slot, fence_val, pts_us } = self.hear() else { panic!("image") };
                    self.say(Message::FrameRelease { epoch, slot, fence_val });
                    pts_us
                })
                .collect()
        }

        fn end(self) -> Exit {
            drop((self.control, self.packets));
            self.session.join().unwrap()
        }

        /// La faute annoncée, puis la fin du processus.
        fn failure(mut self) -> ErrorCode {
            let Message::Error { code } = self.hear() else { panic!("erreur attendue") };
            assert_eq!(read_message(&mut self.output).unwrap(), None, "un seul message");
            assert_eq!(self.session.join().unwrap(), Exit::Failed(code));
            code
        }
    }

    #[test]
    fn images_are_shown_in_order_until_the_end_and_every_packet_is_credited() {
        let mut bench = Bench::new(0);
        bench.feed([(IDR, 0), (SLICE, 30), (SLICE, 10), (SLICE, 20)].map(|(kind, pts)| picture(1, kind, pts)));
        for _ in 0..4 {
            assert_eq!(bench.answer(), PacketMessage::Credit { epoch: 1, packets: 1, bytes: 6 });
        }
        bench.feed([PacketMessage::Eos { epoch: 1 }]);
        assert_eq!(bench.shown(4), [0, 10, 20, 30]);
        assert_eq!(bench.hear(), Message::Eos { epoch: 1 });
        bench.say(Message::Stats { epoch: 1 });
        // 4 images de 6 octets en 40 us.
        assert_eq!(bench.hear(), Message::StatsReply { epoch: 1, video_bitrate_bps: 4_800_000, audio_bitrate_bps: 0 });
        assert_eq!(bench.end(), Exit::PeerGone);
    }

    #[test]
    fn a_precise_start_hides_the_images_before_the_target() {
        let mut bench = Bench::new(25);
        bench.feed((0..5).map(|n| picture(1, if n == 0 { IDR } else { SLICE }, n * 10)));
        bench.feed([PacketMessage::Eos { epoch: 1 }]);
        assert_eq!(bench.shown(2), [30, 40]);
        assert_eq!(bench.hear(), Message::Eos { epoch: 1 });
    }

    #[test]
    fn a_seek_drops_everything_and_opens_a_new_window() {
        let mut bench = Bench::new(0);
        bench.feed((0..3).map(|n| picture(1, if n == 0 { IDR } else { SLICE }, n)));
        (0..3).for_each(|_| drop(bench.answer()));
        bench.say(Message::Seek { epoch: 2, mode: SeekMode::Keyframe, target_us: 500 });
        let window = PacketMessage::Credit {
            epoch: 2,
            packets: MAX_PACKET_QUEUE_ITEMS as u32,
            bytes: MAX_PACKET_QUEUE_BYTES as u32,
        };
        assert_eq!(bench.answer(), window);
        // Des restes de l'ancienne époque, puis un groupe ouvert : les images qui précèdent l'image clé manquent.
        bench.feed([picture(1, SLICE, 3), PacketMessage::Eos { epoch: 1 }, init(2)]);
        bench.feed(
            [(SLICE, 370), (OPEN, 400), (SLICE, 380), (SLICE, 390), (SLICE, 410)]
                .map(|(kind, pts)| picture(2, kind, pts)),
        );
        bench.feed([PacketMessage::Eos { epoch: 2 }]);
        assert_eq!(bench.shown(2), [400, 410]);
        assert_eq!(bench.hear(), Message::Eos { epoch: 2 });
        assert_eq!(bench.end(), Exit::PeerGone);
    }

    #[test]
    fn a_held_image_keeps_its_slot_and_a_step_shows_only_one() {
        let mut bench = Bench::new(0);
        bench.feed((0..8).map(|n| picture(1, IDR, n)));
        let mut slots: Vec<u32> = (0..POOL_SLOTS)
            .map(|_| match bench.hear() {
                Message::FrameReady { slot, .. } => slot,
                other => panic!("{other:?}"),
            })
            .collect();
        slots.sort_unstable();
        assert_eq!(slots, [0, 1, 2, 3, 4]);
        // Plus d'emplacement : la réponse arrive sans qu'une image ne la précède.
        bench.say(Message::Stats { epoch: 1 });
        assert!(matches!(bench.hear(), Message::StatsReply { .. }));
        bench.say(Message::Step { epoch: 1 });
        bench.say(Message::FrameRelease { epoch: 1, slot: 3, fence_val: 4 });
        bench.say(Message::FrameRelease { epoch: 1, slot: 0, fence_val: 1 });
        assert!(matches!(bench.hear(), Message::FrameReady { fence_val: 6, pts_us: 5, .. }));
        bench.say(Message::Stats { epoch: 1 });
        assert!(matches!(bench.hear(), Message::StatsReply { .. }), "un seul pas demandé");
        bench.say(Message::FrameRelease { epoch: 1, slot: 1, fence_val: 99 });
        assert_eq!(bench.failure(), ErrorCode::Internal);
    }

    #[test]
    fn a_few_bad_images_are_skipped_but_not_a_whole_file() {
        let mut bench = Bench::new(0);
        bench.feed([(IDR, 0), (BAD, 1), (BAD, 2), (IDR, 3)].map(|(kind, pts)| picture(1, kind, pts)));
        bench.feed([PacketMessage::Eos { epoch: 1 }]);
        assert_eq!(bench.shown(2), [0, 3]);
        assert_eq!(bench.hear(), Message::Eos { epoch: 1 });

        let mut bench = Bench::new(0);
        bench.feed([picture(1, IDR_BAD, 0), PacketMessage::Eos { epoch: 1 }]);
        assert_eq!(bench.failure(), ErrorCode::CorruptMedia);

        let mut bench = Bench::new(0);
        bench.feed([picture(1, IDR, 0), picture(1, IDR, 1)]);
        assert_eq!(bench.shown(1), [0]);
        bench.feed((2..=i64::from(MAX_BAD_IMAGES) + 2).map(|pts| picture(1, BAD, pts)));
        assert_eq!(bench.failure(), ErrorCode::CorruptMedia);
    }

    #[test]
    fn a_damaged_key_image_hides_the_images_that_depend_on_it() {
        let mut bench = Bench::new(0);
        bench.feed([picture(1, IDR, 0), picture(1, IDR_BAD, 1)]);
        bench.feed((2..=i64::from(MAX_BAD_IMAGES) + 9).map(|pts| picture(1, SLICE, pts)));
        bench.feed([picture(1, IDR, 100), picture(1, SLICE, 101), PacketMessage::Eos { epoch: 1 }]);
        assert_eq!(bench.shown(3), [0, 100, 101]);
        assert_eq!(bench.hear(), Message::Eos { epoch: 1 });
    }

    #[test]
    fn a_stopped_decoder_starts_again_on_the_next_key_image() {
        let mut bench = Bench::new(0);
        let images = [(IDR, 0), (FATAL, 1), (SLICE, 2), (IDR, 3), (SLICE, 4)];
        bench.feed(images.map(|(kind, pts)| picture(1, kind, pts)));
        bench.feed([PacketMessage::Eos { epoch: 1 }]);
        assert_eq!(bench.shown(3), [0, 3, 4]);
        assert_eq!(bench.hear(), Message::Eos { epoch: 1 });

        // Un saut repart aussi d'un décodeur neuf.
        let mut bench = Bench::new(0);
        bench.feed([picture(1, IDR, 0), picture(1, FATAL, 1)]);
        (0..2).for_each(|_| drop(bench.answer()));
        bench.say(Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 0 });
        bench.feed([init(2), picture(2, IDR, 0), PacketMessage::Eos { epoch: 2 }]);
        assert_eq!(bench.shown(1), [0]);
    }

    /// Une IDR précédée d'un SPS.
    fn picture_with(sps: &[u8], pts_us: i64) -> PacketMessage {
        let PacketMessage::VideoPacket(mut packet) = picture(1, IDR, pts_us) else { unreachable!() };
        packet.data.splice(0..0, [&(sps.len() as u32).to_be_bytes(), sps].concat());
        PacketMessage::VideoPacket(packet)
    }

    fn resized() -> Vec<u8> {
        codec_private(40)[8..17].to_vec()
    }

    #[test]
    fn a_damaged_header_costs_a_readable_film_one_group() {
        let high_10 = [0x67, 110, 0, 40, 0xA6, 0xC0];
        for sps in [&[0x67, 77][..], &high_10, &resized()] {
            let mut bench = Bench::new(0);
            bench.feed([picture(1, IDR, 0), picture_with(sps, 1), picture(1, SLICE, 2), picture(1, IDR, 3)]);
            bench.feed([PacketMessage::Eos { epoch: 1 }]);
            assert_eq!(bench.shown(2), [0, 3]);
            assert_eq!(bench.hear(), Message::Eos { epoch: 1 });
        }
        // Le format a vraiment changé : l'écran ne reste pas figé jusqu'à la fin.
        let mut bench = Bench::new(0);
        bench.feed([picture(1, IDR, 0)]);
        bench.feed((1..=3).map(|n| picture_with(&high_10, n * 6_000_000)));
        assert_eq!(bench.shown(1), [0]);
        assert_eq!(bench.failure(), ErrorCode::UnsupportedBitDepth);
    }

    #[test]
    fn a_key_image_that_the_file_does_not_mark_is_still_one() {
        let mut bench = Bench::new(0);
        let unmarked = |pts_us| {
            let PacketMessage::VideoPacket(packet) = picture(1, IDR, pts_us) else { unreachable!() };
            PacketMessage::VideoPacket(VideoPacket { is_keyframe: false, ..packet })
        };
        bench.feed([unmarked(0), picture(1, FATAL, 1), picture(1, SLICE, 2), unmarked(3)]);
        bench.feed([PacketMessage::Eos { epoch: 1 }]);
        assert_eq!(bench.shown(2), [0, 3]);
    }

    #[test]
    fn a_seek_into_a_damaged_end_is_not_an_unreadable_file() {
        let mut bench = Bench::new(0);
        bench.feed([picture(1, IDR, 0), picture(1, IDR, 1)]);
        assert_eq!(bench.shown(1), [0]);
        (0..2).for_each(|_| drop(bench.answer()));
        bench.say(Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 0 });
        bench.feed([init(2), picture(2, IDR_BAD, 5), PacketMessage::Eos { epoch: 2 }]);
        assert_eq!(bench.hear(), Message::Eos { epoch: 2 });
    }

    #[test]
    fn one_wrong_time_does_not_freeze_the_film_silently() {
        let mut bench = Bench::new(0);
        bench.feed([picture(1, IDR, 3_600_000_000)]);
        bench.feed((0..=MAX_REORDER as i64).map(|pts| picture(1, IDR, pts)));
        assert_eq!(bench.shown(1), [3_600_000_000]);
        assert_eq!(bench.failure(), ErrorCode::CorruptMedia);

        // Une seconde d'avance : la lecture reprend dès que les heures la rattrapent.
        let mut bench = Bench::new(0);
        bench.feed([picture(1, IDR, 1_000_000)]);
        bench.feed((0..=25).map(|n| picture(1, IDR, n * 40_000)));
        bench.feed([PacketMessage::Eos { epoch: 1 }]);
        assert_eq!(bench.shown(2), [1_000_000, 1_000_000]);
        assert_eq!(bench.hear(), Message::Eos { epoch: 1 });
    }

    #[test]
    fn a_seek_survives_a_decoder_that_is_not_free_yet() {
        let mut bench = Bench::new(0);
        bench.feed([picture(1, IDR, 0), picture(1, IDR, 1), picture(1, BUSY, 2)]);
        assert_eq!(bench.shown(1), [0]);
        (0..3).for_each(|_| drop(bench.answer()));
        bench.say(Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 0 });
        bench.feed([init(2), picture(2, IDR, 5), PacketMessage::Eos { epoch: 2 }]);
        assert_eq!(bench.shown(1), [5]);

        // Ce sont les paramètres du nouvel en-tête qui servent alors, pas ceux d'avant le saut.
        let mut bench = Bench::new(0);
        bench.feed([picture(1, IDR, 0), picture(1, IDR, 1), picture(1, BUSY, 2)]);
        assert_eq!(bench.shown(1), [0]);
        (0..3).for_each(|_| drop(bench.answer()));
        bench.say(Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 0 });
        let PacketMessage::StreamInit(header) = init(2) else { unreachable!() };
        bench.feed([PacketMessage::StreamInit(StreamInit { codec_private: codec_private(40), ..header })]);
        bench.feed([picture(2, IDR, 5), PacketMessage::Eos { epoch: 2 }]);
        assert_eq!(bench.hear(), Message::Eos { epoch: 2 }, "image d'une autre taille montrée");
    }

    #[test]
    fn a_change_of_size_or_a_misplaced_message_is_a_typed_error() {
        let mut bench = Bench::new(0);
        bench.feed([picture_with(&resized(), 0)]);
        assert_eq!(bench.failure(), ErrorCode::UnsupportedFormat);

        let mut bench = Bench::new(0);
        bench.feed([PacketMessage::Hello { role: Role::Analyze }]);
        assert_eq!(bench.failure(), ErrorCode::CorruptMedia);
        let mut bench = Bench::new(0);
        bench.feed([PacketMessage::Error { code: ErrorCode::LimitExceeded }]);
        assert_eq!(bench.failure(), ErrorCode::LimitExceeded);
        let mut bench = Bench::new(0);
        bench.say(Message::Seek { epoch: 1, mode: SeekMode::Precise, target_us: 0 });
        assert_eq!(bench.failure(), ErrorCode::Internal);
    }

    #[test]
    fn the_departure_of_the_demuxer_ends_the_session_without_an_error() {
        let mut bench = Bench::new(0);
        bench.packets = None;
        assert_eq!(read_message(&mut bench.output).unwrap(), None);
        assert_eq!(bench.session.join().unwrap(), Exit::PeerGone);
    }
}
