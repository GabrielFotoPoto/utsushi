//! Fils de decodage : rendez-vous Mach, confinement, decodage VideoToolbox, annonce de chaque IOSurface par port
//! Mach, et reutilisation d'une surface seulement apres le signal de liberation du principal. Les modes `--fault`
//! simulent un fils compromis pour les tests CM13 et CM14.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::BufReader;
use std::os::fd::FromRawFd;

use objc2_core_foundation::CFRetained;
use objc2_core_video::{kCVPixelFormatType_32BGRA, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, CVPixelBuffer};

use crate::mach::{self, ReceivePort, MACH_MSG_TYPE_MAKE_SEND, MACH_MSG_TYPE_MOVE_SEND};
use crate::proto::{self, Announce};
use crate::{codec, sandbox, surface};

/// Descripteur du fichier video, herite du principal.
pub const MEDIA_FD: i32 = 3;
const SEND_TIMEOUT_MS: u32 = 2000;
const RELEASE_TIMEOUT_MS: u32 = 5000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fault {
    None,
    Size,
    Planes,
    Format,
    Huge,
    Stride,
    NotSurface,
    Flood,
    Reannounce,
    /// Reecrit la premiere surface annoncee avec le motif temoin quand le principal le demande (CM14, essai 2).
    Rewrite,
}

impl Fault {
    pub fn parse(s: &str) -> Option<Fault> {
        Some(match s {
            "size" => Fault::Size,
            "planes" => Fault::Planes,
            "format" => Fault::Format,
            "huge" => Fault::Huge,
            "stride" => Fault::Stride,
            "not-surface" => Fault::NotSurface,
            "flood" => Fault::Flood,
            "reannounce" => Fault::Reannounce,
            "rewrite" => Fault::Rewrite,
            _ => return None,
        })
    }
}

/// Message du principal au fils de test `rewrite` : reecrire maintenant la surface `seq`.
pub const REWRITE_NOW: i32 = 100;
/// Reponse du fils : reecriture faite (charge : instants en microsecondes, debut et fin).
pub const REWRITTEN: i32 = 101;
/// Reecriture lente commencee (charge : instant de debut) ; le principal peut alors debloquer sa lecture.
pub const REWRITE_STARTED: i32 = 102;

struct Child {
    me: ReceivePort,
    parent: mach::mach_port_t,
    pool: usize,
    in_flight: BTreeMap<u32, CFRetained<CVPixelBuffer>>,
    seq: u32,
    fault: Fault,
}

pub fn now_us() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY : pointeur valide. Horloge de mach_absolute_time, commune aux deux processus et aux instants GPU.
    unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut t) };
    t.tv_sec as u64 * 1_000_000 + t.tv_nsec as u64 / 1000
}

impl Child {
    /// Traite un message du principal ; `true` s'il a libere une surface.
    fn handle(&mut self, message: mach::Message) -> Result<bool, String> {
        match message.header.id {
            proto::RELEASE => Ok(self.in_flight.remove(&message.payload[0]).is_some()),
            REWRITE_NOW if self.fault == Fault::Rewrite => {
                let buffer = self.in_flight.get(&message.payload[0]).ok_or("surface inconnue")?;
                let s = surface::of_buffer(buffer).ok_or("pas d'IOSurface")?;
                let slow = message.payload[1] == 1;
                let start = now_us();
                if slow {
                    let words = [(start >> 32) as u32, start as u32];
                    mach::send(self.parent, REWRITE_STARTED, None, &words, SEND_TIMEOUT_MS)
                        .map_err(|kr| format!("envoi : {kr:#x}"))?;
                    surface::fill_witness_slowly(&s)?;
                } else {
                    surface::fill_witness(&s)?;
                }
                let end = now_us();
                let words = [(start >> 32) as u32, start as u32, (end >> 32) as u32, end as u32];
                mach::send(self.parent, REWRITTEN, None, &words, SEND_TIMEOUT_MS)
                    .map_err(|kr| format!("envoi : {kr:#x}"))?;
                Ok(false)
            }
            _ => {
                mach::destroy(message);
                Ok(false)
            }
        }
    }

    fn wait_release(&mut self) -> Result<(), String> {
        loop {
            let (message, _) =
                self.me.receive(RELEASE_TIMEOUT_MS).map_err(|kr| format!("attente de liberation : {kr:#x}"))?;
            if self.handle(message)? {
                return Ok(());
            }
        }
    }

    fn drain(&mut self) -> Result<(), String> {
        while let Ok((message, _)) = self.me.receive(0) {
            self.handle(message)?;
        }
        Ok(())
    }

