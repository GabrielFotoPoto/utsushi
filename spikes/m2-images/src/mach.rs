//! Messages Mach entre le principal et le fils : rendez-vous par un nom de bootstrap aleatoire et ephemere, puis
//! deux ports prives. Chaque message recu garde son tampon d'origine (`Received`) : sa forme est verifiee avant
//! toute lecture de la charge, un seul droit attendu en est extrait explicitement, et tout ce qui n'a pas ete pris
//! est detruit dans ce meme tampon (`mach_msg_destroy`). Le jeton d'audit du noyau donne le PID de l'emetteur.

#![allow(non_camel_case_types)]

use std::ffi::{c_char, CString};
use std::mem::{offset_of, size_of};
use std::time::Instant;

pub type mach_port_t = u32;
pub type kern_return_t = i32;

pub const MACH_PORT_NULL: mach_port_t = 0;
const MACH_PORT_RIGHT_RECEIVE: u32 = 1;
pub const MACH_MSG_TYPE_MOVE_SEND: u8 = 17;
pub const MACH_MSG_TYPE_COPY_SEND: u8 = 19;
pub const MACH_MSG_TYPE_MAKE_SEND: u8 = 20;
/// Disposition d'un droit d'envoi a la reception.
const MACH_MSG_TYPE_PORT_SEND: u8 = MACH_MSG_TYPE_MOVE_SEND;
const MACH_MSGH_BITS_COMPLEX: u32 = 0x8000_0000;
const MACH_MSG_PORT_DESCRIPTOR: u8 = 0;
const MACH_SEND_MSG: i32 = 1;
const MACH_RCV_MSG: i32 = 2;
const MACH_SEND_TIMEOUT: i32 = 0x10;
const MACH_RCV_TIMEOUT: i32 = 0x100;
/// Remorque de format 0 avec les elements jusqu'au jeton d'audit.
const MACH_RCV_TRAILER_AUDIT: i32 = 3 << 24;
const MACH_MSG_TRAILER_FORMAT_0: u32 = 0;
pub const MACH_RCV_TIMED_OUT: kern_return_t = 0x1000_4003;
/// Message recu mais corps incompletement transfere ; peut etre combine aux bits de penurie de ressources.
const MACH_RCV_BODY_ERROR: kern_return_t = 0x1000_400c;
const MACH_MSG_RESOURCE_BITS: kern_return_t = 0x3c00;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Header {
    pub bits: u32,
    pub size: u32,
    pub remote: mach_port_t,
    pub local: mach_port_t,
    pub voucher: mach_port_t,
    pub id: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct PortDescriptor {
    name: mach_port_t,
    pad1: u32,
    pad2: u16,
    disposition: u8,
    kind: u8,
}

pub const PAYLOAD_WORDS: usize = 12;

/// Message du spike : toujours complexe, zero ou un descripteur de port, charge fixe.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct Message {
    header: Header,
    descriptor_count: u32,
    port: PortDescriptor,
    payload: [u32; PAYLOAD_WORDS],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AuditTrailer {
    kind: u32,
    size: u32,
    seqno: u32,
    sender: [u32; 2],
    audit: [u32; 8],
}

const RECEIVE_BYTES: usize = (size_of::<Message>() + size_of::<AuditTrailer>() + 64).next_multiple_of(8);

/// Tampon de reception : un message plus grand est refuse par le noyau (MACH_RCV_TOO_LARGE) et detruit par lui.
#[repr(C, align(8))]
struct ReceiveBuffer {
    bytes: [u8; RECEIVE_BYTES],
}

extern "C" {
    static mach_task_self_: mach_port_t;
    static bootstrap_port: mach_port_t;
    fn mach_port_allocate(task: mach_port_t, right: u32, name: *mut mach_port_t) -> kern_return_t;
    fn mach_port_deallocate(task: mach_port_t, name: mach_port_t) -> kern_return_t;
    fn mach_port_mod_refs(task: mach_port_t, name: mach_port_t, right: u32, delta: i32) -> kern_return_t;
    fn mach_msg(
        msg: *mut Header,
        option: i32,
        send_size: u32,
        rcv_size: u32,
        rcv_name: mach_port_t,
        timeout: u32,
        notify: mach_port_t,
    ) -> kern_return_t;
    fn mach_msg_destroy(msg: *mut Header);
    fn mach_port_get_attributes(
        task: mach_port_t,
        name: mach_port_t,
        flavor: i32,
        info: *mut u32,
        count: *mut u32,
    ) -> kern_return_t;
    fn bootstrap_check_in(bp: mach_port_t, name: *const c_char, sp: *mut mach_port_t) -> kern_return_t;
    fn bootstrap_look_up(bp: mach_port_t, name: *const c_char, sp: *mut mach_port_t) -> kern_return_t;
}

fn task() -> mach_port_t {
    // SAFETY : variable globale initialisee par le chargeur, jamais modifiee.
    unsafe { mach_task_self_ }
}

/// Droit d'envoi possede, libere a la fin.
#[derive(Debug)]
pub struct SendRight(mach_port_t);

impl SendRight {
    pub fn name(&self) -> mach_port_t {
        self.0
    }
}

impl Drop for SendRight {
    fn drop(&mut self) {
        if self.0 != MACH_PORT_NULL {
            // SAFETY : droit d'envoi possede par cette structure.
            unsafe { mach_port_deallocate(task(), self.0) };
        }
    }
}

/// Message recu, dans son tampon d'origine. Ce qui n'en a pas ete extrait est detruit a la fin.
pub struct Received {
    buffer: Box<ReceiveBuffer>,
    live: bool,
}

/// Contenu d'un message de forme conforme : la charge, et le droit d'envoi s'il en portait un (desormais possede).
#[derive(Debug)]
pub struct Parsed {
    pub id: i32,
    pub payload: [u32; PAYLOAD_WORDS],
    pub port: Option<SendRight>,
}

impl Received {
    fn header(&self) -> Header {
        // SAFETY : le tampon commence par un en-tete Mach ecrit par le noyau ; lecture non alignee tolerée.
        unsafe { std::ptr::read_unaligned(self.buffer.bytes.as_ptr().cast::<Header>()) }
    }

    pub fn id(&self) -> i32 {
        self.header().id
    }

    /// PID de l'emetteur selon le jeton d'audit, si la remorque est bien celle demandee.
    pub fn sender_pid(&self) -> Option<i32> {
        let size = self.header().size as usize;
        let offset = size.next_multiple_of(4);
        if offset + size_of::<AuditTrailer>() > self.buffer.bytes.len() {
            return None;
        }
        // SAFETY : remorque ecrite par le noyau a la suite du message, dans les bornes du tampon (controle ci-dessus).
        let trailer =
            unsafe { std::ptr::read_unaligned(self.buffer.bytes.as_ptr().add(offset).cast::<AuditTrailer>()) };
        (trailer.kind == MACH_MSG_TRAILER_FORMAT_0 && trailer.size as usize >= size_of::<AuditTrailer>())
            .then_some(trailer.audit[5] as i32)
    }

    /// Verifie la forme exacte du message (taille, aucun port de reponse, `ports` descripteurs de droit d'envoi)
    /// et en extrait le contenu. Un message hors forme est rendu tel quel (il sera detruit avec ses droits).
    pub fn parse(mut self, ports: u32) -> Result<Parsed, Received> {
        let header = self.header();
        // SAFETY : la taille du message est controlee avant toute lecture au-dela de l'en-tete.
        let message = (header.size as usize == size_of::<Message>())
            .then(|| unsafe { std::ptr::read_unaligned(self.buffer.bytes.as_ptr().cast::<Message>()) });
        let Some(message) = message else { return Err(self) };
        let port_ok = message.port.kind == MACH_MSG_PORT_DESCRIPTOR
            && message.port.disposition == MACH_MSG_TYPE_PORT_SEND
            && message.port.name != MACH_PORT_NULL;
        let shape_ok = header.bits & MACH_MSGH_BITS_COMPLEX != 0
            && header.remote == MACH_PORT_NULL
            && header.voucher == MACH_PORT_NULL
            && message.descriptor_count == ports
            && (ports == 0 || port_ok);
        if !shape_ok {
            return Err(self);
        }
        self.live = false;
        Ok(Parsed {
            id: header.id,
            payload: message.payload,
            // Construit seulement si un descripteur a ete valide : sans descripteur, ce champ est une donnee du pair.
            port: if ports == 1 { Some(SendRight(message.port.name)) } else { None },
        })
    }
}

impl Drop for Received {
    fn drop(&mut self) {
        if self.live {
            // SAFETY : message complet recu par `mach_msg` dans ce tampon, droits non extraits.
            unsafe { mach_msg_destroy(self.buffer.bytes.as_mut_ptr().cast::<Header>()) };
        }
    }
}

impl std::fmt::Debug for Received {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Received(id {})", self.id())
    }
}

