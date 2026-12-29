mod cli;
mod cli_control;
mod commands;
mod options;
mod output;
use commands::execute;
use std::{io, process::ExitCode};
#[cfg(test)]
use {
    clap::Parser,
    cli::{Cli, Command},
    mira::Report,
    output::{account_result, display, qr_image},
};

fn main() -> ExitCode {
    let cli = cli::parse();
    if let Err(error) = execute(&cli, io::stdout().lock())
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        eprintln!("Mira 操作失败。{error}");
        // The detached controller cannot read stderr. Only relay a fixed
        // failure category for the internal child command.
        if matches!(
            cli.command,
            cli::Command::Daemon {
                action: Some(cli_control::DaemonAction::Serve),
                ..
            }
        ) {
            return match error.kind() {
                io::ErrorKind::NotFound => ExitCode::from(20),
                io::ErrorKind::InvalidData => ExitCode::from(21),
                _ => ExitCode::FAILURE,
            };
        }
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
#[path = "main/tests.rs"]
mod tests;
