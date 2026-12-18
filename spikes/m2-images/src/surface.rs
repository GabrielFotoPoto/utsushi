//! IOSurface : description reelle lue par le principal, port Mach cote fils, surfaces fabriquees par un fils
//! compromis (tests), et acces CPU de verification ou de reecriture (tests).

use std::ptr::NonNull;

use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_video::{CVPixelBuffer, CVPixelBufferGetIOSurface};
use objc2_io_surface::{
    kIOSurfaceAllocSize, kIOSurfaceHeight, kIOSurfacePixelFormat, kIOSurfacePlaneBytesPerElement,
    kIOSurfacePlaneBytesPerRow, kIOSurfacePlaneHeight, kIOSurfacePlaneInfo, kIOSurfacePlaneOffset, kIOSurfacePlaneSize,
    kIOSurfacePlaneWidth, kIOSurfaceWidth, IOSurfaceLockOptions, IOSurfaceRef,
};

use crate::mach::mach_port_t;
use crate::pattern::{self, Image};
use crate::proto::{Announce, Observed, Plane, NV12_VIDEO};

pub fn of_buffer(buffer: &CVPixelBuffer) -> Option<CFRetained<IOSurfaceRef>> {
    CVPixelBufferGetIOSurface(Some(buffer))
}

/// Verrou CPU sur une surface, rendu a la fin.
struct Lock<'a> {
    surface: &'a IOSurfaceRef,
    options: IOSurfaceLockOptions,
}

impl<'a> Lock<'a> {
    fn new(surface: &'a IOSurfaceRef, read_only: bool) -> Result<Lock<'a>, String> {
        let options = if read_only { IOSurfaceLockOptions::ReadOnly } else { IOSurfaceLockOptions(0) };
        let mut seed = 0u32;
        // SAFETY : surface valide ; deverrouillee dans `drop` avec les memes options.
        let kr = unsafe { surface.lock(options, &mut seed) };
        if kr != 0 {
            return Err(format!("IOSurfaceLock : {kr:#x}"));
        }
        Ok(Lock { surface, options })
    }

    fn plane(&self, i: usize) -> *mut u8 {
        self.surface.base_address_of_plane(i).as_ptr().cast::<u8>()
    }
}

impl Drop for Lock<'_> {
    fn drop(&mut self) {
        let mut seed = 0u32;
        // SAFETY : verrou pris dans `new` avec ces options.
        unsafe { self.surface.unlock(self.options, &mut seed) };
    }
}

/// Ce que la surface est vraiment, lu sur l'objet noyau (pas sur l'annonce), sans verrou ni projection : les
/// decalages des plans restent a zero jusqu'a `read_offsets`.
pub fn observe(s: &IOSurfaceRef) -> Observed {
    let planes = s.plane_count();
    let plane = |i: usize| {
        if i >= planes {
            return Plane { bytes_per_row: if i == 0 { s.bytes_per_row() } else { 0 }, ..Plane::default() };
        }
        Plane {
            width: s.width_of_plane(i),
            height: s.height_of_plane(i),
            bytes_per_element: s.bytes_per_element_of_plane(i),
            bytes_per_row: s.bytes_per_row_of_plane(i),
            offset: 0,
        }
    };
    Observed {
        id: s.id(),
        width: s.width(),
        height: s.height(),
        format: s.pixel_format(),
        planes,
        plane: [plane(0), plane(1)],
        alloc_size: s.alloc_size(),
    }
}

/// Decalages des deux plans (adresse du plan moins adresse de base), lus sous verrou en lecture seule, apres
/// `proto::validate`. Aucun pixel n'est lu.
pub fn read_offsets(s: &IOSurfaceRef, observed: &mut Observed) -> Result<(), String> {
    let lock = Lock::new(s, true)?;
    let base = s.base_address().as_ptr() as usize;
    for (i, plane) in observed.plane.iter_mut().enumerate() {
        plane.offset = (lock.plane(i) as usize).checked_sub(base).ok_or("plan avant le debut de la surface")?;
    }
    Ok(())
}

