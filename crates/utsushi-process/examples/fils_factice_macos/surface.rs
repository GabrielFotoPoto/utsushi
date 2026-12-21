//! IOSurface de test à deux plans, fabriquées sans décodeur.

use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_io_surface::{
    IOSurfaceLockOptions, IOSurfaceRef, kIOSurfaceAllocSize, kIOSurfaceHeight, kIOSurfacePixelFormat,
    kIOSurfacePlaneBytesPerElement, kIOSurfacePlaneBytesPerRow, kIOSurfacePlaneHeight, kIOSurfacePlaneInfo,
    kIOSurfacePlaneOffset, kIOSurfacePlaneSize, kIOSurfacePlaneWidth, kIOSurfaceWidth,
};

pub struct Shape {
    pub format: [u8; 4],
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    /// Octets inutiles à la fin.
    pub spare: usize,
}

impl Default for Shape {
    fn default() -> Shape {
        Shape { format: *b"420v", width: 64, height: 64, stride: 128, spare: 0 }
    }
}

fn dictionary(pairs: &[(&CFString, &CFType)]) -> CFRetained<CFDictionary> {
    let (keys, values): (Vec<&CFString>, Vec<&CFType>) = pairs.iter().copied().unzip();
    let dictionary = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
    // SAFETY : même objet, dont on oublie seulement le type des clés et des valeurs.
    unsafe { CFRetained::cast_unchecked(dictionary) }
}

impl Shape {
    /// Une surface dont chaque octet de luminance vaut `luma`.
    pub fn create(&self, luma: u8) -> CFRetained<IOSurfaceRef> {
        let number = |value: usize| CFNumber::new_isize(value as isize);
        let plane = |width: usize, height: usize, element: usize, offset: usize| {
            let values = [width, height, element, self.stride, offset, self.stride * height].map(number);
            // SAFETY : clés constantes d'IOSurface.
            let keys = unsafe {
                [
                    kIOSurfacePlaneWidth,
                    kIOSurfacePlaneHeight,
                    kIOSurfacePlaneBytesPerElement,
                    kIOSurfacePlaneBytesPerRow,
                    kIOSurfacePlaneOffset,
                    kIOSurfacePlaneSize,
                ]
            };
            let pairs: Vec<(&CFString, &CFType)> =
                keys.into_iter().zip(&values).map(|(key, value)| (key, value.as_ref())).collect();
            dictionary(&pairs)
        };
        let luma_size = self.stride * self.height;
        let planes = CFArray::<CFDictionary>::from_retained_objects(&[
            plane(self.width, self.height, 1, 0),
            plane(self.width / 2, self.height / 2, 2, luma_size),
        ]);
        let format = u32::from_be_bytes(self.format) as usize;
        let [width, height, format, size] =
            [self.width, self.height, format, luma_size + luma_size / 2 + self.spare].map(number);
        // SAFETY : clés constantes et valeurs des types attendus par IOSurface.
        let surface = unsafe {
            IOSurfaceRef::new(&dictionary(&[
                (kIOSurfaceWidth, width.as_ref()),
                (kIOSurfaceHeight, height.as_ref()),
                (kIOSurfacePixelFormat, format.as_ref()),
                (kIOSurfaceAllocSize, size.as_ref()),
                (kIOSurfacePlaneInfo, planes.as_ref()),
            ]))
        }
        .expect("IOSurface");
        // SAFETY : surface verrouillée en écriture ; le plan 0 occupe `luma_size` octets.
        unsafe {
            surface.lock(IOSurfaceLockOptions(0), std::ptr::null_mut());
            surface.base_address_of_plane(0).cast::<u8>().write_bytes(luma, luma_size);
            surface.unlock(IOSurfaceLockOptions(0), std::ptr::null_mut());
        }
        surface
    }
}
