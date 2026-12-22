//! Canal des images : le fils de décodage transmet chaque IOSurface au principal, qui la vérifie avant tout usage.
//!
//! 1. Avant de lancer le fils, le principal enregistre un nom de rendez-vous imprévisible et le lui donne par le canal
//!    privé du lancement.
//! 2. Le fils s'y présente **avant de se confiner** : son profil ne lui laisse ensuite chercher aucun autre service.
//! 3. Une fois le confinement prouvé, le principal lui envoie un port privé et retire le nom.
//!
//! Le jeton d'audit posé par le noyau désigne l'émetteur de chaque message : un autre programme ne peut pas prendre la
//! place du fils, même s'il connaissait le nom.

use std::io::{self, Read};
use std::os::fd::BorrowedFd;
use std::time::{Duration, Instant};

use objc2_core_foundation::CFRetained;
use objc2_io_surface::{IOSurfaceLockOptions, IOSurfaceRef};
use utsushi_ipc::{PixelFormat, PoolInit};

use super::mach::{AuditToken, ReceivePort, Received, Right, SendRight};
use super::os;

const HELLO: i32 = 1;
const CHANNEL: i32 = 2;
const IMAGE: i32 = 3;

/// Message qui précède le nom du rendez-vous sur le canal de lancement.
const NAME_TAG: &[u8; 16] = b"UTSUSHI-IMAGES-1";
const NAME_LEN: usize = 32;
const NAME_PREFIX: &str = "dev.utsushi.images.";

/// Images en route au plus : au-delà, le fils attend. Un saut peut laisser celles de l'ancienne époque derrière lui.
const QUEUE: u32 = 32;
/// Attente du port privé par le fils : le principal prouve d'abord son confinement.
const CHANNEL_TIMEOUT: Duration = Duration::from_secs(10);

/// Octets de plus que la largeur dans une ligne de pixels.
const ROW_SLACK: usize = 4096;
/// Octets de plus que les deux plans dans une surface (alignements du décodeur).
const ALLOCATION_SLACK: usize = 4 << 20;

// --- Principal ---------------------------------------------------------------------------------------------------

/// Point de rendez-vous d'un fils à lancer.
pub(super) struct Rendezvous {
    port: ReceivePort,
    name: String,
}

impl Rendezvous {
    pub(super) fn new() -> io::Result<Rendezvous> {
        let mut random = [0; NAME_LEN / 2];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
        let name: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(Rendezvous { port: ReceivePort::check_in(&format!("{NAME_PREFIX}{name}"))?, name })
    }

    /// Donne le nom au fils, par son canal de lancement.
    pub(super) fn announce(&self, channel: BorrowedFd<'_>) -> io::Result<()> {
        os::send(channel, &[NAME_TAG, self.name.as_bytes()].concat(), &[])
    }

    /// Accueille le fils `pid`, vivant et dont le confinement est prouvé. Il s'est présenté avant de se confiner : son
    /// message est déjà là.
    pub(super) fn complete(self, pid: libc::pid_t, limit: Duration) -> io::Result<ImageReceiver> {
        let deadline = Instant::now() + limit;
        loop {
            let hello = match self.port.receive(deadline.saturating_duration_since(Instant::now())) {
                // Trop grand : ce n'est pas le fils.
                Err(error) if error.kind() == io::ErrorKind::InvalidData => None,
                hello => Some(hello?),
            };
            let from_child = |hello: &Received| hello.sender().filter(|sender| sender.pid() == pid);
            let Some((hello, child)) = hello.and_then(|hello| from_child(&hello).map(|child| (hello, child))) else {
                if Instant::now() > deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                continue;
            };
            let hello = hello.content().filter(|hello| hello.id == HELLO).ok_or(io::ErrorKind::InvalidData)?;
            let port = ReceivePort::new(QUEUE)?;
            hello.right.send(CHANNEL, 0, Right::To(&port), Some(Duration::ZERO))?;
            return Ok(ImageReceiver { port, child });
        }
    }
}

