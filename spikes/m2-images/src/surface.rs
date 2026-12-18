//! IOSurface : description reelle lue par le principal, port Mach cote fils, et relecture CPU de verification.

use objc2_core_foundation::CFRetained;
use objc2_core_video::{CVPixelBuffer, CVPixelBufferGetIOSurface};
use objc2_io_surface::{IOSurfaceLockOptions, IOSurfaceRef};

use crate::mach::mach_port_t;
use crate::pattern;
use crate::proto::{Announce, Observed};

pub fn of_buffer(buffer: &CVPixelBuffer) -> Option<CFRetained<IOSurfaceRef>> {
    CVPixelBufferGetIOSurface(Some(buffer))
}

/// Ce que la surface est vraiment (lu sur l'objet noyau, pas sur l'annonce).
pub fn observe(s: &IOSurfaceRef) -> Observed {
    let planes = s.plane_count();
    let plane = |i: usize| {
        if i < planes {
            (
                s.width_of_plane(i) as u32,
                s.height_of_plane(i) as u32,
                s.bytes_per_element_of_plane(i) as u32,
                s.bytes_per_row_of_plane(i) as u32,
            )
        } else {
            (0, 0, 0, if i == 0 { s.bytes_per_row() as u32 } else { 0 })
        }
    };
    Observed {
        id: s.id(),
        width: s.width() as u32,
        height: s.height() as u32,
        format: s.pixel_format(),
        planes: planes as u32,
        plane: [plane(0), plane(1)],
        alloc_size: s.alloc_size() as u64,
    }
}

/// Annonce honnete d'une surface (cote fils).
pub fn announce_of(s: &IOSurfaceRef, seq: u32, number: u32) -> Announce {
    let o = observe(s);
    Announce {
        seq,
        number,
        width: o.width,
        height: o.height,
        format: o.format,
        planes: o.planes,
        bytes_per_row: [o.plane[0].3, o.plane[1].3],
        alloc_size: o.alloc_size as u32,
    }
}

/// Droit d'envoi neuf sur la surface, a transmettre par MOVE_SEND.
pub fn mach_port(s: &IOSurfaceRef) -> mach_port_t {
    s.create_mach_port()
}

/// Surface designee par un droit d'envoi recu ; `None` si ce n'est pas une IOSurface.
pub fn from_port(port: mach_port_t) -> Option<CFRetained<IOSurfaceRef>> {
    IOSurfaceRef::lookup_from_mach_port(port)
}

/// Recherche globale par identifiant (doit echouer depuis un autre processus : CM14).
pub fn lookup_global(id: u32) -> Option<CFRetained<IOSurfaceRef>> {
    IOSurfaceRef::lookup(id)
}

/// Relecture CPU en lecture seule (verification, hors chemin d'affichage). La surface doit etre NV12.
pub fn classify(s: &IOSurfaceRef) -> Result<pattern::Seen, String> {
    if s.plane_count() != 2 {
        return Err("surface non NV12".into());
    }
    let mut seed = 0u32;
    // SAFETY : surface valide ; deverrouillee ci-dessous avec les memes options.
    let kr = unsafe { s.lock(IOSurfaceLockOptions::ReadOnly, &mut seed) };
    if kr != 0 {
        return Err(format!("IOSurfaceLock : {kr:#x}"));
    }
    let (w, h) = (s.width(), s.height());
    let (ls, cs) = (s.bytes_per_row_of_plane(0), s.bytes_per_row_of_plane(1));
    // SAFETY : surface verrouillee ; tailles derivees du pas de ligne et de la hauteur de chaque plan.
    let luma = unsafe { std::slice::from_raw_parts(s.base_address_of_plane(0).as_ptr().cast::<u8>(), ls * h) };
    let chroma = unsafe { std::slice::from_raw_parts(s.base_address_of_plane(1).as_ptr().cast::<u8>(), cs * h / 2) };
    let seen = pattern::classify_nv12(w, h, luma, ls, chroma, cs);
    unsafe { s.unlock(IOSurfaceLockOptions::ReadOnly, &mut seed) };
    Ok(seen)
}

