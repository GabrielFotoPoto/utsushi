//! Micro-spike 1.2a (jetable) : un fils ouvre une video avec Media Foundation a partir d'une poignee
//! dupliquee par le principal (`DuplicateHandle`, lecture seule), sans recevoir aucun chemin.
mod appcontainer;
mod child;
mod gen;
mod handle_stream;
mod parent;
mod pattern;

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
        Some("run") => parent::run(&args[1..]),
        Some("child") => child::run(&args[1..]),
        _ => Err("usage : gen <sortie.mp4> | run --file F --mode handle|path (voir README)".into()),
    }
}