/// Extrémité du principal : les surfaces d'un seul fils.
#[derive(Debug)]
pub(super) struct ImageReceiver {
    port: ReceivePort,
    child: AuditToken,
}

impl ImageReceiver {
    /// La surface de l'image `fence_val`, dont l'annonce vient d'être lue : le fils envoie toujours la surface d'abord.
    pub(super) fn take(&self, fence_val: u64) -> io::Result<CFRetained<IOSurfaceRef>> {
        let refused = || io::Error::from(io::ErrorKind::InvalidData);
        let message = self.port.receive(Duration::ZERO)?;
        if message.sender() != Some(self.child) {
            return Err(refused());
        }
        let message = message.content().filter(|image| (image.id, image.value) == (IMAGE, fence_val));
        let port = message.ok_or_else(refused)?.right;
        IOSurfaceRef::lookup_from_mach_port(port.name()).ok_or_else(refused)
    }
}

/// Ce que l'annonce du décodeur impose à chacune de ses images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Contract {
    width: usize,
    height: usize,
    format: u32,
    bytes_per_sample: usize,
}

impl Contract {
    pub(super) fn of(pool: &PoolInit) -> Option<Contract> {
        let (format, bytes_per_sample) = surface_format(pool.pixel_format, pool.full_range)?;
        Some(Contract { width: pool.width as usize, height: pool.height as usize, format, bytes_per_sample })
    }
}

/// Format IOSurface et octets par échantillon d'un format du contrat IPC.
pub fn surface_format(format: PixelFormat, full_range: bool) -> Option<(u32, usize)> {
    let (code, bytes) = match (format, full_range) {
        (PixelFormat::Nv12, false) => (b"420v", 1),
        (PixelFormat::Nv12, true) => (b"420f", 1),
        (PixelFormat::P010, false) => (b"x420", 2),
        (PixelFormat::P010, true) => (b"xf20", 2),
        (PixelFormat::Unknown, _) => return None,
    };
    Some((u32::from_be_bytes(*code), bytes))
}

/// Description d'une surface, lue sur l'objet du système et jamais sur l'annonce du fils.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Description {
    width: usize,
    height: usize,
    format: u32,
    allocation: usize,
    planes: Vec<Plane>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Plane {
    width: usize,
    height: usize,
    bytes_per_element: usize,
    bytes_per_row: usize,
}

impl Plane {
    fn bytes(&self) -> Option<usize> {
        self.bytes_per_row.checked_mul(self.height)
    }
}

impl Description {
    fn of(surface: &IOSurfaceRef) -> Description {
        let plane = |i| Plane {
            width: surface.width_of_plane(i),
            height: surface.height_of_plane(i),
            bytes_per_element: surface.bytes_per_element_of_plane(i),
            bytes_per_row: surface.bytes_per_row_of_plane(i),
        };
        Description {
            width: surface.width(),
            height: surface.height(),
            format: surface.pixel_format(),
            allocation: surface.alloc_size(),
            // Un troisième plan suffit à refuser : inutile de tous les lire.
            planes: (0..surface.plane_count().min(3)).map(plane).collect(),
        }
    }

