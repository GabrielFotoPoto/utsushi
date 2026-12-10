//! Spike S2 (jetable) : decodage Media Foundation (DXVA) dans un processus fils,
//! partage GPU zero-copie (poignees NT + fence) vers wgpu DX12 dans le processus principal.
mod decode;
mod gen;
mod ipc;
mod pattern;
mod play;
mod sys;

pub type Res<T> = Result<T, Box<dyn std::error::Error>>;

pub fn opt<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

pub fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn main() -> Res<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("gen") => gen::run(&args[1..]),
        Some("decode") => decode::run(&args[1..]),
        Some("decoders") => decode::list(&args[1..]),
        Some("play") => play::run(&args[1..]),
        _ => Err("usage : gen | play | decode (voir README)".into()),
    }
}
