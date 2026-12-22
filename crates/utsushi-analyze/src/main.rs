//! `utsushi-analyze <fichier.mp4>` : affiche la sonde (une ligne `clé=valeur`) ou une erreur typée.
//!
//! Mode de développement, construit seulement avec la fonctionnalité `dev-cli` (cible `required-features` : absent
//! de `cargo build --release`, donc du binaire livré) : le fichier est ouvert par son chemin, ce que le processus
//! d'analyse livré ne fera jamais : celui-ci est `utsushi-analyze-child` (poignée reçue par `Open`, réponses `utsushi-ipc`,
//! aucun argument). Codes de sortie : 0 sonde produite, 1 fichier refusé, 2 usage.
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
            let (width, height, codec) =
                info.video.as_ref().map_or((0, 0, Codec::Unknown), |video| (video.width, video.height, video.codec));
            println!(
                "duree_ms={} largeur={width} hauteur={height} codec={} pistes={}",
                info.duration_ms,
                codec_name(codec),
                info.tracks.len()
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
        Codec::Vp8 => "vp8",
        Codec::Mpeg2 => "mpeg2",
        Codec::Aac => "aac",
        Codec::Flac => "flac",
        Codec::Vorbis => "vorbis",
        Codec::Opus => "opus",
        Codec::Mp3 => "mp3",
        Codec::Pcm => "pcm",
        Codec::Alac => "alac",
        Codec::Ac3 => "ac3",
        Codec::Eac3 => "eac3",
        Codec::Srt => "srt",
        Codec::Ass => "ass",
        Codec::WebVtt => "webvtt",
        Codec::Tx3g => "tx3g",
        Codec::Pgs => "pgs",
        Codec::VobSub => "vobsub",
        Codec::Mpeg4Part2 => "mpeg4_part2",
    }
}
