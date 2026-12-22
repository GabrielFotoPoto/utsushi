//! Surfaces de synthèse : ce que le fils de décodage enverrait, sans fils ni décodeur.
#![allow(dead_code)]

use std::ptr;

use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_io_surface::{
    IOSurfaceLockOptions, IOSurfaceRef, kIOSurfaceHeight, kIOSurfacePixelFormat, kIOSurfacePlaneBytesPerElement,
    kIOSurfacePlaneHeight, kIOSurfacePlaneInfo, kIOSurfacePlaneWidth, kIOSurfaceWidth,
};
use utsushi_ipc::{ColorMatrix, PixelFormat, PoolInit, Rotation};
use utsushi_process::{Image, surface_format};
use utsushi_render::Matrix;

use super::pattern::{background, stamp};

pub fn pool(width: u32, height: u32, pixel_format: PixelFormat) -> PoolInit {
    PoolInit {
        epoch: 1,
        luid: 1,
        width,
        height,
        matrix: ColorMatrix::Bt709,
        full_range: false,
        pixel_format,
        sar: None,
        rotation: Rotation::Deg0,
        handles: (1..=5).collect(),
        fence: 6,
        decoder: "essai".into(),
    }
}

/// Image vérifiée comme celle d'un fils, qui montre le motif et le numéro `number`.
pub fn image(pool: &PoolInit, matrix: Matrix, number: u32) -> Image {
    let (width, height) = (pool.width as usize, pool.height as usize);
    let (format, sample) = surface_format(pool.pixel_format, pool.full_range).expect("format");
    // SAFETY : clés d'IOSurface, toujours présentes.
    let surface = unsafe {
        let plane = |width, height, bytes| {
            dictionary(&[
                (kIOSurfacePlaneWidth, integer(width)),
                (kIOSurfacePlaneHeight, integer(height)),
                (kIOSurfacePlaneBytesPerElement, integer(bytes)),
            ])
        };
        let planes = [plane(width, height, sample), plane(width / 2, height / 2, 2 * sample)];
        let planes = CFArray::from_retained_objects(&planes);
        let properties = dictionary(&[
            (kIOSurfaceWidth, integer(width)),
            (kIOSurfaceHeight, integer(height)),
            (kIOSurfacePixelFormat, integer(format as usize)),
            (kIOSurfacePlaneInfo, CFRetained::cast_unchecked(planes)),
        ]);
        IOSurfaceRef::new(properties.as_opaque()).expect("surface")
    };
    let image = Image::verified_for_test(surface, pool).expect("surface conforme");
    fill(&image, matrix, number);
    image
}

/// Écrit le motif et le numéro `number` sur place.
pub fn fill(image: &Image, matrix: Matrix, number: u32) {
    let surface = image.surface();
    let (width, height) = (surface.width(), surface.height());
    let sample = surface.bytes_per_element_of_plane(0);
    let mut frame = background(width, height, matrix);
    stamp(&mut frame, width, height, number);
    let (luma, chroma) = frame.split_at(width * height);
    // SAFETY : surface à nous, verrouillée ; chaque ligne écrite tient dans son plan.
    unsafe {
        assert_eq!(surface.lock(IOSurfaceLockOptions(0), ptr::null_mut()), 0);
        for (plane, rows) in [(0, luma), (1, chroma)] {
            let base = surface.base_address_of_plane(plane).cast::<u8>().as_ptr();
            for (y, row) in rows.chunks(width).enumerate() {
                let line = base.add(y * surface.bytes_per_row_of_plane(plane));
                for (x, value) in row.iter().enumerate() {
                    // En 10 bits, les 8 bits du motif sont ceux de poids fort.
                    line.add(x * sample + sample - 1).write(*value);
                }
            }
        }
        surface.unlock(IOSurfaceLockOptions(0), ptr::null_mut());
    }
}

fn integer(value: usize) -> CFRetained<CFType> {
    CFNumber::new_i64(value as i64).into()
}

fn dictionary(entries: &[(&CFString, CFRetained<CFType>)]) -> CFRetained<CFDictionary<CFString, CFType>> {
    let (keys, values): (Vec<&CFString>, Vec<&CFType>) = entries.iter().map(|(key, value)| (*key, &**value)).unzip();
    CFDictionary::from_slices(&keys, &values)
}