    fn check(&self, contract: &Contract) -> Result<(), &'static str> {
        let Contract { width, height, format, bytes_per_sample } = *contract;
        if self.format != format {
            return Err("surface_format");
        }
        if (self.width, self.height) != (width, height) {
            return Err("surface_size");
        }
        let [luma, chroma] = self.planes[..] else { return Err("surface_planes") };
        let expected_chroma = (width.div_ceil(2), height.div_ceil(2), 2 * bytes_per_sample);
        if (luma.width, luma.height, luma.bytes_per_element) != (width, height, bytes_per_sample)
            || (chroma.width, chroma.height, chroma.bytes_per_element) != expected_chroma
        {
            return Err("surface_planes");
        }
        for plane in [luma, chroma] {
            let row = plane.width * plane.bytes_per_element;
            if !(row..=row + ROW_SLACK).contains(&plane.bytes_per_row) {
                return Err("surface_row");
            }
        }
        let total = luma.bytes().zip(chroma.bytes()).and_then(|(luma, chroma)| luma.checked_add(chroma));
        match total {
            Some(total) if (total..=total.saturating_add(ALLOCATION_SLACK)).contains(&self.allocation) => Ok(()),
            _ => Err("surface_allocation"),
        }
    }

    /// Les plans, aux positions `offsets`, tiennent dans la surface sans se chevaucher.
    fn check_offsets(&self, offsets: [Option<usize>; 2]) -> Result<(), &'static str> {
        let mut extents = Vec::new();
        for (plane, offset) in self.planes.iter().zip(offsets) {
            let end = offset.zip(plane.bytes()).and_then(|(offset, bytes)| offset.checked_add(bytes));
            let end = end.filter(|end| *end <= self.allocation).ok_or("surface_plane_offset")?;
            extents.push((offset.unwrap_or(0), end));
        }
        match extents[..] {
            [luma, chroma] if luma.1 <= chroma.0 || chroma.1 <= luma.0 => Ok(()),
            _ => Err("surface_plane_offset"),
        }
    }
}

/// Une image décodée, vérifiée : deux plans du format et des dimensions annoncés, dans les limites de la surface. Le
/// fils garde le droit d'y écrire (écart accepté du spike M.2, comme sous Windows).
#[derive(Debug, Clone)]
pub struct Image(CFRetained<IOSurfaceRef>);

// SAFETY : une IOSurface est un objet du noyau, utilisable depuis plusieurs fils d'exécution ; CoreFoundation compte ses
// références de façon atomique.
unsafe impl Send for Image {}

impl Image {
    pub(super) fn verified(surface: CFRetained<IOSurfaceRef>, contract: &Contract) -> Result<Image, &'static str> {
        let description = Description::of(&surface);
        description.check(contract)?;
        // Les positions des plans ne se lisent que sur une surface projetée en mémoire : après les autres contrôles.
        description.check_offsets(plane_offsets(&surface)?)?;
        Ok(Image(surface))
    }

    /// Passe une surface fabriquée par un test par les mêmes contrôles que celles d'un fils.
    #[cfg(all(feature = "test-faults", debug_assertions))]
    pub fn verified_for_test(surface: CFRetained<IOSurfaceRef>, pool: &PoolInit) -> Result<Image, &'static str> {
        Image::verified(surface, &Contract::of(pool).ok_or("surface_format")?)
    }

    pub fn surface(&self) -> &IOSurfaceRef {
        &self.0
    }

    /// Même mémoire, quel que soit le port qui l'a apportée : l'identifiant est donné par le noyau.
    pub(super) fn is_same_surface(&self, other: &Image) -> bool {
        self.0.id() == other.0.id()
    }
}

fn plane_offsets(surface: &IOSurfaceRef) -> Result<[Option<usize>; 2], &'static str> {
    let mut seed = 0;
    // SAFETY : surface valide, rendue ci-dessous avec la même option ; aucun pixel n'est lu.
    if unsafe { surface.lock(IOSurfaceLockOptions::ReadOnly, &mut seed) } != 0 {
        return Err("surface_lock");
    }
    let base = surface.base_address().addr().get();
    let offsets = [0, 1].map(|i| surface.base_address_of_plane(i).addr().get().checked_sub(base));
    // SAFETY : verrou pris ci-dessus.
    unsafe { surface.unlock(IOSurfaceLockOptions::ReadOnly, &mut seed) };
    Ok(offsets)
}

// --- Fils --------------------------------------------------------------------------------------------------------

