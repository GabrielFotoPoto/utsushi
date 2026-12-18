//! Fils de decodage : rendez-vous Mach, confinement, decodage VideoToolbox, annonce de chaque IOSurface par port
//! Mach, et reutilisation d'une surface seulement apres le signal de liberation du principal. Les modes `--fault`
//! simulent un fils compromis pour les tests CM13 et CM14.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::BufReader;
use std::os::fd::FromRawFd;
use std::time::{Duration, Instant};

use objc2_core_foundation::CFRetained;
use objc2_core_video::{
    kCVPixelFormatType_32BGRA, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, kCVPixelFormatType_420YpCbCr8Planar,
    CVPixelBuffer,
};
use objc2_io_surface::IOSurfaceRef;

use crate::mach::{self, Attach, Parsed, ReceivePort, SendRight};
use crate::proto::{self, Announce};
use crate::sandbox::{self, ProbeTargets};
use crate::{codec, surface};

/// Descripteur du fichier video, herite du principal.
pub const MEDIA_FD: i32 = 3;
const SEND_TIMEOUT_MS: u32 = 2000;
const WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fault {
    None,
    Size,
    Planes,
    Format,
    LieFormat,
    Planar,
    Huge,
    Stride,
    Alloc,
    OverlapPlanes,
    NotSurface,
    Flood,
    Reannounce,
    Sequence,
    /// Reecrit une surface annoncee avec le motif temoin quand le principal le demande (CM14, essai 2).
    Rewrite,
}

impl Fault {
    pub fn parse(s: &str) -> Option<Fault> {
        Some(match s {
            "size" => Fault::Size,
            "planes" => Fault::Planes,
            "format" => Fault::Format,
            "lie-format" => Fault::LieFormat,
            "planar" => Fault::Planar,
            "huge" => Fault::Huge,
            "stride" => Fault::Stride,
            "alloc" => Fault::Alloc,
            "overlap-planes" => Fault::OverlapPlanes,
            "not-surface" => Fault::NotSurface,
            "flood" => Fault::Flood,
            "reannounce" => Fault::Reannounce,
            "sequence" => Fault::Sequence,
            "rewrite" => Fault::Rewrite,
            _ => return None,
        })
    }
}

/// Message du principal au fils de test `rewrite` : reecrire la surface `seq` (charge : seq, mode).
pub const REWRITE_NOW: i32 = 100;
/// Mode de `REWRITE_NOW` : toute la surface, puis REWRITTEN.
pub const REWRITE_FULL: u32 = 0;
/// Mode de `REWRITE_NOW` : moitie haute, HALF_WRITTEN, attente de CONTINUE, moitie basse, puis REWRITTEN. Le
/// verrou en ecriture est tenu de bout en bout : la reecriture englobe ce que le principal fait entre les deux.
pub const REWRITE_SPLIT: u32 = 1;
pub const REWRITTEN: i32 = 101;
pub const HALF_WRITTEN: i32 = 102;
pub const CONTINUE: i32 = 103;

/// Ce que le fils retient d'une image annoncee : la surface et, s'il y en a un, le tampon du decodeur.
struct Held {
    _buffer: Option<CFRetained<CVPixelBuffer>>,
    surface: CFRetained<IOSurfaceRef>,
}

struct Child {
    me: ReceivePort,
    parent: SendRight,
    parent_pid: i32,
    pool: usize,
    in_flight: BTreeMap<u32, Held>,
    releases_seen: u32,
    seq: u32,
    fault: Fault,
}

impl Child {
    /// Prochain message du principal (PID verifie, forme verifiee : aucun droit attendu).
    fn receive(&self, deadline: Instant) -> Result<Parsed, String> {
        loop {
            let m = self.me.receive(deadline).map_err(|kr| format!("reception : {kr:#x}"))?;
            if m.sender_pid() != Some(self.parent_pid) {
                continue;
            }
            return m.parse(0).map_err(|m| format!("message hors protocole : {m:?}"));
        }
    }

