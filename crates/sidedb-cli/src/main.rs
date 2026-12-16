//! The `sidedb` command: `sidedb export --json <store file>` prints every item of a store as JSON on stdout (design
//! §4.4), read without its application's schema and without changing the file.

use std::io::Write;
use std::path::PathBuf;

use anyhow::Context;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "sidedb",
    version,
    about = "Read sidedb stores without changing them"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print every item of a store, deleted ones too: its fields, links and a summary of its history
    Export {
        /// Print JSON, the format the crate's docs describe (the only format for now)
        #[arg(long, required = true)]
        json: bool,
        /// The store's SQLite file; opened read-only, never changed
        store: PathBuf,
    },
}

fn main() -> anyhow::Result<()> {
    let Command::Export { json: _, store } = Cli::parse().command;
    let opened = sidedb::Store::open_read_only(&store)
        .with_context(|| format!("opening {}", store.display()))?;
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    opened
        .export(&mut out)
        .with_context(|| format!("exporting {}", store.display()))?;
    out.flush().context("writing to stdout")?;
    Ok(())
}
