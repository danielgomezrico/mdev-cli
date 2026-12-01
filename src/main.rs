mod app_detector;
mod commands;
mod fs_size;
mod logger;
mod models;
mod parallel;
mod runner;
mod tui;

use clap::{CommandFactory, Parser, Subcommand};
use commands::purge::PurgeArgs;
use runner::ProcessRunner;

const VERSION: &str = "1.0.0";

#[derive(Parser)]
#[command(
    name = "mdev",
    about = "mdev — find and delete build artifacts, caches, temp files, logs, stale worktrees and emulators.\nRun from within your projects directory."
)]
struct Cli {
    /// Print the mdev version.
    #[arg(long)]
    version: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Find and delete build artifacts, caches, temp files, logs, stale worktrees and emulators
    #[command(visible_alias = "p")]
    Purge(PurgeArgs),
}

fn main() {
    let cli = Cli::parse();

    if cli.version {
        println!("mdev version {}", VERSION);
        std::process::exit(0);
    }

    let runner = ProcessRunner::new();

    let exit_code = match cli.command {
        None => {
            Cli::command().print_help().unwrap();
            println!();
            0
        }
        Some(Commands::Purge(ref args)) => commands::purge::run(args, &runner),
    };

    std::process::exit(exit_code);
}
