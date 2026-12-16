//! The `sidedb` command (design §4.4): reads the databases among a git repository's refs, without writing anything.
//! `sidedb listdbs` lists them; `sidedb export --json [--db <ref>] [ID ...]` prints a database's items as JSON.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use sidedb::{GitDatabase, GitRepository, ItemId, RefSource};

#[derive(Debug, Parser)]
#[command(
    name = "sidedb",
    version,
    about = "Read the sidedb databases in a git repository's refs, without writing anything"
)]
struct Cli {
    /// Run in this folder, as git's -C: any folder in the clone
    #[arg(short = 'C', value_name = "FOLDER", default_value = ".", global = true)]
    folder: PathBuf,
    /// The remote whose refs are read, by name or URL
    #[arg(long, value_name = "REMOTE", default_value = "origin", global = true)]
    remote: String,
    /// Read the clone's copy of the remote's refs as its last sync left them, without the network
    #[arg(long, global = true)]
    offline: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// List the databases among the refs: each ref, its item count, its format and the Loro version that wrote it
    Listdbs,
    /// Print a database's items as JSON, deleted ones too: their fields, links and a summary of their history
    Export {
        /// Print JSON, the format the crate's docs describe (the only format for now)
        #[arg(long, required = true)]
        json: bool,
        /// The database's ref (`listdbs` lists them); needed only when there are several
        #[arg(long, value_name = "REF")]
        db: Option<String>,
        /// The items to print, by ID; every item without one
        #[arg(value_name = "ID")]
        ids: Vec<ItemId>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let source = if cli.offline {
        RefSource::LastSync(cli.remote)
    } else {
        RefSource::Remote(cli.remote)
    };
    let repository = GitRepository::new(cli.folder, source);
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let result = run(&repository, cli.command, &mut out).and_then(|code| {
        out.flush().context("writing to stdout")?;
        Ok(code)
    });
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("Error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(
    repository: &GitRepository,
    command: Command,
    out: &mut dyn Write,
) -> anyhow::Result<ExitCode> {
    let databases = repository
        .databases()
        .with_context(|| format!("reading {}", describe(repository.source())))?;
    match command {
        Command::Listdbs => {
            if databases.is_empty() {
                eprintln!("{}", none_found(repository.source()));
            }
            for database in &databases {
                let line = listing(
                    database.data_ref(),
                    database.items(),
                    database.format(),
                    database.loro(),
                );
                writeln!(out, "{line}").context("writing to stdout")?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Export { json: _, db, ids } => {
            let names: Vec<&str> = databases.iter().map(GitDatabase::data_ref).collect();
            let database = &databases[choose(&names, db.as_deref(), repository.source())?];
            let refused = repository
                .export(database, &ids, out)
                .with_context(|| format!("exporting {}", database.data_ref()))?;
            for item in &refused {
                eprintln!("left out {}: {:?}", item.item, item.reason);
            }
            Ok(if refused.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
    }
}

/// Which of the databases, by their refs' `names`, a command reads: the one `--db` names, else the only one there is.
fn choose(names: &[&str], db: Option<&str>, source: &RefSource) -> anyhow::Result<usize> {
    match (db, names) {
        (Some(name), _) => match names.iter().position(|n| *n == name) {
            Some(at) => Ok(at),
            None if names.is_empty() => bail!("no database {name}: {}", none_found(source)),
            None => bail!(
                "no database {name} among {}: there are {}",
                describe(source),
                names.join(", ")
            ),
        },
        (None, []) => bail!("{}", none_found(source)),
        (None, [_]) => Ok(0),
        (None, _) => bail!(
            "{} hold several databases, {}: name one with --db",
            describe(source),
            names.join(", ")
        ),
    }
}

/// Where the refs come from, for a message.
fn describe(source: &RefSource) -> String {
    match source {
        RefSource::LastSync(remote) => {
            format!("the clone's copy of {remote}'s refs, as its last sync left them")
        }
        RefSource::Remote(remote) => format!("the refs of {remote}"),
    }
}

fn none_found(source: &RefSource) -> String {
    let hint = match source {
        RefSource::LastSync(_) => " (without --offline, the remote is read)",
        RefSource::Remote(_) => "",
    };
    format!("no database among {}{hint}", describe(source))
}

/// One line of `listdbs`: the ref, its items, its format and its Loro, separated by tabs.
fn listing(data_ref: &str, items: usize, format: u64, loro: Option<&str>) -> String {
    format!(
        "{data_ref}\t{items} item{}\tformat {format}\tLoro {}",
        if items == 1 { "" } else { "s" },
        loro.unwrap_or("unknown")
    )
}

#[cfg(test)]
mod tests;
