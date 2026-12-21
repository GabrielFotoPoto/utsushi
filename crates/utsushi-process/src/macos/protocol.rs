//! Messages entre le principal et le faucheur : longueur annoncée (u32 petit-boutiste), puis un octet de type et des
//! champs de taille fixe ou préfixés par leur longueur. Tout message tronqué, trop long ou inconnu est refusé.

use std::ffi::CString;
use std::io;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::time::Instant;

use super::os::{self, End};
use super::profile::ChildRole;

/// Taille maximale d'un message (un chemin d'exécutable et quelques arguments).
const MAX_LEN: usize = 16 * 1024;

/// Descripteurs joints à [`Request::Spawn`] : entrée, sortie et canal de contrôle du fils.
pub(super) const SPAWN_FDS: usize = 3;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Request {
    /// Lance un fils ; son plafond mémoire est déduit de son rôle par le faucheur, jamais transmis.
    Spawn { role: ChildRole, exe: CString, args: Vec<CString> },
    /// Tue un fils, sans attendre sa fin.
    Kill(libc::pid_t),
    /// Récolte un fils s'il est terminé.
    Poll(libc::pid_t),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Reply {
    Spawned(libc::pid_t),
    /// Échec système, avec son code s'il est connu.
    Failed(Option<i32>),
    Killed,
    Running,
    Ended(End),
    /// Le fils n'est pas, ou plus, un enfant du faucheur.
    UnknownChild,
}

fn malformed() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "message du faucheur invalide")
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, len: usize) -> io::Result<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(len).ok_or_else(malformed)?;
        self.0 = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        self.bytes(N)?.try_into().map_err(|_| malformed())
    }

    fn byte(&mut self) -> io::Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn int(&mut self) -> io::Result<i32> {
        Ok(i32::from_le_bytes(self.array()?))
    }

    /// Un PID désigne un seul processus : 0 et les négatifs viseraient un groupe entier.
    fn pid(&mut self) -> io::Result<libc::pid_t> {
        Some(self.int()?).filter(|&pid| pid > 0).ok_or_else(malformed)
    }

    fn string(&mut self) -> io::Result<CString> {
        let len = u32::from_le_bytes(self.array()?) as usize;
        CString::new(self.bytes(len)?).map_err(|_| malformed())
    }

    fn end<T>(self, value: T) -> io::Result<T> {
        if self.0.is_empty() { Ok(value) } else { Err(malformed()) }
    }
}

fn put_string(out: &mut Vec<u8>, text: &CString) {
    let bytes = text.as_bytes();
    // Une longueur hors bornes donne un message trop long, refusé à l'envoi.
    out.extend(u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_le_bytes());
    out.extend(bytes);
}

impl Request {
    fn encode(&self) -> Vec<u8> {
        match self {
            Request::Spawn { role, exe, args } => {
                let mut out = vec![0, *role as u8];
                put_string(&mut out, exe);
                args.iter().for_each(|arg| put_string(&mut out, arg));
                out
            }
            Request::Kill(pid) => [&[1][..], &pid.to_le_bytes()].concat(),
            Request::Poll(pid) => [&[2][..], &pid.to_le_bytes()].concat(),
        }
    }

    fn decode(bytes: &[u8]) -> io::Result<Request> {
        let mut reader = Reader(bytes);
        let request = match reader.byte()? {
            0 => {
                let code = reader.byte()?;
                let role = ChildRole::ALL.into_iter().find(|&role| role as u8 == code).ok_or_else(malformed)?;
                let exe = reader.string()?;
                let mut args = Vec::new();
                while !reader.0.is_empty() {
                    args.push(reader.string()?);
                }
                Request::Spawn { role, exe, args }
            }
            1 => Request::Kill(reader.pid()?),
            2 => Request::Poll(reader.pid()?),
            _ => return Err(malformed()),
        };
        reader.end(request)
    }
}

impl Reply {
    fn encode(&self) -> Vec<u8> {
        match self {
            Reply::Spawned(pid) => [&[0][..], &pid.to_le_bytes()].concat(),
            Reply::Failed(None) => vec![1],
            Reply::Failed(Some(code)) => [&[2][..], &code.to_le_bytes()].concat(),
            Reply::Killed => vec![3],
            Reply::Running => vec![4],
            Reply::Ended(End { status, peak_footprint: None }) => [&[5][..], &status.to_le_bytes()].concat(),
            Reply::Ended(End { status, peak_footprint: Some(peak) }) => {
                [&[6][..], &status.to_le_bytes(), &peak.to_le_bytes()].concat()
            }
            Reply::UnknownChild => vec![7],
        }
    }

    fn decode(bytes: &[u8]) -> io::Result<Reply> {
        let mut reader = Reader(bytes);
        let reply = match reader.byte()? {
            0 => Reply::Spawned(reader.pid()?),
            1 => Reply::Failed(None),
            2 => Reply::Failed(Some(reader.int()?)),
            3 => Reply::Killed,
            4 => Reply::Running,
            5 => Reply::Ended(End { status: reader.int()?, peak_footprint: None }),
            6 => Reply::Ended(End { status: reader.int()?, peak_footprint: Some(u64::from_le_bytes(reader.array()?)) }),
            7 => Reply::UnknownChild,
            _ => return Err(malformed()),
        };
        reader.end(reply)
    }
}

