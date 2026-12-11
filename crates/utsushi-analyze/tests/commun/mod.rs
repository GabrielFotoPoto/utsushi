//! Aides communes aux tests : lecteurs instrumentés (octets lus, déplacements) et fichier virtuel de
//! plusieurs gigaoctets (début et fin réels, zéros au milieu) pour éprouver les tailles sans les allouer.
#![allow(dead_code)]

use std::io::{self, Read, Seek, SeekFrom};

use utsushi_analyze::limits::{MAX_BOXES, MAX_BYTES_READ};
use utsushi_ipc::Message;

/// Fichier virtuel : `head`, puis des zéros, puis `tail` placé à la fin d'un fichier de `len` octets.
pub struct VirtualFile {
    head: Vec<u8>,
    tail: Vec<u8>,
    len: u64,
    pos: u64,
    pub bytes_read: u64,
    pub seeks: u64,
}

impl VirtualFile {
    pub fn new(head: Vec<u8>, tail: Vec<u8>, len: u64) -> Self {
        assert!(head.len() as u64 + tail.len() as u64 <= len);
        VirtualFile { head, tail, len, pos: 0, bytes_read: 0, seeks: 0 }
    }

    pub fn from_bytes(bytes: &[u8]) -> Self {
        VirtualFile::new(bytes.to_vec(), Vec::new(), bytes.len() as u64)
    }

    /// Vérifie que la lecture est restée dans les bornes de la sonde.
    pub fn assert_within_budget(&self) {
        assert!(self.bytes_read <= MAX_BYTES_READ, "{} octets lus", self.bytes_read);
        assert!(self.seeks <= u64::from(MAX_BOXES) * 3 + 4, "{} déplacements", self.seeks);
    }
}

impl Read for VirtualFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let tail_start = self.len - self.tail.len() as u64;
        let mut n = 0;
        while n < buf.len() && self.pos < self.len {
            buf[n] = if self.pos < self.head.len() as u64 {
                self.head[self.pos as usize]
            } else if self.pos >= tail_start {
                self.tail[(self.pos - tail_start) as usize]
            } else {
                0
            };
            n += 1;
            self.pos += 1;
        }
        self.bytes_read += n as u64;
        Ok(n)
    }
}

impl Seek for VirtualFile {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.seeks += 1;
        let target = match from {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::End(n) => i128::from(self.len) + i128::from(n),
            SeekFrom::Current(n) => i128::from(self.pos) + i128::from(n),
        };
        if target < 0 {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        self.pos = u64::try_from(target).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}

/// Lecteur qui échoue après quelques lectures, pour éprouver les erreurs d'entrée-sortie.
pub struct FailingReader {
    inner: VirtualFile,
    reads_left: u32,
    kind: io::ErrorKind,
}

impl FailingReader {
    pub fn new(bytes: &[u8], reads_before_failure: u32, kind: io::ErrorKind) -> Self {
        FailingReader { inner: VirtualFile::from_bytes(bytes), reads_left: reads_before_failure, kind }
    }
}

impl Read for FailingReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.reads_left == 0 {
            return Err(io::Error::from(self.kind));
        }
        self.reads_left -= 1;
        self.inner.read(buf)
    }
}

impl Seek for FailingReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.inner.seek(from)
    }
}

/// Contrat C19 : tout résultat de la sonde est accepté tel quel par le principal.
pub fn assert_contract(info: &utsushi_ipc::ProbeInfo) {
    Message::Probe(info.clone()).validate().expect("la sonde ne doit produire que des champs conformes au contrat");
}