/// Essaie d'ecrire dans la surface (verrou en ecriture puis un octet) : mesure des droits effectifs de l'import.
/// Rend `true` si l'ecriture a ete permise. L'octet ecrit est remis a sa valeur.
pub fn try_write(s: &IOSurfaceRef) -> bool {
    let mut seed = 0u32;
    // SAFETY : surface valide ; verrou sans ReadOnly, deverrouille ci-dessous.
    let kr = unsafe { s.lock(IOSurfaceLockOptions(0), &mut seed) };
    if kr != 0 {
        return false;
    }
    let p = s.base_address_of_plane(0).as_ptr().cast::<u8>();
    // SAFETY : surface verrouillee en ecriture, premier octet du plan 0. Une page en lecture seule ferait
    // echouer le processus (SIGBUS) : c'est ce que le test cherche a savoir, il tourne dans un processus a part.
    let ok = unsafe {
        let old = p.read_volatile();
        p.write_volatile(old ^ 0xFF);
        let changed = p.read_volatile() == old ^ 0xFF;
        p.write_volatile(old);
        changed
    };
    unsafe { s.unlock(IOSurfaceLockOptions(0), &mut seed) };
    ok
}

/// Reecrit toute la surface avec le motif temoin (fils de test : CM14).
pub fn fill_witness(s: &IOSurfaceRef) -> Result<(), String> {
    let mut seed = 0u32;
    // SAFETY : surface du fils, verrou en ecriture, deverrouille ci-dessous.
    let kr = unsafe { s.lock(IOSurfaceLockOptions(0), &mut seed) };
    if kr != 0 {
        return Err(format!("IOSurfaceLock : {kr:#x}"));
    }
    let h = s.height();
    let (ls, cs) = (s.bytes_per_row_of_plane(0), s.bytes_per_row_of_plane(1));
    // SAFETY : surface verrouillee ; tailles derivees de chaque plan.
    let luma = unsafe { std::slice::from_raw_parts_mut(s.base_address_of_plane(0).as_ptr().cast::<u8>(), ls * h) };
    let chroma =
        unsafe { std::slice::from_raw_parts_mut(s.base_address_of_plane(1).as_ptr().cast::<u8>(), cs * h / 2) };
    pattern::fill_witness(h, luma, ls, chroma, cs);
    unsafe { s.unlock(IOSurfaceLockOptions(0), &mut seed) };
    Ok(())
}

/// Reecriture lente (par bandes, avec pauses) : laisse au principal le temps de lire pendant l'ecriture.
pub fn fill_witness_slowly(s: &IOSurfaceRef) -> Result<(), String> {
    let mut seed = 0u32;
    // SAFETY : surface du fils, verrou en ecriture, deverrouille ci-dessous.
    let kr = unsafe { s.lock(IOSurfaceLockOptions(0), &mut seed) };
    if kr != 0 {
        return Err(format!("IOSurfaceLock : {kr:#x}"));
    }
    let h = s.height();
    let (ls, cs) = (s.bytes_per_row_of_plane(0), s.bytes_per_row_of_plane(1));
    // SAFETY : surface verrouillee ; tailles derivees de chaque plan.
    let luma = unsafe { std::slice::from_raw_parts_mut(s.base_address_of_plane(0).as_ptr().cast::<u8>(), ls * h) };
    let chroma =
        unsafe { std::slice::from_raw_parts_mut(s.base_address_of_plane(1).as_ptr().cast::<u8>(), cs * h / 2) };
    let band = 8;
    for top in (0..h).step_by(band) {
        let rows = band.min(h - top);
        let l = &mut luma[top * ls..(top + rows) * ls];
        let c = &mut chroma[(top / 2) * cs..((top + rows) / 2) * cs];
        pattern::fill_witness(rows, l, ls, c, cs);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    unsafe { s.unlock(IOSurfaceLockOptions(0), &mut seed) };
    Ok(())
}
