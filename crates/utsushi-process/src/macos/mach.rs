//! Messages Mach, seule voie publique pour transmettre une IOSurface à un autre processus.
//!
//! Tous les messages ont la même forme : un droit d'envoi et un nombre. Un message reçu reste dans son tampon jusqu'à ce
//! que sa forme soit vérifiée ; un message refusé y est détruit, avec tout ce qu'il transporte.

use std::ffi::{CString, c_char};
use std::io;
use std::mem::{offset_of, size_of};
use std::time::Duration;

type Name = u32;

const NULL: Name = 0;
const RIGHT_RECEIVE: u32 = 1;
const MOVE_SEND: u8 = 17;
const COPY_SEND: u8 = 19;
const MAKE_SEND: u8 = 20;
const COMPLEX: u32 = 0x8000_0000;
const PORT_DESCRIPTOR: u8 = 0;
const MEMORY_DESCRIPTOR: u8 = 1;
const VOLATILE_MEMORY_DESCRIPTOR: u8 = 3;
const SEND: i32 = 1;
const RECEIVE: i32 = 2;
const SEND_TIMEOUT: i32 = 0x10;
const RECEIVE_TIMEOUT: i32 = 0x100;
/// Demande au noyau d'ajouter le jeton d'audit de l'émetteur.
const TRAILER_AUDIT: i32 = 3 << 24;
const TRAILER_FORMAT_0: u32 = 0;
/// Message reçu, mais dont une partie n'a pas pu être transférée ; peut porter des bits de pénurie en plus.
const BODY_ERROR: i32 = 0x1000_400c;
/// Aucun message dans le délai, ou message trop grand, déjà détruit par le noyau.
const TIMED_OUT: i32 = 0x1000_4003;
const TOO_LARGE: i32 = 0x1000_4004;
const RESOURCE_BITS: i32 = 0x3c00;
const LIMITS_INFO: i32 = 1;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Header {
    bits: u32,
    size: u32,
    remote: Name,
    local: Name,
    voucher: Name,
    id: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PortDescriptor {
    name: Name,
    pad1: u32,
    pad2: u16,
    disposition: u8,
    kind: u8,
}

/// Mots de 32 bits seulement : la structure n'a aucun octet de remplissage.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Frame {
    header: Header,
    descriptors: u32,
    port: PortDescriptor,
    value: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Trailer {
    kind: u32,
    size: u32,
    sequence: u32,
    sender: [u32; 2],
    audit: [u32; 8],
}

const FIRST_DESCRIPTOR: usize = offset_of!(Frame, port);
/// Le type d'un descripteur est au même endroit dans toutes ses variantes.
const DESCRIPTOR_KIND: usize = offset_of!(PortDescriptor, kind);
/// Tout descripteur autre qu'un port occupe 16 octets.
const LARGE_DESCRIPTOR: usize = 16;
const BUFFER: usize = size_of::<Frame>() + size_of::<Trailer>();

const _: () = assert!(size_of::<Frame>() == 48 && size_of::<Trailer>() == 52);

unsafe extern "C" {
    static mach_task_self_: Name;
    static bootstrap_port: Name;
    fn mach_port_allocate(task: Name, right: u32, name: *mut Name) -> i32;
    fn mach_port_deallocate(task: Name, name: Name) -> i32;
    fn mach_port_mod_refs(task: Name, name: Name, right: u32, delta: i32) -> i32;
    fn mach_port_set_attributes(task: Name, name: Name, flavor: i32, info: *const u32, count: u32) -> i32;
    fn mach_msg(
        msg: *mut Header,
        option: i32,
        send_size: u32,
        receive_size: u32,
        receive_name: Name,
        timeout: u32,
        notify: Name,
    ) -> i32;
    fn mach_msg_destroy(msg: *mut Header);
    fn bootstrap_check_in(bootstrap: Name, name: *const c_char, port: *mut Name) -> i32;
    fn bootstrap_look_up(bootstrap: Name, name: *const c_char, port: *mut Name) -> i32;
}

fn task() -> Name {
    // SAFETY : écrite par le chargeur avant `main`, jamais modifiée ensuite.
    unsafe { mach_task_self_ }
}

fn check(code: i32) -> io::Result<()> {
    match code {
        0 => Ok(()),
        TIMED_OUT => Err(io::ErrorKind::TimedOut.into()),
        TOO_LARGE => Err(io::ErrorKind::InvalidData.into()),
        _ => Err(io::Error::other(format!("Mach {code:#x}"))),
    }
}

fn millis(duration: Duration) -> u32 {
    u32::try_from(duration.as_millis()).unwrap_or(u32::MAX)
}

/// Droit d'envoi possédé.
#[derive(Debug)]
pub(super) struct SendRight(Name);

impl SendRight {
    /// Prend possession d'un droit d'envoi ; `None` pour un nom nul ou mort.
    pub(super) fn from_raw(name: Name) -> Option<SendRight> {
        (name != NULL && name != Name::MAX).then_some(SendRight(name))
    }

    pub(super) fn name(&self) -> Name {
        self.0
    }

    /// Cherche le port enregistré sous `name`. Impossible une fois confiné.
    pub(super) fn look_up(name: &str) -> io::Result<SendRight> {
        let name = CString::new(name)?;
        let mut port = NULL;
        // SAFETY : chaîne C valide, sortie possédée.
        check(unsafe { bootstrap_look_up(bootstrap_port, name.as_ptr(), &mut port) })?;
        SendRight::from_raw(port).ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    /// Envoie `value` et un droit. `limit` borne l'attente si la file du destinataire est pleine.
    pub(super) fn send(&self, id: i32, value: u64, right: Right<'_>, limit: Option<Duration>) -> io::Result<()> {
        // Le droit joint est copié ou fabriqué, jamais cédé : en cas d'échec, l'appelant garde le sien.
        let (name, disposition) = match right {
            Right::Copy(right) => (right.0, COPY_SEND),
            Right::To(port) => (port.0, MAKE_SEND),
        };
        let size = size_of::<Frame>() as u32;
        let mut frame = Frame {
            header: Header { bits: u32::from(COPY_SEND) | COMPLEX, size, remote: self.0, id, ..Header::default() },
            descriptors: 1,
            port: PortDescriptor { name, disposition, kind: PORT_DESCRIPTOR, ..PortDescriptor::default() },
            value: [value as u32, (value >> 32) as u32],
        };
        let option = SEND | if limit.is_some() { SEND_TIMEOUT } else { 0 };
        let timeout = limit.map_or(0, millis);
        // SAFETY : message initialisé, de la taille annoncée.
        check(unsafe { mach_msg(&mut frame.header, option, size, 0, NULL, timeout, NULL) })
    }
}

impl Drop for SendRight {
    fn drop(&mut self) {
        // SAFETY : droit possédé par cette valeur.
        unsafe { mach_port_deallocate(task(), self.0) };
    }
}

/// Le droit joint à un message.
pub(super) enum Right<'a> {
    Copy(&'a SendRight),
    /// Un droit neuf vers ce port.
    To(&'a ReceivePort),
}

/// Droit de réception possédé : sa destruction ferme le port.
#[derive(Debug)]
pub(super) struct ReceivePort(Name);

impl ReceivePort {
    /// Port privé, dont la file garde au plus `queue` messages.
    pub(super) fn new(queue: u32) -> io::Result<ReceivePort> {
        let mut name = NULL;
        // SAFETY : sortie possédée.
        check(unsafe { mach_port_allocate(task(), RIGHT_RECEIVE, &mut name) })?;
        let port = ReceivePort(name);
        // SAFETY : `mach_port_limits_t` est un seul mot, la longueur de la file.
        check(unsafe { mach_port_set_attributes(task(), port.0, LIMITS_INFO, &queue, 1) })?;
        Ok(port)
    }

    /// Port enregistré sous `name` jusqu'à sa destruction.
    pub(super) fn check_in(name: &str) -> io::Result<ReceivePort> {
        let name = CString::new(name)?;
        let mut port = NULL;
        // SAFETY : chaîne C valide, sortie possédée.
        check(unsafe { bootstrap_check_in(bootstrap_port, name.as_ptr(), &mut port) })?;
        Ok(ReceivePort(port))
    }

    /// Prochain message, au plus `limit` d'attente (`TimedOut`). Un message plus grand que prévu est détruit par le noyau
    /// (`InvalidData`).
    pub(super) fn receive(&self, limit: Duration) -> io::Result<Received> {
        let mut received = Received { buffer: Box::new(Buffer([0; BUFFER])), live: false };
        let option = RECEIVE | RECEIVE_TIMEOUT | TRAILER_AUDIT;
        let start = received.buffer.0.as_mut_ptr().cast::<Header>();
        // SAFETY : tampon possédé et aligné, de la taille annoncée.
        let code = unsafe { mach_msg(start, option, 0, BUFFER as u32, self.0, millis(limit), NULL) };
        received.live = code == 0 || code & !RESOURCE_BITS == BODY_ERROR;
        check(code)?;
        Ok(received)
    }
}

impl Drop for ReceivePort {
    fn drop(&mut self) {
        // SAFETY : droit possédé par cette valeur.
        unsafe { mach_port_mod_refs(task(), self.0, RIGHT_RECEIVE, -1) };
    }
}

/// L'identité que le noyau donne à l'émetteur d'un message. Le dernier mot change à chaque processus et à chaque
/// `exec` : un PID réattribué ne donne pas le même jeton.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AuditToken([u32; 8]);

impl AuditToken {
    pub(super) fn pid(&self) -> libc::pid_t {
        self.0[5].cast_signed()
    }

    #[cfg(test)]
    pub(super) fn with_other_version_for_test(mut self) -> AuditToken {
        self.0[7] ^= 1;
        self
    }
}

#[repr(C, align(8))]
struct Buffer([u8; BUFFER]);

/// Message reçu. Ce qui n'en a pas été extrait est détruit avec lui.
pub(super) struct Received {
    buffer: Box<Buffer>,
    live: bool,
}

/// Le contenu d'un message de forme conforme.
#[derive(Debug)]
pub(super) struct Content {
    pub id: i32,
    pub value: u64,
    pub right: SendRight,
}

impl Received {
    /// Lit un `T` fait d'entiers à `offset`, ou `None` hors du tampon.
    fn read<T: Copy + Default>(&self, offset: usize) -> Option<T> {
        let bytes = self.buffer.0.get(offset..offset.checked_add(size_of::<T>())?)?;
        // SAFETY : octets initialisés dans les bornes, et toute suite d'octets est une valeur de ces types entiers.
        Some(unsafe { bytes.as_ptr().cast::<T>().read_unaligned() })
    }

    fn header(&self) -> Header {
        self.read(0).unwrap_or_default()
    }

    /// Émetteur selon le noyau.
    pub(super) fn sender(&self) -> Option<AuditToken> {
        let end = (self.header().size as usize).checked_next_multiple_of(4)?;
        let trailer: Trailer = self.read(end)?;
        let complete = trailer.kind == TRAILER_FORMAT_0 && trailer.size as usize >= size_of::<Trailer>();
        complete.then_some(AuditToken(trailer.audit))
    }

    /// Le contenu, si le message porte exactement un droit d'envoi et un nombre, sans port de réponse.
    pub(super) fn content(mut self) -> Option<Content> {
        let frame: Frame = self.read(0)?;
        let Frame { header, descriptors, port, value: [low, high] } = frame;
        let conforming = header.size as usize == size_of::<Frame>()
            && header.bits & COMPLEX != 0
            && (header.remote, header.voucher) == (NULL, NULL)
            && (descriptors, port.kind, port.disposition) == (1, PORT_DESCRIPTOR, MOVE_SEND);
        if !conforming {
            return None;
        }
        // Un droit mort (son port n'existe plus) n'a rien à libérer d'autre que son nom, ce que fait la destruction.
        let right = SendRight::from_raw(port.name)?;
        self.live = false;
        Some(Content { id: header.id, value: u64::from(low) | u64::from(high) << 32, right })
    }

    /// `mach_msg_destroy` ignore la mémoire « volatile », et s'arrête au premier descripteur de ce type : elle est
    /// présentée comme de la mémoire ordinaire, de même disposition, sinon un fils pourrait remplir l'espace d'adressage
    /// du principal.
    fn make_volatile_memory_destroyable(&mut self) {
        let count: u32 = self.read(FIRST_DESCRIPTOR - size_of::<u32>()).unwrap_or(0);
        let mut offset = FIRST_DESCRIPTOR;
        for _ in 0..count {
            let Some(kind) = self.buffer.0.get_mut(offset + DESCRIPTOR_KIND) else { return };
            if *kind == VOLATILE_MEMORY_DESCRIPTOR {
                *kind = MEMORY_DESCRIPTOR;
            }
            offset += if *kind == PORT_DESCRIPTOR { size_of::<PortDescriptor>() } else { LARGE_DESCRIPTOR };
        }
    }
}

impl Drop for Received {
    fn drop(&mut self) {
        if self.live {
            if self.header().bits & COMPLEX != 0 {
                self.make_volatile_memory_destroyable();
            }
            // SAFETY : message complet écrit par le noyau dans ce tampon, dont aucun droit n'a été extrait.
            unsafe { mach_msg_destroy(self.buffer.0.as_mut_ptr().cast()) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Duration = Duration::ZERO;

    unsafe extern "C" {
        fn mach_vm_allocate(task: Name, address: *mut u64, size: u64, flags: i32) -> i32;
        fn mach_vm_deallocate(task: Name, address: u64, size: u64) -> i32;
        fn mach_vm_read_overwrite(task: Name, address: u64, size: u64, into: *mut u8, read: *mut u64) -> i32;
        fn mach_port_get_refs(task: Name, name: Name, right: u32, refs: *mut u32) -> i32;
        fn mach_port_insert_right(task: Name, name: Name, right: Name, disposition: u32) -> i32;
    }

    fn send_right(port: &ReceivePort) -> SendRight {
        // SAFETY : port possédé ; le droit fabriqué a le même nom.
        check(unsafe { mach_port_insert_right(task(), port.0, port.0, MAKE_SEND.into()) }).unwrap();
        SendRight(port.0)
    }

    fn send_references(name: Name) -> u32 {
        let mut refs = 0;
        // SAFETY : sortie possédée.
        check(unsafe { mach_port_get_refs(task(), name, 0, &mut refs) }).unwrap();
        refs
    }

    fn is_mapped(address: u64) -> bool {
        let (mut byte, mut read) = (0u8, 0u64);
        // SAFETY : lecture d'un octet par le noyau, qui répond par une erreur si l'adresse n'existe pas.
        unsafe { mach_vm_read_overwrite(task(), address, 1, &mut byte, &mut read) == 0 }
    }

    /// Envoie des octets quelconques comme message Mach.
    fn send_raw(to: &SendRight, bits: u32, body: &[u32]) {
        let size = (size_of::<Header>() + size_of_val(body)) as u32;
        let header = [bits | u32::from(COPY_SEND), size, to.0, 0, 0, 9];
        let mut words = [&header[..], body].concat();
        // SAFETY : message initialisé, de la taille annoncée.
        check(unsafe { mach_msg(words.as_mut_ptr().cast(), SEND | SEND_TIMEOUT, size, 0, NULL, 0, NULL) }).unwrap();
    }

    #[test]
    fn a_message_carries_a_right_a_number_and_its_sender() {
        let (port, other) = (ReceivePort::new(4).unwrap(), ReceivePort::new(4).unwrap());
        let to_port = send_right(&port);
        to_port.send(7, 0x1234_5678_9ABC_DEF0, Right::To(&other), Some(NOW)).unwrap();
        let received = port.receive(NOW).unwrap();
        assert_eq!(received.sender().unwrap().pid(), std::process::id().cast_signed());
        let content = received.content().unwrap();
        assert_eq!((content.id, content.value), (7, 0x1234_5678_9ABC_DEF0));
        // Le droit reçu mène bien à l'autre port.
        content.right.send(8, 1, Right::Copy(&to_port), Some(NOW)).unwrap();
        assert_eq!(other.receive(NOW).unwrap().content().unwrap().id, 8);
    }

    #[test]
    fn a_refused_message_releases_its_right() {
        let (port, other) = (ReceivePort::new(4).unwrap(), ReceivePort::new(4).unwrap());
        let (to_port, right) = (send_right(&port), send_right(&other));
        let before = send_references(right.0);
        let descriptor = [right.0, 0, u32::from(COPY_SEND) << 16];
        // Un mot au lieu de deux : reçu, puis refusé.
        send_raw(&to_port, COMPLEX, &[&[1][..], &descriptor, &[0]].concat());
        let received = port.receive(NOW).unwrap();
        assert!(send_references(right.0) > before, "le message porte le droit");
        assert!(received.content().is_none());
        assert_eq!(send_references(right.0), before);
        // Deux droits au lieu d'un : trop grand, le noyau le détruit.
        send_raw(&to_port, COMPLEX, &[&[2][..], &descriptor, &descriptor].concat());
        assert_eq!(port.receive(NOW).err().unwrap().kind(), io::ErrorKind::InvalidData);
        assert_eq!(send_references(right.0), before);
        assert_eq!(port.receive(NOW).err().unwrap().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn a_message_without_a_right_or_too_long_is_refused() {
        let port = ReceivePort::new(4).unwrap();
        let to_port = send_right(&port);
        // Un nom de port écrit comme une donnée ne doit pas être pris pour un droit.
        send_raw(&to_port, 0, &[1, to_port.0, 0, u32::from(MOVE_SEND) << 16, 0, 0]);
        let before = send_references(to_port.0);
        assert!(port.receive(NOW).unwrap().content().is_none());
        assert_eq!(send_references(to_port.0), before);
        send_raw(&to_port, 0, &[0; 200]);
        assert!(port.receive(NOW).is_err());
        assert!(port.receive(NOW).is_err(), "file vide");
    }

    #[test]
    fn memory_attached_to_a_refused_message_is_freed() {
        const SIZE: u64 = 1 << 20;
        let port = ReceivePort::new(4).unwrap();
        let to_port = send_right(&port);
        for kind in [MEMORY_DESCRIPTOR, VOLATILE_MEMORY_DESCRIPTOR] {
            let mut memory = 0u64;
            // SAFETY : sortie possédée ; mémoire libérée ci-dessous.
            check(unsafe { mach_vm_allocate(task(), &mut memory, SIZE, 1) }).unwrap();
            let virtual_copy = 1u32 << 8;
            let body = [1, memory as u32, (memory >> 32) as u32, virtual_copy | u32::from(kind) << 24, SIZE as u32];
            send_raw(&to_port, COMPLEX, &body);
            // SAFETY : mémoire allouée ci-dessus, déjà copiée par l'envoi.
            check(unsafe { mach_vm_deallocate(task(), memory, SIZE) }).unwrap();

            let received = port.receive(NOW).unwrap();
            let copy: [u32; 2] = received.read(FIRST_DESCRIPTOR).unwrap();
            let copy = u64::from(copy[0]) | u64::from(copy[1]) << 32;
            assert!(is_mapped(copy), "type {kind}");
            assert!(received.content().is_none());
            assert!(!is_mapped(copy), "type {kind} : mémoire laissée dans le processus");
        }
    }

    #[test]
    fn a_full_queue_makes_the_sender_wait() {
        let port = ReceivePort::new(1).unwrap();
        let to_port = send_right(&port);
        let send = || to_port.send(1, 1, Right::Copy(&to_port), Some(Duration::from_millis(20)));
        send().unwrap();
        assert!(send().is_err());
        port.receive(NOW).unwrap();
        send().unwrap();
    }

    #[test]
    fn a_registered_name_disappears_with_its_port() {
        let name = format!("dev.utsushi.zz-test.{}", std::process::id());
        let port = ReceivePort::check_in(&name).unwrap();
        SendRight::look_up(&name).unwrap().send(3, 0, Right::To(&port), Some(NOW)).unwrap();
        assert_eq!(port.receive(NOW).unwrap().content().unwrap().id, 3);
        drop(port);
        assert!(SendRight::look_up(&name).is_err());
    }
}
