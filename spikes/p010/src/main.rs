//! Spike jetable lot A : HEVC Main 10 en P010 partage (AppContainer D3D11 -> D3D12/wgpu).

mod child;
mod env_block;
mod launch;
mod parent;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("child") {
        return child::run_child(&args[1..]);
    }
    match parent::run_parent(&args) {
        Ok(ok) => {
            if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            eprintln!("ERREUR: {e}");
            ExitCode::FAILURE
        }
    }
}
