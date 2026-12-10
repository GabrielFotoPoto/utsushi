//! Reechantillonnage stereo avec rubato (synchrone FFT pour un rapport fixe).

use rubato::{Fft, FixedSync, Resampler, audioadapter_buffers::owned::InterleavedOwned};

pub fn resample_fft(x: &[[f32; 2]], from: u32, to: u32) -> Result<Vec<[f32; 2]>, String> {
    if from == to {
        return Ok(x.to_vec());
    }
    let mut r = Fft::<f32>::new(from as usize, to as usize, 1024, 2, FixedSync::Both).map_err(|e| e.to_string())?;
    let input = InterleavedOwned::new_from(x.as_flattened().to_vec(), 2, x.len()).map_err(|e| e.to_string())?;
    let out = r.process_all(&input, x.len(), None).map_err(|e| e.to_string())?;
    Ok(out.take_data().as_chunks::<2>().0.to_vec())
}
