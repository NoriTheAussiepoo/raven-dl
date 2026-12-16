//! The `raven` / `raven-dl` command-line program.

pub mod compat;
pub mod console;
pub mod native;
pub mod run;
pub mod settings;

use std::process::ExitCode;

use clap::Parser;

use crate::settings::{Mode, split_mode};

fn usage_error(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("raven: error: {msg}");
    ExitCode::from(2)
}

/// Entry point shared by both binaries.
pub fn main() -> ExitCode {
    let mut argv = std::env::args_os();
    let program = argv.next().unwrap_or_else(|| "raven".into());
    let args: Vec<String> = match argv.map(|a| a.into_string()).collect::<Result<Vec<_>, _>>() {
        Ok(a) => a,
        Err(bad) => return usage_error(format!("argument is not valid Unicode: {bad:?}")),
    };

    let settings = match split_mode(args) {
        Err(e) => return usage_error(e),
        Ok(Mode::Native(args)) => {
            let cli = match native::Cli::try_parse_from(
                std::iter::once(program.to_string_lossy().into_owned()).chain(args),
            ) {
                Ok(c) => c,
                Err(e) => e.exit(),
            };
            match cli.into_settings() {
                Ok(s) => s,
                Err(e) => return usage_error(format!("{e:#}")),
            }
        }
        Ok(Mode::YtDlp { globals, args }) => {
            let parsed = match compat::parse(args) {
                Ok(p) => p,
                Err(e) => return usage_error(format!("{e:#} (yt-dlp mode)")),
            };
            match compat::to_settings(parsed, &globals) {
                Ok(compat::Outcome::Run(s)) => *s,
                Ok(compat::Outcome::Help) => {
                    print!("{}", compat::help_text());
                    return ExitCode::SUCCESS;
                }
                Ok(compat::Outcome::Version) => {
                    println!("{}", raven_dl::VERSION);
                    return ExitCode::SUCCESS;
                }
                Err(e) => return usage_error(format!("{e:#}")),
            }
        }
    };

    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("ERROR: cannot start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(run::run(settings)) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("ERROR: {e:#}");
            ExitCode::FAILURE
        }
    }
}