fn send(sock: BorrowedFd<'_>, payload: &[u8], fds: &[BorrowedFd<'_>]) -> io::Result<()> {
    if payload.len() > MAX_LEN {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let frame = [&(payload.len() as u32).to_le_bytes()[..], payload].concat();
    os::send(sock, &frame, fds)
}

fn receive(sock: BorrowedFd<'_>, max_fds: usize, deadline: Option<Instant>) -> io::Result<(Vec<u8>, Vec<OwnedFd>)> {
    let mut len = [0; 4];
    let fds = os::receive_exact(sock, &mut len, max_fds, deadline)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_LEN {
        return Err(malformed());
    }
    let mut payload = vec![0; len];
    os::receive_exact(sock, &mut payload, 0, deadline)?;
    Ok((payload, fds))
}

pub(super) fn send_request(sock: BorrowedFd<'_>, request: &Request, fds: &[BorrowedFd<'_>]) -> io::Result<()> {
    send(sock, &request.encode(), fds)
}

/// Attend une demande sans limite de temps : la fin de fichier signale la mort du principal.
pub(super) fn receive_request(sock: BorrowedFd<'_>) -> io::Result<(Request, Vec<OwnedFd>)> {
    let (payload, fds) = receive(sock, SPAWN_FDS, None)?;
    Ok((Request::decode(&payload)?, fds))
}

pub(super) fn send_reply(sock: BorrowedFd<'_>, reply: &Reply) -> io::Result<()> {
    send(sock, &reply.encode(), &[])
}

pub(super) fn receive_reply(sock: BorrowedFd<'_>, deadline: Instant) -> io::Result<Reply> {
    Reply::decode(&receive(sock, 0, Some(deadline))?.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requests() -> Vec<Request> {
        let spawn = |role, args: &[&str]| Request::Spawn {
            role,
            exe: c"/app/fils".into(),
            args: args.iter().map(|a| CString::new(*a).unwrap()).collect(),
        };
        let mut all: Vec<Request> = ChildRole::ALL.into_iter().map(|role| spawn(role, &["--mode", ""])).collect();
        all.extend([spawn(ChildRole::Decode, &[]), Request::Kill(42), Request::Poll(42)]);
        all
    }

    fn replies() -> Vec<Reply> {
        vec![
            Reply::Spawned(42),
            Reply::Failed(None),
            Reply::Failed(Some(2)),
            Reply::Killed,
            Reply::Running,
            Reply::Ended(End { status: 9, peak_footprint: None }),
            Reply::Ended(End { status: -1, peak_footprint: Some(u64::MAX) }),
            Reply::UnknownChild,
        ]
    }

    #[test]
    fn messages_round_trip() {
        for request in requests() {
            assert_eq!(Request::decode(&request.encode()).unwrap(), request);
        }
        for reply in replies() {
            assert_eq!(Reply::decode(&reply.encode()).unwrap(), reply);
        }
    }

    #[test]
    fn messages_with_trailing_bytes_are_refused() {
        for mut bytes in requests().iter().map(Request::encode) {
            bytes.push(0);
            assert!(Request::decode(&bytes).is_err(), "{bytes:?}");
        }
        for mut bytes in replies().iter().map(Reply::encode) {
            // Un octet de plus après `Failed(None)` ou `Ended` sans pic reste d'un autre type : refusé aussi.
            bytes.push(0);
            assert!(Reply::decode(&bytes).is_err(), "{bytes:?}");
        }
    }

    #[test]
    fn truncated_unknown_and_group_wide_messages_are_refused() {
        for bytes in [Request::Kill(42).encode(), Request::Poll(42).encode()] {
            (0..bytes.len()).for_each(|len| assert!(Request::decode(&bytes[..len]).is_err()));
        }
        assert!(Request::decode(&[0, 9, 0, 0, 0, 0]).is_err(), "rôle inconnu");
        assert!(Request::decode(&[0, 0, 255, 255, 255, 255, b'a']).is_err(), "longueur mensongère");
        assert!(Request::decode(&[0, 0, 1, 0, 0, 0, 0]).is_err(), "octet nul dans une chaîne");
        for pid in [0, -1] {
            assert!(Request::decode(&Request::Kill(pid).encode()).is_err(), "kill({pid}) viserait plusieurs processus");
        }
        assert!(Request::decode(&[3]).is_err() && Reply::decode(&[8]).is_err(), "type inconnu");
    }

    #[test]
    fn an_oversized_message_is_refused_on_both_sides() {
        use std::os::fd::AsFd;
        let (a, b) = os::socketpair().unwrap();
        let huge = Request::Spawn {
            role: ChildRole::Analyze,
            exe: CString::new(vec![b'a'; MAX_LEN]).unwrap(),
            args: Vec::new(),
        };
        assert!(send_request(a.as_fd(), &huge, &[]).is_err());
        os::send(a.as_fd(), &u32::MAX.to_le_bytes(), &[]).unwrap();
        assert!(receive_request(b.as_fd()).is_err());
    }
}
