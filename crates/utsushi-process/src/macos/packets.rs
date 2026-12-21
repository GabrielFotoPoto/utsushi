//! Liaison directe entre le fils d'analyse, qui lit le fichier, et le fils de décodage : les paquets vidéo ne passent
//! pas par le principal, et le fils de décodage n'a jamais le fichier.

use std::fs::File;
use std::io;
use std::os::fd::{AsFd, OwnedFd};

use super::os;

/// Message du principal qui porte les deux tubes d'une extrémité.
const PACKETS: &[u8; 16] = b"UTSUSHI-PACKETS\n";

/// Une extrémité de la liaison : un tube à lire et un tube à écrire. Le principal ne fait que la remettre à un fils.
#[derive(Debug)]
pub struct PacketEnd {
    reader: OwnedFd,
    writer: OwnedFd,
}

/// Les deux extrémités d'une liaison neuve. Deux tubes à sens unique plutôt qu'une paire de sockets, par laquelle deux
/// fils compromis pourraient s'échanger des descripteurs.
pub fn packet_link() -> io::Result<(PacketEnd, PacketEnd)> {
    let (first_in, second_out) = io::pipe()?;
    let (second_in, first_out) = io::pipe()?;
    let end =
        |reader: io::PipeReader, writer: io::PipeWriter| PacketEnd { reader: reader.into(), writer: writer.into() };
    Ok((end(first_in, first_out), end(second_in, second_out)))
}

impl PacketEnd {
    /// Remet l'extrémité à un fils. La copie du principal se ferme : la mort d'un fils se voit chez l'autre.
    pub(super) fn give(self, channel: &OwnedFd) -> io::Result<()> {
        os::send(channel.as_fd(), PACKETS, &[self.reader.as_fd(), self.writer.as_fd()])
    }

    /// Lecture, puis écriture : un test tient ici la place d'un fils.
    #[cfg(all(feature = "test-faults", debug_assertions))]
    pub fn into_files_for_test(self) -> (File, File) {
        (self.reader.into(), self.writer.into())
    }

    /// Côté fils : attend l'extrémité. Refuse tout autre descripteur que les deux tubes attendus.
    pub(super) fn take(channel: &OwnedFd) -> io::Result<(File, File)> {
        let mut message = [0; PACKETS.len()];
        let fds = os::receive_exact(channel.as_fd(), &mut message, 2, None)?;
        let refused = || io::Error::from(io::ErrorKind::InvalidData);
        let [reader, writer] = <[OwnedFd; 2]>::try_from(fds).map_err(|_| refused())?;
        let expected = &message == PACKETS
            && os::is_pipe(reader.as_fd(), libc::O_RDONLY)?
            && os::is_pipe(writer.as_fd(), libc::O_WRONLY)?;
        if expected { Ok((reader.into(), writer.into())) } else { Err(refused()) }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::*;

    #[test]
    fn each_end_reads_what_the_other_writes() {
        let (first, second) = packet_link().unwrap();
        let (to_child, channel) = os::socketpair().unwrap();
        first.give(&to_child).unwrap();
        second.give(&to_child).unwrap();
        let (mut first_in, mut first_out) = PacketEnd::take(&channel).unwrap();
        let (mut second_in, mut second_out) = PacketEnd::take(&channel).unwrap();
        first_out.write_all(b"aller").unwrap();
        second_out.write_all(b"retour").unwrap();
        // Rien d'autre ne garde les tubes ouverts : chaque lecture voit la fin.
        drop((first_out, second_out));
        let (mut to_second, mut to_first) = (String::new(), String::new());
        second_in.read_to_string(&mut to_second).unwrap();
        first_in.read_to_string(&mut to_first).unwrap();
        assert_eq!((&*to_second, &*to_first), ("aller", "retour"));
    }

    #[test]
    fn anything_but_the_two_expected_pipes_is_refused() {
        let (to_child, channel) = os::socketpair().unwrap();
        let (reader, writer) = io::pipe().unwrap();
        let null = File::open("/dev/null").unwrap();
        let (reader, writer, null) = (reader.as_fd(), writer.as_fd(), null.as_fd());
        for fds in [&[writer, reader][..], &[reader, null], &[to_child.as_fd(), writer], &[reader], &[]] {
            os::send(to_child.as_fd(), PACKETS, fds).unwrap();
            assert!(PacketEnd::take(&channel).is_err(), "{} descripteurs", fds.len());
        }
        os::send(to_child.as_fd(), b"UTSUSHI-FILE--1\n", &[reader, writer]).unwrap();
        assert!(PacketEnd::take(&channel).is_err());
    }
}
