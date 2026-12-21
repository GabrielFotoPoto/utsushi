//! Services media sous le profil du role, apres un confinement pose avant `execve` (le spike M.2 confinait le fils
//! apres le chargement des bibliotheques) : session de decodage materiel VideoToolbox, IOSurface, convertisseur
//! AudioToolbox AAC, memoire partagee fournie par le principal. Appels C directs, sans dependance nouvelle.

use std::ffi::c_void;
use std::os::fd::RawFd;

type CFTypeRef = *const c_void;
type OSStatus = i32;

#[repr(C)]
struct AudioStreamBasicDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct AudioStreamPacketDescription {
    start_offset: i64,
    variable_frames_in_packet: u32,
    data_byte_size: u32,
}

#[repr(C)]
struct AudioBuffer {
    channels: u32,
    size: u32,
    data: *mut c_void,
}

#[repr(C)]
struct AudioBufferList {
    count: u32,
    buffers: [AudioBuffer; 1],
}

type InputProc = extern "C" fn(
    *const c_void,
    *mut u32,
    *mut AudioBufferList,
    *mut *mut AudioStreamPacketDescription,
    *mut c_void,
) -> OSStatus;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFBooleanTrue: CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    fn CFDictionaryCreate(
        a: CFTypeRef,
        k: *const CFTypeRef,
        v: *const CFTypeRef,
        n: isize,
        kc: *const c_void,
        vc: *const c_void,
    ) -> CFTypeRef;
    fn CFNumberCreate(a: CFTypeRef, kind: isize, value: *const c_void) -> CFTypeRef;
    fn CFRelease(o: CFTypeRef);
}

#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
        a: CFTypeRef,
        count: usize,
        sets: *const *const u8,
        sizes: *const usize,
        nal_len: i32,
        out: *mut CFTypeRef,
    ) -> OSStatus;
}

#[link(name = "VideoToolbox", kind = "framework")]
extern "C" {
    static kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder: CFTypeRef;
    fn VTDecompressionSessionCreate(
        a: CFTypeRef,
        desc: CFTypeRef,
        spec: CFTypeRef,
        attrs: CFTypeRef,
        callback: *const c_void,
        out: *mut CFTypeRef,
    ) -> OSStatus;
    fn VTDecompressionSessionInvalidate(s: CFTypeRef);
}

#[link(name = "IOSurface", kind = "framework")]
extern "C" {
    static kIOSurfaceWidth: CFTypeRef;
    static kIOSurfaceHeight: CFTypeRef;
    static kIOSurfaceBytesPerElement: CFTypeRef;
    fn IOSurfaceCreate(props: CFTypeRef) -> CFTypeRef;
}

#[link(name = "AudioToolbox", kind = "framework")]
extern "C" {
    fn AudioConverterNew(
        from: *const AudioStreamBasicDescription,
        to: *const AudioStreamBasicDescription,
        out: *mut CFTypeRef,
    ) -> OSStatus;
    fn AudioConverterFillComplexBuffer(
        c: CFTypeRef,
        proc_: InputProc,
        user: *mut c_void,
        frames: *mut u32,
        out: *mut AudioBufferList,
        descs: *mut AudioStreamPacketDescription,
    ) -> OSStatus;
    fn AudioConverterDispose(c: CFTypeRef) -> OSStatus;
}

/// SPS et PPS d'un flux H.264 1280x720 produit par VideoToolbox (spike M.2, `media/h264-720p30.m2v`).
const SPS: [u8; 10] = [0x27, 0x4d, 0x00, 0x1f, 0xab, 0x40, 0x28, 0x02, 0xdc, 0x80];
const PPS: [u8; 4] = [0x28, 0xee, 0x3c, 0x80];

fn line(name: &str, status: OSStatus) {
    println!("MEDIA {name} {}", if status == 0 { "OK".to_string() } else { format!("ECHEC {status}") });
}