/// Un fils qui s'est présenté au rendez-vous et attend son port privé.
pub(super) struct PendingChannel(ReceivePort);

impl PendingChannel {
    /// Se présente au principal. À faire avant le confinement, qui interdit de chercher le nom.
    pub(super) fn meet(channel: BorrowedFd<'_>) -> io::Result<PendingChannel> {
        let mut message = [0; NAME_TAG.len() + NAME_LEN];
        os::receive_exact(channel, &mut message, 0, Some(Instant::now() + CHANNEL_TIMEOUT))?;
        let name = message.strip_prefix(NAME_TAG).ok_or(io::ErrorKind::InvalidData)?;
        let name = std::str::from_utf8(name).map_err(|_| io::ErrorKind::InvalidData)?;
        let inbox = ReceivePort::new(1)?;
        SendRight::look_up(&format!("{NAME_PREFIX}{name}"))?.send(
            HELLO,
            0,
            Right::To(&inbox),
            Some(CHANNEL_TIMEOUT),
        )?;
        Ok(PendingChannel(inbox))
    }

    pub(super) fn open(self) -> io::Result<ImageSender> {
        let message = self.0.receive(CHANNEL_TIMEOUT)?.content();
        let message = message.filter(|message| message.id == CHANNEL).ok_or(io::ErrorKind::InvalidData)?;
        Ok(ImageSender(message.right))
    }
}

/// Extrémité du fils de décodage.
#[derive(Debug)]
pub struct ImageSender(SendRight);

impl ImageSender {
    /// Transmet l'image `fence_val`, à appeler juste **avant** d'écrire son `FrameReady`. Attend si le principal a déjà
    /// beaucoup d'images à lire ; une erreur veut dire qu'il est parti. Le fils garde sa propre référence jusqu'au
    /// `FrameRelease`, sinon le décodeur réécrirait l'image affichée.
    pub fn send(&self, surface: &IOSurfaceRef, fence_val: u64) -> io::Result<()> {
        let port = SendRight::from_raw(surface.create_mach_port()).ok_or(io::ErrorKind::OutOfMemory)?;
        self.0.send(IMAGE, fence_val, Right::Copy(&port), None)
    }