    fn send_announce(&mut self, buffer: CFRetained<CVPixelBuffer>, number: u32) -> Result<(), String> {
        let s = surface::of_buffer(&buffer).ok_or("image sans IOSurface")?;
        self.seq += 1;
        let mut announce: Announce = surface::announce_of(&s, self.seq, number);
        let first = self.seq == 1;
        let mut decoy = None;
        if first {
            match self.fault {
                Fault::Size => announce.width += 16,
                Fault::Planes => announce.planes = 3,
                Fault::NotSurface => decoy = Some(ReceivePort::new()?),
                _ => {}
            }
        }
        let (port, disposition) = match &decoy {
            Some(d) => (d.0, MACH_MSG_TYPE_MAKE_SEND),
            None => (surface::mach_port(&s), MACH_MSG_TYPE_MOVE_SEND),
        };
        mach::send(self.parent, proto::ANNOUNCE, Some((port, disposition)), &announce.to_words(), SEND_TIMEOUT_MS)
            .map_err(|kr| format!("envoi de l'annonce : {kr:#x}"))?;
        if first && self.fault == Fault::Reannounce {
            let again = Announce { seq: self.seq + 1, ..announce };
            mach::send(
                self.parent,
                proto::ANNOUNCE,
                Some((surface::mach_port(&s), MACH_MSG_TYPE_MOVE_SEND)),
                &again.to_words(),
                SEND_TIMEOUT_MS,
            )
            .map_err(|kr| format!("envoi de l'annonce : {kr:#x}"))?;
        }
        self.in_flight.insert(self.seq, buffer);
        Ok(())
    }

    /// Surface fabriquee par un fils compromis, en remplacement de l'image decodee.
    fn forged(&self, width: usize, height: usize) -> Result<Option<CFRetained<CVPixelBuffer>>, String> {
        let nv12 = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
        let (w, h, format, align) = match self.fault {
            Fault::Format => (width, height, kCVPixelFormatType_32BGRA, None),
            Fault::Huge => (7680, 4320, nv12, None),
            Fault::Stride => (width, height, nv12, Some(4096)),
            _ => return Ok(None),
        };
        let attrs = codec::iosurface_attributes(format, align);
        Ok(Some(codec::create_pixel_buffer(w, h, format, &attrs)?))
    }
}

pub fn run(
    rendezvous: &str,
    confine: bool,
    profile: &str,
    check_path: Option<&str>,
    fault: Fault,
) -> Result<(), String> {
    let me = ReceivePort::new()?;
    let meeting = mach::look_up(rendezvous)?;
    mach::send(meeting, proto::HELLO, Some((me.0, MACH_MSG_TYPE_MAKE_SEND)), &[], SEND_TIMEOUT_MS)
        .map_err(|kr| format!("envoi du bonjour : {kr:#x}"))?;
    mach::release_send(meeting);
    let (welcome, _) = me.receive(RELEASE_TIMEOUT_MS).map_err(|kr| format!("attente de l'accueil : {kr:#x}"))?;
    let parent = match (welcome.header.id, mach::carried_send_right(&welcome)) {
        (proto::WELCOME, Some(port)) => port,
        _ => return Err("accueil invalide".into()),
    };
    let pool = welcome.payload[0].clamp(1, 16) as usize;
    if confine {
        sandbox::enter(profile)?;
    }
    let denied = check_path.map(sandbox::check).unwrap_or(0);
    // SAFETY : descripteur 3 herite du principal (posix_spawn), possede par ce processus seul.
    let file = unsafe { File::from_raw_fd(MEDIA_FD) };
    let stream = codec::Stream::read_from(&mut BufReader::new(file))?;
    let mut decoder = codec::Decoder::new(&stream)?;
    let mut child = Child { me, parent, pool, in_flight: BTreeMap::new(), seq: 0, fault };
    for (n, data) in stream.frames.iter().enumerate() {
        for d in decoder.decode(data, n as u32)? {
            child.drain()?;
            while child.fault != Fault::Flood && child.in_flight.len() >= child.pool {
                child.wait_release()?;
            }
            let buffer = match child.forged(stream.width as usize, stream.height as usize)? {
                Some(forged) if child.seq == 0 => forged,
                _ => d.buffer,
            };
            child.send_announce(buffer, d.number)?;
        }
    }
    mach::send(child.parent, proto::END, None, &[child.seq, denied], SEND_TIMEOUT_MS)
        .map_err(|kr| format!("envoi de la fin : {kr:#x}"))?;
    // Le principal libere les surfaces restantes ou ferme : on s'arrete des que tout est rendu ou a l'echeance.
    while !child.in_flight.is_empty() {
        if child.wait_release().is_err() {
            break;
        }
    }
    Ok(())
}
