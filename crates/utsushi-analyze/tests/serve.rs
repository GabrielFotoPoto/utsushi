//! Boucle du processus d'analyse, sans processus ni tube : des tampons en mémoire tiennent lieu d'entrée et
//! de sortie (les tests avec de vrais processus sont dans `processus.rs`).

use std::io::{self, Cursor};

use utsushi_analyze::corpus::{reference_file, reference_info};
use utsushi_analyze::{ServeError, serve};
use utsushi_ipc::{ErrorCode, IpcError, Message, Role, encode_frame, read_message};

fn frames(messages: &[Message]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for message in messages {
        encode_frame(message, &mut bytes).expect("trame valide");
    }
    bytes
}

fn open(file_handle: u64) -> Message {
    Message::Open { epoch: 1, file_handle, start_us: 0 }
}

fn hello_main() -> Message {
    Message::Hello { role: Role::Main }
}

/// Les messages que l'analyse a écrits.
fn sent(output: &[u8]) -> Vec<Message> {
    let mut reader = output;
    let mut messages = Vec::new();
    while let Some(message) = read_message(&mut reader).expect("sortie lisible") {
        messages.push(message);
    }
    messages
}

#[test]
fn given_un_mp4_valide_when_le_principal_ouvre_then_hello_puis_sonde() {
    let input = frames(&[hello_main(), open(7)]);
    let mut output = Vec::new();
    let mut opened = Vec::new();
    let result = serve(&mut input.as_slice(), &mut output, |handle| {
        opened.push(handle);
        Ok(Cursor::new(reference_file()))
    });
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(opened, [7], "la valeur reçue du principal est la seule chose utilisée pour ouvrir");
    assert_eq!(sent(&output), [Message::Hello { role: Role::Analyze }, Message::Probe(reference_info())]);
}

#[test]
fn given_un_fichier_corrompu_when_le_principal_ouvre_then_erreur_typee_sans_texte() {
    let input = frames(&[hello_main(), open(7)]);
    let mut output = Vec::new();
    let result = serve(&mut input.as_slice(), &mut output, |_| Ok(Cursor::new(vec![0u8; 3])));
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        sent(&output),
        [Message::Hello { role: Role::Analyze }, Message::Error { code: ErrorCode::CorruptMedia }]
    );
}

#[test]
fn given_une_poignee_inutilisable_when_le_principal_ouvre_then_erreur_open_failed() {
    let input = frames(&[hello_main(), open(7)]);
    let mut output = Vec::new();
    let result = serve(&mut input.as_slice(), &mut output, |_| -> io::Result<Cursor<Vec<u8>>> {
        Err(io::Error::from(io::ErrorKind::InvalidInput))
    });
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(sent(&output), [Message::Hello { role: Role::Analyze }, Message::Error { code: ErrorCode::OpenFailed }]);
}

#[test]
fn given_un_autre_message_que_hello_when_le_fils_demarre_then_refus_sans_rien_ecrire() {
    let input = frames(&[open(7)]);
    let mut output = Vec::new();
    let result = serve(&mut input.as_slice(), &mut output, |_| Ok(Cursor::new(reference_file())));
    assert!(matches!(result, Err(ServeError::Unexpected(_))), "{result:?}");
    assert!(output.is_empty());
}

#[test]
fn given_un_hello_d_un_autre_role_when_le_fils_demarre_then_refus() {
    let input = frames(&[Message::Hello { role: Role::Decode }]);
    let mut output = Vec::new();
    let result = serve(&mut input.as_slice(), &mut output, |_| Ok(Cursor::new(reference_file())));
    assert!(matches!(result, Err(ServeError::Unexpected(_))), "{result:?}");
    assert!(output.is_empty());
}

#[test]
fn given_un_tube_ferme_avant_l_open_when_le_fils_attend_then_il_s_arrete_proprement() {
    let input = frames(&[hello_main()]);
    let mut output = Vec::new();
    let result = serve(&mut input.as_slice(), &mut output, |_| Ok(Cursor::new(reference_file())));
    assert!(matches!(result, Err(ServeError::Disconnected)), "{result:?}");
    assert_eq!(sent(&output), [Message::Hello { role: Role::Analyze }]);
}

#[test]
fn given_un_tube_vide_when_le_fils_demarre_then_deconnexion() {
    let mut output = Vec::new();
    let result = serve(&mut io::empty(), &mut output, |_| Ok(Cursor::new(reference_file())));
    assert!(matches!(result, Err(ServeError::Disconnected)), "{result:?}");
}