/// Session de decodage materiel H.264 (decodeur materiel exige, sans repli logiciel).
fn vt_session() -> OSStatus {
    unsafe {
        let mut desc: CFTypeRef = std::ptr::null();
        let sets = [SPS.as_ptr(), PPS.as_ptr()];
        let sizes = [SPS.len(), PPS.len()];
        let rc = CMVideoFormatDescriptionCreateFromH264ParameterSets(
            std::ptr::null(),
            2,
            sets.as_ptr(),
            sizes.as_ptr(),
            4,
            &mut desc,
        );
        if rc != 0 {
            return rc;
        }
        let keys = [kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder];
        let values = [kCFBooleanTrue];
        let spec = CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        );
        let mut session: CFTypeRef = std::ptr::null();
        let rc = VTDecompressionSessionCreate(
            std::ptr::null(),
            desc,
            spec,
            std::ptr::null(),
            std::ptr::null(),
            &mut session,
        );
        if rc == 0 {
            VTDecompressionSessionInvalidate(session);
            CFRelease(session);
        }
        CFRelease(spec);
        CFRelease(desc);
        rc
    }
}

fn iosurface() -> OSStatus {
    unsafe {
        let (w, h, bpe): (i32, i32, i32) = (64, 64, 4);
        const SINT32: isize = 3;
        let nums = [w, h, bpe].map(|v| CFNumberCreate(std::ptr::null(), SINT32, (&v as *const i32).cast()));
        let keys = [kIOSurfaceWidth, kIOSurfaceHeight, kIOSurfaceBytesPerElement];
        let props = CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            nums.as_ptr(),
            3,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        );
        let s = IOSurfaceCreate(props);
        nums.iter().for_each(|n| CFRelease(*n));
        CFRelease(props);
        if s.is_null() {
            return -1;
        }
        CFRelease(s);
        0
    }
}

/// Paquet AAC-LC silencieux (stereo).
const AAC_SILENCE: [u8; 9] = [0x21, 0x00, 0x49, 0x90, 0x02, 0x19, 0x00, 0x23, 0x80];

struct Feed {
    packet: AudioStreamPacketDescription,
    given: bool,
}

extern "C" fn feed(
    _c: *const c_void,
    packets: *mut u32,
    data: *mut AudioBufferList,
    descs: *mut *mut AudioStreamPacketDescription,
    user: *mut c_void,
) -> OSStatus {
    // SAFETY : `user` est le `Feed` de `aac_decode`, vivant pendant l'appel ; tampons fournis par AudioToolbox.
    unsafe {
        let feed = &mut *user.cast::<Feed>();
        if feed.given {
            *packets = 0;
            return 1; // plus de donnees
        }
        feed.given = true;
        *packets = 1;
        (*data).buffers[0] =
            AudioBuffer { channels: 2, size: AAC_SILENCE.len() as u32, data: AAC_SILENCE.as_ptr() as *mut c_void };
        if !descs.is_null() {
            *descs = &mut feed.packet;
        }
        0
    }
}