/// Port de reception possede (droit detruit a la fin).
pub struct ReceivePort(pub mach_port_t);

impl ReceivePort {
    pub fn new() -> Result<ReceivePort, String> {
        let mut name = MACH_PORT_NULL;
        // SAFETY : pointeur de sortie valide.
        let kr = unsafe { mach_port_allocate(task(), MACH_PORT_RIGHT_RECEIVE, &mut name) };
        if kr != 0 {
            return Err(format!("mach_port_allocate : {kr:#x}"));
        }
        Ok(ReceivePort(name))
    }

    /// Enregistre un nom de bootstrap et en prend le droit de reception (rendez-vous).
    pub fn check_in(name: &str) -> Result<ReceivePort, String> {
        let c = CString::new(name).map_err(|_| "nom invalide")?;
        let mut port = MACH_PORT_NULL;
        // SAFETY : chaine C valide, pointeur de sortie valide.
        let kr = unsafe { bootstrap_check_in(bootstrap_port, c.as_ptr(), &mut port) };
        if kr != 0 {
            return Err(format!("bootstrap_check_in : {kr:#x}"));
        }
        Ok(ReceivePort(port))
    }

    /// Recoit un message avant l'echeance absolue `deadline` ; une echeance depassee rend MACH_RCV_TIMED_OUT sans
    /// recevoir. Toute autre erreur est rendue telle quelle : l'appelant la traite comme une faute du pair. Un
    /// message partiel (MACH_RCV_BODY_ERROR) est d'abord detruit dans son tampon.
    pub fn receive(&self, deadline: Instant) -> Result<Received, kern_return_t> {
        let now = Instant::now();
        if now > deadline {
            return Err(MACH_RCV_TIMED_OUT);
        }
        self.receive_within(deadline - now)
    }

