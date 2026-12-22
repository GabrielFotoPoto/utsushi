//! Lecture avec tampon d'un fichier qui fait beaucoup de petites lectures et de sauts (lot S-a) : `BufReader` seul vide
//! son tampon à chaque `seek` absolu, ce que fait le curseur EBML. Ici un saut absolu devient un saut relatif, qui garde
//! le tampon quand la cible est dedans.

use std::io::{self, BufReader, Read, Seek, SeekFrom};

pub(crate) struct SeekBuffered<R> {
    inner: BufReader<R>,
    /// Position logique ; `None` après un échec (le saut suivant redevient absolu).
    position: Option<u64>,
}

impl<R: Read + Seek> SeekBuffered<R> {
    /// `reader` doit être au début.
    pub(crate) fn new(reader: R) -> Self {
        Self { inner: BufReader::new(reader), position: Some(0) }
    }
}

impl<R: Read + Seek> Read for SeekBuffered<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.position = self.position.and_then(|position| position.checked_add(read as u64));
        Ok(read)
    }
}

impl<R: Read + Seek> Seek for SeekBuffered<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let relative = match (to, self.position) {
            (SeekFrom::Start(target), Some(position)) => {
                i64::try_from(i128::from(target) - i128::from(position)).ok().map(|delta| (target, delta))
            }
            _ => None,
        };
        self.position = None;
        let reached = match relative {
            Some((target, delta)) => self.inner.seek_relative(delta).map(|()| target)?,
            None => self.inner.seek(to)?,
        };
        self.position = Some(reached);
        Ok(reached)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn given_jumps_back_and_forth_when_read_then_the_bytes_match_the_file() {
        let file: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let mut reader = SeekBuffered::new(Cursor::new(file.clone()));
        for target in [0u64, 10, 5, 9_000, 8_999, 99_990, 20_000] {
            assert_eq!(reader.seek(SeekFrom::Start(target)).unwrap(), target);
            let mut bytes = [0; 8];
            reader.read_exact(&mut bytes).unwrap();
            assert_eq!(bytes, file[target as usize..target as usize + 8]);
        }
        assert_eq!(reader.seek(SeekFrom::End(0)).unwrap(), 100_000);
        assert_eq!(reader.seek(SeekFrom::Start(1)).unwrap(), 1);
    }
}