    fn send(&self, id: i32, payload: &[u32]) -> Result<(), String> {
        mach::send(&self.parent, id, Attach::None, payload, SEND_TIMEOUT_MS).map_err(|kr| format!("envoi : {kr:#x}"))
    }

    /// Traite un message du principal ; `true` s'il a libere une surface.
    fn handle(&mut self, message: Parsed) -> Result<bool, String> {
        match message.id {
            proto::RELEASE => {
                self.releases_seen += 1;
                Ok(self.in_flight.remove(&message.payload[0]).is_some())
            }
            REWRITE_NOW if self.fault == Fault::Rewrite => {
                let held = self.in_flight.get(&message.payload[0]).ok_or("surface inconnue")?;
                let s = surface::retained(&*held.surface);
                let mut rewrite = surface::Rewrite::begin(&s)?;
                let h = rewrite.height();
                if message.payload[1] == REWRITE_SPLIT {
                    rewrite.witness_rows(0..h / 2);
                    self.send(HALF_WRITTEN, &[])?;
                    loop {
                        let m = self.receive(Instant::now() + WAIT)?;
                        if m.id == CONTINUE {
                            break;
                        }
                        self.handle(m)?;
                    }
                    rewrite.witness_rows(h / 2..h);
                } else {
                    rewrite.witness_rows(0..h);
                }
                drop(rewrite);
                self.send(REWRITTEN, &[])?;
                Ok(false)
            }
            other => Err(format!("message inattendu {other}")),
        }
    }

    fn wait_release(&mut self) -> Result<(), String> {
        let deadline = Instant::now() + WAIT;
        loop {
            let m = self.receive(deadline)?;
            if self.handle(m)? {
                return Ok(());
            }
        }
    }

    fn drain(&mut self) -> Result<(), String> {
        loop {
            let m = match self.me.poll() {
                Ok(m) => m,
                Err(mach::MACH_RCV_TIMED_OUT) => return Ok(()),
                Err(kr) => return Err(format!("reception : {kr:#x}")),
            };
            if m.sender_pid() != Some(self.parent_pid) {
                continue;
            }
            let m = m.parse(0).map_err(|m| format!("message hors protocole : {m:?}"))?;
            self.handle(m)?;
        }
    }

    fn send_announce(&mut self, held: Held, number: u32) -> Result<(), String> {
        self.seq += 1;
        let s = &held.surface;
        let mut announce: Announce = surface::announce_of(s, self.seq, number);
        announce.releases_seen = self.releases_seen;
        let first = self.seq == 1;
        let mut decoy = None;
        if first {
            match self.fault {
                Fault::Size => announce.width += 16,
                Fault::Planes => announce.planes = 3,
                Fault::LieFormat => announce.format = proto::NV12_VIDEO,
                Fault::NotSurface => decoy = Some(ReceivePort::new()?),
                Fault::Sequence => announce.seq = 7,
                _ => {}
            }
        }
        let attach = match &decoy {
            Some(d) => Attach::MakeSend(d.name()),
            None => Attach::MoveSend(surface::mach_port(s)),
        };
        mach::send(&self.parent, proto::ANNOUNCE, attach, &announce.to_words(), SEND_TIMEOUT_MS)
            .map_err(|kr| format!("envoi de l'annonce : {kr:#x}"))?;
        if first && self.fault == Fault::Reannounce {
            let again = Announce { seq: self.seq + 1, ..announce };
            let port = Attach::MoveSend(surface::mach_port(s));
            mach::send(&self.parent, proto::ANNOUNCE, port, &again.to_words(), SEND_TIMEOUT_MS)
                .map_err(|kr| format!("envoi de l'annonce : {kr:#x}"))?;
        }
        self.in_flight.insert(self.seq, held);
        Ok(())
    }