    /// Recoit un message deja en attente, sans attendre (sondage).
    pub fn poll(&self) -> Result<Received, kern_return_t> {
        self.receive_within(std::time::Duration::ZERO)
    }

    fn receive_within(&self, remaining: std::time::Duration) -> Result<Received, kern_return_t> {
        let timeout = u32::try_from(remaining.as_millis()).unwrap_or(u32::MAX);
        let mut buffer = Box::new(ReceiveBuffer { bytes: [0; RECEIVE_BYTES] });
        // SAFETY : tampon possede, assez grand pour le message du spike et la remorque d'audit.
        let kr = unsafe {
            mach_msg(
                buffer.bytes.as_mut_ptr().cast::<Header>(),
                MACH_RCV_MSG | MACH_RCV_TIMEOUT | MACH_RCV_TRAILER_AUDIT,
                0,
                RECEIVE_BYTES as u32,
                self.0,
                timeout,
                MACH_PORT_NULL,
            )
        };
        if kr & !MACH_MSG_RESOURCE_BITS == MACH_RCV_BODY_ERROR {
            drop(Received { buffer, live: true });
            return Err(kr);
        }
        if kr != 0 {
            return Err(kr);
        }
        Ok(Received { buffer, live: true })
    }

    pub fn name(&self) -> mach_port_t {
        self.0
    }