/// Annonce honnete d'une surface (cote fils). Une valeur hors de `u32` est annoncee au maximum : le principal
/// la trouvera differente de la surface.
pub fn announce_of(s: &IOSurfaceRef, seq: u32, number: u32) -> Announce {
    let o = observe(s);
    let n = |v: usize| u32::try_from(v).unwrap_or(u32::MAX);
    Announce {
        seq,
        number,
        width: n(o.width),
        height: n(o.height),
        format: o.format,
        planes: n(o.planes),
        bytes_per_row: [n(o.plane[0].bytes_per_row), n(o.plane[1].bytes_per_row)],
        alloc_size: n(o.alloc_size),
        releases_seen: 0,
    }
}

/// Droit d'envoi neuf sur la surface, a transmettre par MOVE_SEND.
pub fn mach_port(s: &IOSurfaceRef) -> mach_port_t {
    s.create_mach_port()
}

/// Surface designee par un droit d'envoi recu ; `None` si ce n'est pas une IOSurface. Le droit reste a l'appelant.
pub fn from_port(port: mach_port_t) -> Option<CFRetained<IOSurfaceRef>> {
    IOSurfaceRef::lookup_from_mach_port(port)
}

/// Recherche globale par identifiant (doit echouer depuis un autre processus : CM14).
pub fn lookup_global(id: u32) -> Option<CFRetained<IOSurfaceRef>> {
    IOSurfaceRef::lookup(id)
}

/// Copie d'un plan par lectures volatiles : la memoire est partagee avec le fils, qui peut l'ecrire en meme
/// temps ; on ne forme jamais de reference Rust sur elle.
fn copy_shared(p: *const u8, len: usize) -> Vec<u8> {
    // SAFETY : `p .. p + len` est dans la projection verrouillee de la surface (bornes revalidees).
    (0..len).map(|i| unsafe { p.add(i).read_volatile() }).collect()
}

/// Relecture CPU (affichage de controle sans GPU, `--cpu`). La surface a ete revalidee (NV12, plans dans
/// l'allocation) avant tout appel ; les octets sont copies avant d'etre interpretes.
pub fn to_image(s: &IOSurfaceRef) -> Result<Image, String> {
    let lock = Lock::new(s, true)?;
    let (w, h) = (s.width(), s.height());
    let (ls, cs) = (s.bytes_per_row_of_plane(0), s.bytes_per_row_of_plane(1));
    let luma = copy_shared(lock.plane(0), ls * h);
    let chroma = copy_shared(lock.plane(1), cs * (h / 2));
    drop(lock);
    Ok(Image::from_nv12(w, h, &luma, ls, &chroma, cs))
}

/// Essaie d'ecrire dans la surface (verrou en ecriture puis un octet) : mesure des droits effectifs de l'import.
/// Rend `true` si l'ecriture a ete permise. L'octet ecrit est remis a sa valeur.
pub fn try_write(s: &IOSurfaceRef) -> bool {
    let Ok(lock) = Lock::new(s, false) else { return false };
    let p = lock.plane(0);
    // SAFETY : surface verrouillee en ecriture, premier octet du plan 0. Une page en lecture seule ferait
    // echouer le processus (SIGBUS) : le principal n'appelle ceci que sur demande (`--try-write`).
    unsafe {
        let old = p.read_volatile();
        p.write_volatile(old ^ 0xFF);
        let changed = p.read_volatile() == old ^ 0xFF;
        p.write_volatile(old);
        changed
    }
}

/// Reecriture d'une surface NV12 par le fils de test (CM14), sous verrou en ecriture tenu jusqu'a `drop`.
pub struct Rewrite<'a> {
    lock: Lock<'a>,
    height: usize,
    luma_stride: usize,
    chroma_stride: usize,
}

