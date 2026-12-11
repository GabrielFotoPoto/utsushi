//! `utsushi-analyze <fichier.mp4>` : affiche la sonde (une ligne `clé=valeur`) ou une erreur typée.
//!
//! Mode de développement, construit seulement avec la fonctionnalité `dev-cli` (cible `required-features` : absent
//! de `cargo build --release`, donc du binaire livré) : le fichier est ouvert par son chemin, ce que le processus
//! d'analyse sans droits ne fera jamais. Le processus d'analyse livré recevra une
//! poignée en lecture seule du principal (sous-lot 1.3) et répondra par des messages `utsushi-ipc` ;
//! ce branchement n'est pas fait ici. Codes de sortie : 0 sonde produite, 1 fichier refusé, 2 usage.
//! Aucun chemin ni texte venu du fichier n'est affiché.

#![forbid(unsafe_code)]

use std::fs::File;
use std::process::ExitCode;

use utsushi_analyze::probe;
use utsushi_ipc::Codec;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let (Some(path), None) = (args.next(), args.next()) else {
        eprintln!("usage : utsushi-analyze <fichier.mp4>");
        return ExitCode::from(2);
    };
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) => {
            eprintln!("erreur : le fichier n'a pas pu être ouvert ({:?})", error.kind());
            return ExitCode::from(1);
        }
    };
    match probe(file) {
        Ok(info) => {
            println!(
                "duree_ms={} largeur={} hauteur={} codec={} pistes={}",
                info.duration_ms,
                info.width,
                info.height,
                codec_name(info.codec),
                info.tracks
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("erreur : {error} ({:?})", error.code());
            ExitCode::from(1)
        }
    }
}

fn codec_name(codec: Codec) -> &'static str {
    match codec {
        Codec::Unknown => "inconnu",
        Codec::H264 => "h264",
        Codec::Hevc => "hevc",
        Codec::Av1 => "av1",
        Codec::Vp9 => "vp9",
    }
}
