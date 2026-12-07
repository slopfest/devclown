// SPDX-License-Identifier: MIT

//! devclown: provision cloud dev boxes.

use std::process::ExitCode;

use clap::{Parser, Subcommand};

mod api;
mod arch;
mod auth;
mod cmd;
mod config;
mod cos;
mod fedora;
mod image;
mod paths;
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
    /// Set up the API key and other settings
    Config,
    /// Create a dev box, or finish creating one
    New(cmd::new::NewArgs),
    /// List dev boxes
    List,
    /// Log in to a dev box, or run a command on it
    Ssh(cmd::ssh::SshArgs),
    /// Start a stopped dev box
    Start {
        /// Name of the box; the leading devclown- or devclown-USER- can be left out
        /// [default: your only box, else devclown-USER]
        name: Option<String>,
    },
    /// Stop a dev box; it keeps its disks and address
    Stop {
        /// Name of the box; the leading devclown- or devclown-USER- can be left out
        /// [default: your only box, else devclown-USER]
        name: Option<String>,
    },
    /// Delete a dev box, keeping its data volume unless told otherwise
    Destroy(cmd::destroy::DestroyArgs),
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("devclown: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<()> {
    let flag = cli.user.as_deref();
    if let Command::Config = cli.command {
        // Reads the settings itself: it is also the way out of a broken file.
        return cmd::config::run(flag);
    }
    // The user is the one given, else the one on file; failing both, the
    // commands go by the login name.
    let user = flag.or(config::load()?.user());
    match cli.command {
        Command::Config => unreachable!("handled above"),
        Command::New(args) => cmd::new::run(args, user),
        Command::List => cmd::list::run(),
        Command::Ssh(args) => cmd::ssh::run(args, user),
        Command::Start { name } => cmd::power::start(user, name.as_deref()),
        Command::Stop { name } => cmd::power::stop(user, name.as_deref()),
        Command::Destroy(args) => cmd::destroy::run(args, user),
    }
}
