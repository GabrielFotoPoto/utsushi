//! La session du fils de décodage, sans rien du système : messages du principal, paquets du fils d'analyse, ordre
//! d'affichage, emplacements du pool. Mêmes règles que le pont de Windows (`packet_bridge.rs`).

use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use utsushi_ipc::packet::{PacketMessage, PacketSession, StreamInit, VideoPacket, write_packet_message};
use utsushi_ipc::{ErrorCode, Message, PoolInit, Role, SeekMode, write_message};
use utsushi_process::child_side::{FILE_FROM_CHANNEL, FileChannel};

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
    /// Rien de ce flux ne se décodera.
    Stream(ErrorCode),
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
    serve(VideoToolbox::new(images), input, output, |handle| {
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
}

impl<I> Stream<I> {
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
    /// Le prochain paquet ne suit pas le précédent.
    restarts: bool,
    /// Les paquets plus anciens dépendent d'images jamais reçues.
    decodable_from_us: i64,
    last_shown_us: i64,
    end: End,
    bad_images: u32,
    has_decoded: bool,
    /// Le décodeur s'est arrêté : rien à décoder avant la prochaine image clé.
    has_lost_decoder: bool,
    waits_since: Option<Instant>,
}

impl Playback {
    fn new(epoch: u32, show_from_us: i64) -> Playback {
        Playback {
            epoch,
            show_from_us,
            budget: None,
            awaits_init: true,
            restarts: true,
            decodable_from_us: i64::MIN,
            last_shown_us: i64::MIN,
            end: End::NotYet,
            bad_images: 0,
            has_decoded: false,
            has_lost_decoder: false,
            waits_since: None,
        }
    }

    /// Saute une image que le décodeur n'a pas su lire, tant qu'elles ne s'accumulent pas.
    fn skip(&mut self, cause: Undecoded) -> Result<(), Exit> {
        if let Undecoded::Stream(code) = cause {
            return Err(code.into());
        }
        if self.bad_images == MAX_BAD_IMAGES {
            return Err(ErrorCode::CorruptMedia.into());
        }
        self.bad_images += 1;
        self.has_lost_decoder = cause == Undecoded::Session;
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
            // Débit inconnu, comme sous Windows par le même chemin.
            Message::Stats { epoch } if epoch == current => {
                self.send(&Message::StatsReply { epoch, video_bitrate_bps: 0, audio_bitrate_bps: 0 })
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
            PacketMessage::VideoPacket(packet) => self.decode(&packet)?,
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
        let size = self.decoder.configure(&parameters, init.full_range, false)?;
        self.playback.awaits_init = false;
        if let Some(stream) = &mut self.stream {
            stream.images.grow(parameters.reorder_depth());
            stream.parameters = parameters;
            return if stream.size == size { Ok(()) } else { Err(ErrorCode::UnsupportedFormat.into()) };
        }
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
        });
        self.send(&pool)
    }

    fn decode(&mut self, packet: &VideoPacket) -> Result<(), Exit> {
        let (Some(stream), playback) = (&mut self.stream, &mut self.playback) else {
            return Err(ErrorCode::CorruptMedia.into());
        };
        if playback.has_lost_decoder && !packet.is_keyframe {
            return Ok(());
        }
        let entry = stream.parameters.entry(&packet.data);
        if entry != Entry::Dependent {
            stream.images.flush();
        }
        let has_lost_decoder = std::mem::take(&mut playback.has_lost_decoder);
        let restarts = std::mem::take(&mut playback.restarts) || packet.discontinuity || has_lost_decoder;
        match entry {
            Entry::Clean => playback.decodable_from_us = i64::MIN,
            Entry::Broken => playback.decodable_from_us = packet.pts_us,
            Entry::Dependent if restarts => playback.decodable_from_us = packet.pts_us,
            Entry::Dependent => {}
        }
        if packet.pts_us < playback.decodable_from_us {
            return Ok(());
        }
        let updated = stream.parameters.updated_by(&packet.data)?;
        let restart = has_lost_decoder || (restarts && entry == Entry::Dependent);
        if updated.is_some() || restart {
            let parameters = updated.unwrap_or_else(|| stream.parameters.clone());
            match self.decoder.configure(&parameters, stream.full_range, restart) {
                Ok(size) if size == stream.size => {}
                Ok(_) => return Err(ErrorCode::UnsupportedFormat.into()),
                // Paramètres abîmés, ou décodeur pas encore redevenu libre : la prochaine image clé peut mieux faire.
                Err(ErrorCode::CorruptMedia | ErrorCode::DecoderFailed) => return playback.skip(Undecoded::Session),
                Err(code) => return Err(code.into()),
            }
            stream.images.grow(parameters.reorder_depth());
            stream.parameters = parameters;
        }
        match self.decoder.decode(&packet.data, packet.pts_us) {
            Ok(image) => {
                playback.bad_images = 0;
                playback.has_decoded = true;
                if let Some(image) = image {
                    stream.images.push(packet.pts_us, image);
                }
                Ok(())
            }
            Err(cause) => playback.skip(cause),
        }
    }

    fn finish(&mut self) -> Result<(), Exit> {
        if self.playback.bad_images > 0 && !self.playback.has_decoded {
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
            // Le flux réordonne plus qu'il ne l'annonce : cette image arrive trop tard, les suivantes non.
            stream.images.deepen();
            return Ok(());
        }
        playback.last_shown_us = pts_us;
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
    /// Unité que le faux décodeur ne sait pas lire.
    const BAD: u8 = 0x42;
    /// Unité qui l'arrête.
    const FATAL: u8 = 0x43;

    /// Rend chaque paquet comme image, sauf `BAD` et `FATAL` ; arrêté, il ne décode plus rien avant `configure`.
    #[derive(Default)]
    struct Fake {
        is_stopped: bool,
    }

    impl Decoder for Fake {
        type Image = ();

        fn configure(&mut self, parameters: &Parameters, _: bool, _: bool) -> Result<(u32, u32), ErrorCode> {
            self.is_stopped = false;
            // Le niveau du SPS sert de largeur : un test peut ainsi changer de dimensions.
            Ok((u32::from(parameters.sets[0][3]) * 2, 64))
        }

        fn decode(&mut self, data: &[u8], _: i64) -> Result<Option<()>, Undecoded> {
            self.is_stopped |= data[4] == FATAL;
            match data[4] {
                _ if self.is_stopped => Err(Undecoded::Session),
                BAD => Err(Undecoded::Image),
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
            is_keyframe: kind == IDR,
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
        assert!(matches!(bench.hear(), Message::StatsReply { epoch: 1, .. }));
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
        bench.feed([(SLICE, 400), (SLICE, 380), (SLICE, 390), (SLICE, 410)].map(|(kind, pts)| picture(2, kind, pts)));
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
        bench.feed([picture(1, BAD, 0), PacketMessage::Eos { epoch: 1 }]);
        assert_eq!(bench.failure(), ErrorCode::CorruptMedia);

        let mut bench = Bench::new(0);
        bench.feed([picture(1, IDR, 0), picture(1, IDR, 1)]);
        assert_eq!(bench.shown(1), [0]);
        bench.feed((2..=i64::from(MAX_BAD_IMAGES) + 2).map(|pts| picture(1, BAD, pts)));
        assert_eq!(bench.failure(), ErrorCode::CorruptMedia);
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

    #[test]
    fn a_change_of_size_or_a_misplaced_message_is_a_typed_error() {
        let mut bench = Bench::new(0);
        let mut packet = vec![0, 0, 0, 9];
        packet.extend_from_slice(&codec_private(40)[8..17]);
        packet.extend_from_slice(&[0, 0, 0, 2, IDR, 0x88]);
        bench.feed([PacketMessage::VideoPacket(VideoPacket {
            epoch: 1,
            pts_us: 0,
            dts_us: None,
            is_keyframe: true,
            discontinuity: false,
            data: packet,
        })]);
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
