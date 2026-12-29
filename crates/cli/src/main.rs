//! `swb`, the Switchboard command line.

use clap::Parser;

/// A durable event log for agents, behind one SQL interface.
#[derive(Parser)]
#[command(name = "swb", version)]
struct Cli {}

fn main() {
    Cli::parse();
}