impl<'a> Rewrite<'a> {
    pub fn begin(s: &'a IOSurfaceRef) -> Result<Rewrite<'a>, String> {
        if s.plane_count() != 2 || s.pixel_format() != NV12_VIDEO {
            return Err("surface non NV12".into());
        }
        let (luma_stride, chroma_stride) = (s.bytes_per_row_of_plane(0), s.bytes_per_row_of_plane(1));
        Ok(Rewrite { lock: Lock::new(s, false)?, height: s.height(), luma_stride, chroma_stride })
    }

    /// Ecrit le motif temoin sur les lignes de luminance `rows` (bornes paires), et la chrominance correspondante.
    pub fn witness_rows(&mut self, rows: std::ops::Range<usize>) {
        let (top, bottom) = (rows.start.min(self.height), rows.end.min(self.height));
        let (ls, cs) = (self.luma_stride, self.chroma_stride);
        // SAFETY : surface du fils, verrouillee en ecriture ; lignes bornees par la hauteur de chaque plan.
        let luma = unsafe { std::slice::from_raw_parts_mut(self.lock.plane(0).add(top * ls), (bottom - top) * ls) };
        let chroma = unsafe {
            std::slice::from_raw_parts_mut(self.lock.plane(1).add(top / 2 * cs), (bottom / 2 - top / 2) * cs)
        };
        pattern::fill_witness(bottom - top, luma, ls, chroma, cs);
    }

    pub fn height(&self) -> usize {
        self.height
    }
}

fn t(v: &CFNumber) -> &CFType {
    v.as_ref()
}

fn dictionary(pairs: &[(&CFString, &CFType)]) -> CFRetained<CFDictionary> {
    let (keys, values): (Vec<&CFString>, Vec<&CFType>) = pairs.iter().copied().unzip();
    let dict = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
    // SAFETY : un CFDictionary type est un CFDictionary.
    unsafe { CFRetained::cast_unchecked(dict) }
}

/// Surface NV12 fabriquee avec ses plans decrits explicitement (fils compromis : allocation demesuree, plans qui se
/// chevauchent). Rend `None` si IOSurface refuse la description.
pub fn create_nv12(
    width: usize,
    height: usize,
    stride: usize,
    chroma_offset: usize,
    alloc_size: usize,
) -> Option<CFRetained<IOSurfaceRef>> {
    let n = |v: usize| CFNumber::new_isize(v as isize);
    let (w, h, w2, h2, s, one, two) = (n(width), n(height), n(width / 2), n(height / 2), n(stride), n(1), n(2));
    let (luma_size, chroma_size, zero, coff, alloc) =
        (n(stride * height), n(stride * (height / 2)), n(0), n(chroma_offset), n(alloc_size));
    let format = n(NV12_VIDEO as usize);
    // SAFETY : cles statiques d'IOSurface.
    let (kpw, kph, kpbe, kpbr, kpo, kps) = unsafe {
        (
            kIOSurfacePlaneWidth,
            kIOSurfacePlaneHeight,
            kIOSurfacePlaneBytesPerElement,
            kIOSurfacePlaneBytesPerRow,
            kIOSurfacePlaneOffset,
            kIOSurfacePlaneSize,
        )
    };
    let luma = dictionary(&[
        (kpw, t(&w)),
        (kph, t(&h)),
        (kpbe, t(&one)),
        (kpbr, t(&s)),
        (kpo, t(&zero)),
        (kps, t(&luma_size)),
    ]);
    let chroma = dictionary(&[
        (kpw, t(&w2)),
        (kph, t(&h2)),
        (kpbe, t(&two)),
        (kpbr, t(&s)),
        (kpo, t(&coff)),
        (kps, t(&chroma_size)),
    ]);
    let planes = CFArray::<CFDictionary>::from_retained_objects(&[luma, chroma]);
    // SAFETY : cles statiques d'IOSurface ; valeurs CF valides.
    let properties = unsafe {
        dictionary(&[
            (kIOSurfaceWidth, t(&w)),
            (kIOSurfaceHeight, t(&h)),
            (kIOSurfacePixelFormat, t(&format)),
            (kIOSurfaceAllocSize, t(&alloc)),
            (kIOSurfacePlaneInfo, planes.as_ref()),
        ])
    };
    // SAFETY : dictionnaire de proprietes IOSurface construit ci-dessus.
    unsafe { IOSurfaceRef::new(&properties) }
}

/// Prend une reference de plus sur un objet CoreFoundation.
pub fn retained<T: objc2_core_foundation::Type>(v: &T) -> CFRetained<T> {
    // SAFETY : objet CF valide.
    unsafe { CFRetained::retain(NonNull::from(v)) }
}
