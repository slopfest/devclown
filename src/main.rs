// SPDX-License-Identifier: MIT

//! devclown: provision cloud dev boxes.

use std::process::ExitCode;

use clap::{Parser, Subcommand};

mod api;
mod arch;
mod auth;
mod cmd;
mod cos;
mod fedora;
mod image;
mod platform;
mod sshkey;
mod userdata;
mod vpc;

/// Name of the shared resources devclown creates (VPC, object storage, ...)
/// and prefix of the others.
pub const PREFIX: &str = "devclown";

/// Reports what became of one resource, on stderr.
pub fn report(kind: &str, name: &str, state: &str) {
    eprintln!("{kind:<15} {name} ({state})");
}

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// User name [default: $USER]
    #[arg(long, global = true, value_name = "NAME")]
    user: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a dev box, or finish creating one
    New(cmd::new::NewArgs),
    /// List dev boxes
    List,
    /// Log in to a dev box, or run a command on it
    Ssh(cmd::ssh::SshArgs),
    /// Start a stopped dev box
    Start {
        /// Name of the box, with or without the leading devclown-USER-
        name: String,
    },
    /// Stop a dev box; it keeps its disks and address
    Stop {
        /// Name of the box, with or without the leading devclown-USER-
        name: String,
    },
    /// Delete a dev box, keeping its data volume unless told otherwise
    Destroy(cmd::destroy::DestroyArgs),
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let user = cli.user.as_deref();
    let result = match cli.command {
        Command::New(args) => cmd::new::run(args, user),
        Command::List => cmd::list::run(),
        Command::Ssh(args) => cmd::ssh::run(args, user),
        Command::Start { name } => cmd::power::start(user, &name),
        Command::Stop { name } => cmd::power::stop(user, &name),
        Command::Destroy(args) => cmd::destroy::run(args, user),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("devclown: {err:#}");
            ExitCode::FAILURE
        }
    }
}
