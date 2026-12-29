//! `swb`, the Switchboard command line.

mod docs;

use std::io::{self, ErrorKind, Write};
use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// A durable event log for agents, behind one SQL interface.
#[derive(Parser)]
#[command(name = "swb", version, arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List, read and search the docs. They're part of `swb`, so this works offline.
    ///
    /// Without a command, it lists the pages.
    #[command(args_conflicts_with_subcommands = true)]
    Docs {
        #[command(subcommand)]
        command: Option<Docs>,
    },
}

#[derive(Subcommand)]
enum Docs {
    /// Print a page as Markdown.
    Read {
        /// A page, such as `guide/events`, or a section of one: `guide/events#define-a-type`.
        page: String,
    },
    /// Find the sections that have every word.
    Search {
        #[arg(required = true)]
        words: Vec<String>,
    },
}

fn main() -> ExitCode {
    let Command::Docs { command } = Cli::parse().command;
    let output = match command {
        None => Ok(docs::list()),
        Some(Docs::Read { page }) => docs::read(&page),
        Some(Docs::Search { words }) => docs::search(&words.join(" ")),
    };
    let written = match output {
        Ok(text) => io::stdout().write_all(text.as_bytes()),
        Err(problem) => {
            eprintln!("swb: {problem}");
            return ExitCode::FAILURE;
        }
    };
    match written {
        // Whoever was reading has enough, such as `head`.
        Err(error) if error.kind() != ErrorKind::BrokenPipe => {
            eprintln!("swb: {error}");
            ExitCode::FAILURE
        }
        _ => ExitCode::SUCCESS,
    }
}