/// Convertisseur AAC vers PCM, puis decodage d'un paquet : statut de creation, puis de decodage.
fn aac_decode() -> (OSStatus, OSStatus) {
    let aac = AudioStreamBasicDescription {
        sample_rate: 44100.0,
        format_id: u32::from_be_bytes(*b"aac "),
        format_flags: 0,
        bytes_per_packet: 0,
        frames_per_packet: 1024,
        bytes_per_frame: 0,
        channels_per_frame: 2,
        bits_per_channel: 0,
        reserved: 0,
    };
    let pcm = AudioStreamBasicDescription {
        sample_rate: 44100.0,
        format_id: u32::from_be_bytes(*b"lpcm"),
        format_flags: 1 | 8, // flottant, compact
        bytes_per_packet: 8,
        frames_per_packet: 1,
        bytes_per_frame: 8,
        channels_per_frame: 2,
        bits_per_channel: 32,
        reserved: 0,
    };
    unsafe {
        let mut conv: CFTypeRef = std::ptr::null();
        let rc = AudioConverterNew(&aac, &pcm, &mut conv);
        if rc != 0 {
            return (rc, rc);
        }
        // Tampon rempli d'une valeur temoin (NaN) : un PCM fini prouve que le decodeur a bien ecrit.
        let mut out = vec![f32::NAN; 2048];
        let mut list = AudioBufferList {
            count: 1,
            buffers: [AudioBuffer { channels: 2, size: (out.len() * 4) as u32, data: out.as_mut_ptr().cast() }],
        };
        let mut feed_state = Feed {
            packet: AudioStreamPacketDescription {
                start_offset: 0,
                variable_frames_in_packet: 0,
                data_byte_size: AAC_SILENCE.len() as u32,
            },
            given: false,
        };
        let mut frames: u32 = 1024;
        let rc = AudioConverterFillComplexBuffer(
            conv,
            feed,
            (&mut feed_state as *mut Feed).cast(),
            &mut frames,
            &mut list,
            std::ptr::null_mut(),
        );
        AudioConverterDispose(conv);
        // Fin des donnees signalee par le rappel (1) apres un paquet decode : succes si des trames sont sorties et
        // si le PCM est bien celui d'un paquet silencieux (valeurs finies, quasi nulles).
        let pcm_ok = out[..(frames as usize * 2).min(out.len())].iter().all(|v| v.is_finite() && v.abs() < 1e-3);
        let decoded = if (rc == 0 || rc == 1) && frames > 0 && pcm_ok {
            0
        } else if rc != 0 {
            rc
        } else {
            -2
        };
        (0, decoded) // creation reussie : sinon retour anticipe ci-dessus
    }
}

/// Memoire partagee creee par le principal et transmise par descripteur : le fils la projette et y ecrit un motif.
fn shm(fd: RawFd) -> OSStatus {
    const LEN: usize = 1 << 20;
    unsafe {
        let p = libc::mmap(std::ptr::null_mut(), LEN, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0);
        if p == libc::MAP_FAILED {
            return std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
        }
        let bytes = std::slice::from_raw_parts_mut(p.cast::<u8>(), LEN);
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        libc::munmap(p, LEN);
    }
    0
}

/// AudioToolbox en dernier : hors du role audio, il fait tomber le fils (SIGBUS) au lieu de rendre une erreur.
pub fn checks(shm_fd: Option<RawFd>) {
    if let Some(fd) = shm_fd {
        line("memoire-partagee", shm(fd));
    }
    line("vt-session-materielle", vt_session());
    line("iosurface", iosurface());
    println!("MEDIA aac-tentative");
    let (created, decoded) = aac_decode();
    line("aac-convertisseur", created);
    line("aac-decodage", decoded);
}

/// Cote principal : cree l'objet de memoire partagee, le retire aussitot de l'espace de noms, le dimensionne.
pub fn create_shm() -> Result<std::os::fd::OwnedFd, String> {
    use std::os::fd::FromRawFd;
    let name = std::ffi::CString::new(format!("/utsushi-m1-{}", std::process::id())).unwrap();
    unsafe {
        let fd = libc::shm_open(name.as_ptr(), libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600);
        if fd < 0 {
            return Err(format!("shm_open : {}", std::io::Error::last_os_error()));
        }
        libc::shm_unlink(name.as_ptr());
        if libc::ftruncate(fd, 1 << 20) != 0 {
            libc::close(fd);
            return Err(format!("ftruncate : {}", std::io::Error::last_os_error()));
        }
        Ok(std::os::fd::OwnedFd::from_raw_fd(fd))
    }
}

/// Cote principal : le motif ecrit par le fils est-il la ?
pub fn shm_holds_pattern(fd: RawFd) -> bool {
    const LEN: usize = 1 << 20;
    unsafe {
        let p = libc::mmap(std::ptr::null_mut(), LEN, libc::PROT_READ, libc::MAP_SHARED, fd, 0);
        if p == libc::MAP_FAILED {
            return false;
        }
        let ok = std::slice::from_raw_parts(p.cast::<u8>(), LEN).iter().enumerate().all(|(i, &b)| b == (i % 251) as u8);
        libc::munmap(p, LEN);
        ok
    }
}
