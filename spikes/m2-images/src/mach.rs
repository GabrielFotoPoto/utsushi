//! Messages Mach entre le principal et le fils : rendez-vous par un nom de bootstrap aleatoire et ephemere, puis
//! deux ports prives. Chaque message recu porte le jeton d'audit du noyau : le principal n'accepte que le PID du
//! fils qu'il a lance. Un message refuse est detruit (`mach_msg_destroy`), ce qui libere les droits qu'il portait.

#![allow(non_camel_case_types)]

use std::ffi::{c_char, CString};
use std::mem::size_of;

pub type mach_port_t = u32;
pub type kern_return_t = i32;

pub const MACH_PORT_NULL: mach_port_t = 0;
const MACH_PORT_RIGHT_RECEIVE: u32 = 1;
pub const MACH_MSG_TYPE_MOVE_SEND: u8 = 17;
pub const MACH_MSG_TYPE_COPY_SEND: u8 = 19;
pub const MACH_MSG_TYPE_MAKE_SEND: u8 = 20;
/// Disposition d'un droit d'envoi a la reception.
pub const MACH_MSG_TYPE_PORT_SEND: u8 = MACH_MSG_TYPE_MOVE_SEND;
const MACH_MSGH_BITS_COMPLEX: u32 = 0x8000_0000;
const MACH_MSG_PORT_DESCRIPTOR: u8 = 0;
const MACH_SEND_MSG: i32 = 1;
const MACH_RCV_MSG: i32 = 2;
const MACH_SEND_TIMEOUT: i32 = 0x10;
const MACH_RCV_TIMEOUT: i32 = 0x100;
const MACH_RCV_TRAILER_AUDIT: i32 = 3 << 24;
pub const MACH_RCV_TIMED_OUT: kern_return_t = 0x1000_4003;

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
pub struct PortDescriptor {
    pub name: mach_port_t,
    pad1: u32,
    pad2: u16,
    pub disposition: u8,
    pub kind: u8,
}

pub const PAYLOAD_WORDS: usize = 12;

/// Message du spike : toujours complexe, zero ou un descripteur de port, charge fixe.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Message {
    pub header: Header,
    pub descriptor_count: u32,
    pub port: PortDescriptor,
    pub payload: [u32; PAYLOAD_WORDS],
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

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ReceiveBuffer {
    message: Message,
    trailer: AuditTrailer,
    spare: [u32; 16],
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
    fn bootstrap_check_in(bp: mach_port_t, name: *const c_char, sp: *mut mach_port_t) -> kern_return_t;
    fn bootstrap_look_up(bp: mach_port_t, name: *const c_char, sp: *mut mach_port_t) -> kern_return_t;
}

fn task() -> mach_port_t {
    // SAFETY : variable globale initialisee par le chargeur, jamais modifiee.
    unsafe { mach_task_self_ }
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

    /// Recoit un message ; rend aussi le PID de l'emetteur (jeton d'audit du noyau).
    pub fn receive(&self, timeout_ms: u32) -> Result<(Message, i32), kern_return_t> {
        let mut buffer = ReceiveBuffer::default();
        // SAFETY : tampon assez grand pour le message du spike et la remorque d'audit.
        let kr = unsafe {
            mach_msg(
                &mut buffer.message.header,
                MACH_RCV_MSG | MACH_RCV_TIMEOUT | MACH_RCV_TRAILER_AUDIT,
                0,
                size_of::<ReceiveBuffer>() as u32,
                self.0,
                timeout_ms,
                MACH_PORT_NULL,
            )
        };
        if kr != 0 {
            return Err(kr);
        }
        let size = buffer.message.header.size as usize;
        // La remorque suit le message, a la taille annoncee par l'en-tete (alignee sur 4).
        let pid = if size == size_of::<Message>() { buffer.trailer.audit[5] as i32 } else { -1 };
        Ok((buffer.message, pid))
    }
}

impl Drop for ReceivePort {
    fn drop(&mut self) {
        // SAFETY : droit de reception possede par cette structure.
        unsafe { mach_port_mod_refs(task(), self.0, MACH_PORT_RIGHT_RECEIVE, -1) };
    }
}

/// Cherche un nom de bootstrap (cote fils, avant le confinement).
pub fn look_up(name: &str) -> Result<mach_port_t, String> {
    let c = CString::new(name).map_err(|_| "nom invalide")?;
    let mut port = MACH_PORT_NULL;
    // SAFETY : chaine C valide, pointeur de sortie valide.
    let kr = unsafe { bootstrap_look_up(bootstrap_port, c.as_ptr(), &mut port) };
    if kr != 0 {
        return Err(format!("bootstrap_look_up : {kr:#x}"));
    }
    Ok(port)
}

/// Libere un droit d'envoi recu.
pub fn release_send(port: mach_port_t) {
    if port != MACH_PORT_NULL {
        // SAFETY : droit d'envoi possede par l'appelant.
        unsafe { mach_port_deallocate(task(), port) };
    }
}

/// Detruit un message recu et les droits qu'il porte encore.
pub fn destroy(mut message: Message) {
    // SAFETY : message recu par `mach_msg`, droits non encore consommes.
    unsafe { mach_msg_destroy(&mut message.header) };
}

/// Envoie un message a `remote`, avec au plus un port (`port`, `disposition`).
pub fn send(
    remote: mach_port_t,
    id: i32,
    port: Option<(mach_port_t, u8)>,
    payload: &[u32],
    timeout_ms: u32,
) -> Result<(), kern_return_t> {
    let mut message = Message::default();
    message.header.bits = MACH_MSG_TYPE_COPY_SEND as u32 | MACH_MSGH_BITS_COMPLEX;
    message.header.size = size_of::<Message>() as u32;
    message.header.remote = remote;
    message.header.id = id;
    if let Some((name, disposition)) = port {
        message.descriptor_count = 1;
        message.port = PortDescriptor { name, pad1: 0, pad2: 0, disposition, kind: MACH_MSG_PORT_DESCRIPTOR };
    } else {
        // Un descripteur nul garde une taille fixe ; il n'est pas compte.
        message.port.kind = MACH_MSG_PORT_DESCRIPTOR;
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
    if kr == 0 {
        Ok(())
    } else {
        Err(kr)
    }
}

/// Le message porte-t-il exactement un droit d'envoi ?
pub fn carried_send_right(message: &Message) -> Option<mach_port_t> {
    (message.header.bits & MACH_MSGH_BITS_COMPLEX != 0
        && message.descriptor_count == 1
        && message.port.kind == MACH_MSG_PORT_DESCRIPTOR
        && message.port.disposition == MACH_MSG_TYPE_PORT_SEND
        && message.port.name != MACH_PORT_NULL)
        .then_some(message.port.name)
}

/// Octets aleatoires du noyau (nom de rendez-vous imprevisible).
pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    // SAFETY : tampon valide d'au plus 256 octets.
    let rc = unsafe { libc::getentropy(buf.as_mut_ptr().cast(), buf.len()) };
    assert_eq!(rc, 0, "getentropy");
    buf.iter().map(|b| format!("{b:02x}")).collect()
}