    /// Surface fabriquee par un fils compromis, en remplacement de la premiere image decodee.
    fn forged(&self, w: usize, h: usize) -> Result<Option<Held>, String> {
        let nv12 = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
        let buffer = |w: usize, h: usize, format: u32, align: Option<i64>| -> Result<Option<Held>, String> {
            let b = codec::create_pixel_buffer(w, h, format, &codec::iosurface_attributes(format, align))?;
            let surface = surface::of_buffer(&b).ok_or("tampon sans IOSurface")?;
            Ok(Some(Held { _buffer: Some(b), surface }))
        };
        let raw = |surface: Option<CFRetained<IOSurfaceRef>>| -> Result<Option<Held>, String> {
            Ok(Some(Held { _buffer: None, surface: surface.ok_or("IOSurface a refuse la description")? }))
        };
        match self.fault {
            Fault::Format | Fault::LieFormat => buffer(w, h, kCVPixelFormatType_32BGRA, None),
            Fault::Planar => buffer(w, h, kCVPixelFormatType_420YpCbCr8Planar, None),
            Fault::Huge => buffer(7680, 4320, nv12, None),
            Fault::Stride => buffer(w, h, nv12, Some(4096)),
            Fault::Alloc => raw(surface::create_nv12(w, h, w, w * h, w * h * 3 / 2 + (64 << 20))),
            // Chrominance placee au milieu de la luminance.
            Fault::OverlapPlanes => raw(surface::create_nv12(w, h, w, w * h / 2, w * h * 3 / 2)),
            _ => Ok(None),
        }
    }
}

pub fn run(
    rendezvous: &str,
    confine: bool,
    profile: &str,
    probes: Option<ProbeTargets>,
    fault: Fault,
) -> Result<(), String> {
    let parent_pid = std::os::unix::process::parent_id() as i32;
    let me = ReceivePort::new()?;
    let meeting = mach::look_up(rendezvous)?;
    mach::send(&meeting, proto::HELLO, Attach::MakeSend(me.name()), &[], SEND_TIMEOUT_MS)
        .map_err(|kr| format!("envoi du bonjour : {kr:#x}"))?;
    drop(meeting);
    let deadline = Instant::now() + WAIT;
    let welcome = loop {
        let m = me.receive(deadline).map_err(|kr| format!("attente de l'accueil : {kr:#x}"))?;
        if m.sender_pid() == Some(parent_pid) {
            break m.parse(1).map_err(|_| "accueil hors protocole")?;
        }
    };
    let parent = match (welcome.id, welcome.port) {
        (proto::WELCOME, Some(port)) => port,
        _ => return Err("accueil invalide".into()),
    };
    let pool = welcome.payload[0].clamp(2, 16) as usize;
    if confine {
        sandbox::enter(profile)?;
    }
    let results = probes.as_ref().map(sandbox::check);
    // SAFETY : descripteur 3 herite du principal (posix_spawn), possede par ce processus seul.
    let file = unsafe { File::from_raw_fd(MEDIA_FD) };
    let stream = codec::Stream::read_from(&mut BufReader::new(file))?;
    let mut decoder = codec::Decoder::new(&stream)?;
    let mut child = Child { me, parent, parent_pid, pool, in_flight: BTreeMap::new(), seq: 0, releases_seen: 0, fault };
    for (n, data) in stream.frames.iter().enumerate() {
        for d in decoder.decode(data, n as u32)? {
            child.drain()?;
            while child.fault != Fault::Flood && child.in_flight.len() >= child.pool {
                child.wait_release()?;
            }
            let held = match child.forged(stream.width as usize, stream.height as usize)? {
                Some(forged) if child.seq == 0 => forged,
                _ => {
                    let surface = surface::of_buffer(&d.buffer).ok_or("image sans IOSurface")?;
                    Held { _buffer: Some(d.buffer), surface }
                }
            };
            child.send_announce(held, d.number)?;
        }
    }
    let mut end = vec![child.seq, results.is_some() as u32];
    end.extend(results.unwrap_or([sandbox::Probe::Allowed; 4]).map(sandbox::Probe::to_word));
    child.send(proto::END, &end)?;
    // Le principal libere les surfaces restantes ou ferme : on s'arrete des que tout est rendu ou a l'echeance.
    while !child.in_flight.is_empty() {
        if child.wait_release().is_err() {
            break;
        }
    }
    Ok(())
}