    /// Transmet un port qui n'est pas une surface, comme le ferait un fils compromis.
    #[cfg(all(feature = "test-faults", debug_assertions))]
    pub fn send_other_port_for_test(&self, fence_val: u64) -> io::Result<()> {
        self.0.send(IMAGE, fence_val, Right::Copy(&self.0), None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: Contract =
        Contract { width: 1920, height: 1080, format: u32::from_be_bytes(*b"420v"), bytes_per_sample: 1 };

    fn hd() -> Description {
        let plane = |width, height, bytes_per_element| Plane { width, height, bytes_per_element, bytes_per_row: 1920 };
        let planes = vec![plane(1920, 1080, 1), plane(960, 540, 2)];
        Description { width: 1920, height: 1080, format: HD.format, allocation: 1920 * 1620, planes }
    }

    #[test]
    fn a_conforming_surface_is_accepted_whatever_the_order_of_its_planes() {
        assert_eq!(hd().check(&HD), Ok(()));
        assert_eq!(hd().check_offsets([Some(0), Some(1920 * 1080)]), Ok(()));
        assert_eq!(hd().check_offsets([Some(1920 * 540), Some(0)]), Ok(()));
    }

    #[test]
    fn odd_sizes_round_the_chroma_up_and_ten_bits_double_every_row() {
        let plane = |width, height, bytes_per_element| Plane { width, height, bytes_per_element, bytes_per_row: 1280 };
        let contract = Contract { width: 639, height: 359, format: 1, bytes_per_sample: 2 };
        let planes = vec![plane(639, 359, 2), plane(320, 180, 4)];
        let surface = Description { width: 639, height: 359, format: 1, allocation: 1280 * 539, planes };
        assert_eq!(surface.check(&contract), Ok(()));
    }

    #[test]
    fn every_difference_with_the_contract_is_refused() {
        type Change = fn(&mut Description);
        let cases: [(&str, Change); 14] = [
            ("surface_format", |s| s.format = u32::from_be_bytes(*b"420f")),
            ("surface_size", |s| s.width = 1280),
            ("surface_size", |s| s.height = 720),
            ("surface_planes", |s| s.planes.truncate(1)),
            ("surface_planes", |s| s.planes.push(s.planes[1])),
            ("surface_planes", |s| s.planes[0].height = 1088),
            ("surface_planes", |s| s.planes[1].width = 1920),
            ("surface_planes", |s| s.planes[1].bytes_per_element = 1),
            ("surface_row", |s| s.planes[0].bytes_per_row = 1919),
            ("surface_row", |s| s.planes[1].bytes_per_row = 1920 + ROW_SLACK + 1),
            ("surface_row", |s| s.planes[1].bytes_per_row = usize::MAX),
            ("surface_allocation", |s| s.allocation -= 1),
            ("surface_allocation", |s| s.allocation += ALLOCATION_SLACK + 1),
            ("surface_allocation", |s| s.allocation = usize::MAX),
        ];
        for (n, (expected, change)) in cases.into_iter().enumerate() {
            let mut surface = hd();
            change(&mut surface);
            assert_eq!(surface.check(&HD), Err(expected), "cas {n}");
        }
    }

    #[test]
    fn planes_outside_the_surface_or_overlapping_are_refused() {
        let end = 1920 * 1080;
        for offsets in [
            [Some(0), Some(end - 1)],
            [Some(1), Some(end + 1)],
            [Some(0), None],
            [None, Some(end)],
            [Some(0), Some(usize::MAX)],
        ] {
            assert_eq!(hd().check_offsets(offsets), Err("surface_plane_offset"), "{offsets:?}");
        }
    }

    #[test]
    fn each_format_of_the_contract_has_its_own_surface_format() {
        let mut seen = Vec::new();
        for format in [PixelFormat::Nv12, PixelFormat::P010] {
            seen.extend([false, true].map(|full| surface_format(format, full).unwrap().0));
        }
        seen.dedup();
        assert_eq!(seen.len(), 4);
        assert_eq!(surface_format(PixelFormat::Unknown, false), None);
    }

    fn rendezvous_on_a_socket(pid: i32) -> (io::Result<ImageReceiver>, io::Result<ImageSender>) {
        use std::os::fd::AsFd;
        let (ours, theirs) = os::socketpair().unwrap();
        let rendezvous = Rendezvous::new().unwrap();
        rendezvous.announce(ours.as_fd()).unwrap();
        let pending = PendingChannel::meet(theirs.as_fd()).unwrap();
        let receiver = rendezvous.complete(pid, Duration::from_millis(50));
        let sender = if receiver.is_ok() { pending.open() } else { Err(io::ErrorKind::NotFound.into()) };
        (receiver, sender)
    }

    #[test]
    fn only_the_expected_process_is_welcomed() {
        let me = std::process::id().cast_signed();
        let (receiver, sender) = rendezvous_on_a_socket(me);
        let (mut receiver, sender) = (receiver.unwrap(), sender.unwrap());
        assert!(rendezvous_on_a_socket(me + 1).0.is_err(), "un intrus est ignoré jusqu'à l'échéance");

        // Même PID, mais autre exécution du noyau : refusé.
        sender.0.send(IMAGE, 1, Right::Copy(&sender.0), None).unwrap();
        let message = receiver.port.receive(Duration::ZERO).unwrap();
        assert_eq!(message.sender(), Some(receiver.child));
        receiver.child = receiver.child.with_other_version_for_test();
        sender.0.send(IMAGE, 1, Right::Copy(&sender.0), None).unwrap();
        assert_eq!(receiver.take(1).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}