#[test]
fn given_une_trame_illisible_when_le_fils_lit_then_erreur_ipc_sans_plantage() {
    // Longueur annoncée supérieure à la borne du contrat.
    let input = 1_000_000u32.to_le_bytes();
    let mut output = Vec::new();
    let result = serve(&mut input.as_slice(), &mut output, |_| Ok(Cursor::new(reference_file())));
    assert!(matches!(result, Err(ServeError::Ipc(IpcError::FrameTooLarge(_)))), "{result:?}");
}

#[test]
fn given_un_tube_de_sortie_rompu_when_le_fils_repond_then_erreur_d_ecriture() {
    struct Broken;
    impl io::Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let input = frames(&[hello_main(), open(7)]);
    let result = serve(&mut input.as_slice(), &mut Broken, |_| Ok(Cursor::new(reference_file())));
    assert!(matches!(result, Err(ServeError::Ipc(IpcError::Io(io::ErrorKind::BrokenPipe)))), "{result:?}");
}

#[test]
fn given_un_hello_d_une_autre_version_when_serve_le_lit_then_il_annonce_son_hello_avant_de_quitter() {
    // Hello du principal en version 99 : le fils v3 annonce son Hello avant de quitter afin que le principal
    // puisse diagnostiquer immédiatement la version incompatible au lieu d'une fin de flux muette.
    let input: [u8; 12] = [8, 0, 0, 0, 1, b'U', b'T', b'S', b'U', 99, 0, Role::Main as u8];
    let mut output = Vec::new();
    let result = serve(&mut input.as_slice(), &mut output, |_| Ok(Cursor::new(reference_file())));
    assert!(matches!(result, Err(ServeError::Ipc(IpcError::UnsupportedVersion(99)))), "{result:?}");
    assert_eq!(sent(&output), [Message::Hello { role: Role::Analyze }]);
}

#[test]
fn given_un_mov_valide_ou_fragmente_when_serve_le_lit_then_demux_puis_probe_ou_erreur() {
    use utsushi_analyze::corpus_mov::{fragmented_mov_moof, reference_mov_h264};
    use utsushi_ipc::Container;

    let input = frames(&[hello_main(), open(7)]);
    let mut output = Vec::new();
    let result = serve(&mut input.as_slice(), &mut output, |_| Ok(Cursor::new(reference_mov_h264())));
    assert!(result.is_ok(), "{result:?}");
    let msgs = sent(&output);
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0], Message::Hello { role: Role::Analyze });
    assert!(matches!(&msgs[1], Message::Probe(info) if info.container == Container::Mov));

    let mut output_frag = Vec::new();
    let result_frag = serve(&mut input.as_slice(), &mut output_frag, |_| Ok(Cursor::new(fragmented_mov_moof())));
    assert!(result_frag.is_ok(), "{result_frag:?}");
    assert_eq!(
        sent(&output_frag),
        [Message::Hello { role: Role::Analyze }, Message::Error { code: ErrorCode::UnsupportedFormat }]
    );
}

#[test]
fn given_un_mov_en_erreur_de_lecture_au_demux_when_serve_le_lit_then_erreur_remontee_et_aucune_boucle_apres_probe() {
    use std::io::{Read, Seek, SeekFrom};
    use utsushi_analyze::corpus_mov::reference_mov_h264;

    struct FailAfterRewind {
        inner: Cursor<Vec<u8>>,
        rewound: bool,
    }

    impl Read for FailAfterRewind {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.rewound {
                return Err(io::Error::from(io::ErrorKind::BrokenPipe));
            }
            self.inner.read(buf)
        }
    }

    impl Seek for FailAfterRewind {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            let offset = self.inner.seek(pos)?;
            if pos == SeekFrom::Start(0) {
                self.rewound = true;
            }
            Ok(offset)
        }
    }

    let input = frames(&[hello_main(), open(7)]);
    let mut output = Vec::new();
    let result = serve(&mut input.as_slice(), &mut output, |_| {
        Ok(FailAfterRewind { inner: Cursor::new(reference_mov_h264()), rewound: false })
    });
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(sent(&output), [Message::Hello { role: Role::Analyze }, Message::Error { code: ErrorCode::OpenFailed }]);
}