    /// Nombre de messages en attente sur ce port (MACH_PORT_RECEIVE_STATUS, champ mps_msgcount).
    pub fn queued(&self) -> Result<u32, String> {
        const MACH_PORT_RECEIVE_STATUS: i32 = 2;
        let mut status = [0u32; 10];
        let mut count = status.len() as u32;
        // SAFETY : tampon de 10 mots (mach_port_status_t), compte a jour.
        let kr = unsafe {
            mach_port_get_attributes(task(), self.0, MACH_PORT_RECEIVE_STATUS, status.as_mut_ptr(), &mut count)
        };
        if kr != 0 {
            return Err(format!("mach_port_get_attributes : {kr:#x}"));
        }
        Ok(status[4])
    }
}

impl Drop for ReceivePort {
    fn drop(&mut self) {
        // SAFETY : droit de reception possede par cette structure.
        unsafe { mach_port_mod_refs(task(), self.0, MACH_PORT_RIGHT_RECEIVE, -1) };
    }
}

/// Cherche un nom de bootstrap (cote fils, avant le confinement).
pub fn look_up(name: &str) -> Result<SendRight, String> {
    let c = CString::new(name).map_err(|_| "nom invalide")?;
    let mut port = MACH_PORT_NULL;
    // SAFETY : chaine C valide, pointeur de sortie valide.
    let kr = unsafe { bootstrap_look_up(bootstrap_port, c.as_ptr(), &mut port) };
    if kr != 0 {
        return Err(format!("bootstrap_look_up : {kr:#x}"));
    }
    Ok(SendRight(port))
}

/// Port joint a un message envoye.
pub enum Attach {
    None,
    /// Droit d'envoi fabrique a partir d'un droit de reception (MAKE_SEND).
    MakeSend(mach_port_t),
    /// Droit d'envoi cede au destinataire (MOVE_SEND). En cas d'echec, le noyau le detruit ou le rend sous un nom
    /// eventuellement nouveau (pseudo-reception) : on ne touche plus au nom d'origine (fuite possible sur ce chemin
    /// d'erreur, jamais de liberation d'un droit qui ne serait plus le notre). L'appelant abandonne alors la session.
    MoveSend(mach_port_t),
}

/// Envoie un message a `remote`, avec au plus un port.
pub fn send(
    remote: &SendRight,
    id: i32,
    attach: Attach,
    payload: &[u32],
    timeout_ms: u32,
) -> Result<(), kern_return_t> {
    let mut message = Message::default();
    message.header.bits = MACH_MSG_TYPE_COPY_SEND as u32 | MACH_MSGH_BITS_COMPLEX;
    message.header.size = size_of::<Message>() as u32;
    message.header.remote = remote.0;
    message.header.id = id;
    let moved = match attach {
        Attach::None => None,
        Attach::MakeSend(name) => Some((name, MACH_MSG_TYPE_MAKE_SEND)),
        Attach::MoveSend(name) => Some((name, MACH_MSG_TYPE_MOVE_SEND)),
    };
    // Un descripteur nul garde une taille fixe ; il n'est pas compte.
    message.port.kind = MACH_MSG_PORT_DESCRIPTOR;
    if let Some((name, disposition)) = moved {
        message.descriptor_count = 1;
        message.port = PortDescriptor { name, pad1: 0, pad2: 0, disposition, kind: MACH_MSG_PORT_DESCRIPTOR };
    }
    let n = payload.len().min(PAYLOAD_WORDS);
    message.payload[..n].copy_from_slice(&payload[..n]);
    // SAFETY : message initialise, taille exacte.
    let kr = unsafe {
        mach_msg(
            &mut message.header,
            MACH_SEND_MSG | MACH_SEND_TIMEOUT,
            size_of::<Message>() as u32,
            0,
            MACH_PORT_NULL,
            timeout_ms,
            MACH_PORT_NULL,
        )
    };
    if kr != 0 {
        return Err(kr);
    }
    Ok(())
}

/// Octets aleatoires du noyau (nom de rendez-vous imprevisible).
pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    // SAFETY : tampon valide d'au plus 256 octets.
    let rc = unsafe { libc::getentropy(buf.as_mut_ptr().cast(), buf.len()) };
    assert_eq!(rc, 0, "getentropy");
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

const _: () = assert!(offset_of!(Message, payload) + PAYLOAD_WORDS * 4 == size_of::<Message>());
