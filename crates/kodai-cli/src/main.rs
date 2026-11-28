//! Kodai binary entrypoint.

#![forbid(unsafe_code)]

use clap::Parser;
use kodai_cli::{run, Cli};

fn main() {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
    }
}
