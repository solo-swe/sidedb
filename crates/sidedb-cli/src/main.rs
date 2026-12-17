//! The `sidedb` command (design §4.4, §3.6): a git repository's sidedb databases, by name. Every command works on the
//! clone's own copy.
//!
//! - `sidedb listdbs [--include-deleted]` lists the clone's databases;
//! - `sidedb deletedb <NAME>` deletes one, and `sidedb restoredb <NAME>` undoes its latest deletion: changes like any
//!   other, which its next sync carries to every replica;
//! - `sidedb setschema <NAME> <FILE>` adds a version to its schema (ADR-004), shared the same way;
//! - `sidedb export --json [--db <NAME>] [ID ...]` prints its items; with `--at <commit or tag>`, as they were at a
//!   commit its syncs shared (§4.5), which `sidedb log [--db <NAME>] [--limit N]` lists;
//! - `sidedb history [--db <NAME>] <ID>` prints an item's changes: when, who, which fields, and the message;
//! - `sidedb sync [NAME]` syncs one database now, or every one the clone holds or its remote shares;
//! - `sidedb status [--db <NAME>]` shows how syncing goes for each, its last failure included, syncing nothing.
//!
//! Before a command reads a database, and after one writes it, the database syncs when a sync is due (§3.5), unless
//! `git config sidedb.<name>.sync manual`: sync is sidedb's, and a failed one only warns, the command going on with the
//! clone's copy.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use sidedb::{
    Author, DatabaseSummary, Error, GitDatabase, GitRepository, ItemId, SchemaChange, Store,
    SyncReport, SyncSchedule, SyncStatus,
};

#[derive(Debug, Parser)]
#[command(
    name = "sidedb",
    version,
    about = "A git repository's sidedb databases"
)]
struct Cli {
    /// Run in this folder, as git's -C: any folder in the clone
    #[arg(short = 'C', value_name = "FOLDER", default_value = ".", global = true)]
    folder: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// List the clone's databases by name, each with its item count
    Listdbs {
        /// List deleted databases too, with how many items a restore brings back
        #[arg(long)]
        include_deleted: bool,
    },
    /// Delete a database: its items are set aside, kept in its history, and its next sync deletes it everywhere
    Deletedb {
        /// The database's name, as listdbs lists it
        name: String,
    },
    /// Undo a database's latest deletion: its items come back, and its next sync restores it everywhere
    Restoredb {
        /// The database's name, as listdbs --include-deleted lists it
        name: String,
    },
    /// Add a version to a database's schema, from a JSON file: its first kinds, or a lens from its latest version. Each
    /// application goes on reading it at its own version; its next sync shares the new one with every replica
    Setschema {
        /// The database's name, as listdbs lists it
        name: String,
        /// The schema change, JSON: {"kinds": {...}}, or {"lens": [...]} with an optional "parent" version
        file: PathBuf,
    },
    /// Print a database's items as JSON, deleted ones too: their fields, links and a summary of their history
    Export {
        /// Print JSON, the format the crate's docs describe (the only format for now)
        #[arg(long, required = true)]
        json: bool,
        /// The database, by name; needed only when the clone has several
        #[arg(long, value_name = "NAME")]
        db: Option<String>,
        /// Print the items as they were at this commit its syncs shared (`log` lists them), or at this tag
        #[arg(long, value_name = "COMMIT or TAG")]
        at: Option<String>,
        /// Print with each item what its schema's expressions derive for it, under "derived": its fields and events
        #[arg(long, conflicts_with = "at")]
        derived: bool,
        /// The items to print, by ID; every item without one
        #[arg(value_name = "ID")]
        ids: Vec<ItemId>,
    },
    /// List the commits a database's syncs shared, newest first, as the clone's last sync left them: each one a push
    Log {
        /// The database, by name; needed only when the clone has several
        #[arg(long, value_name = "NAME")]
        db: Option<String>,
        /// The most commits to list
        #[arg(long, value_name = "N", default_value_t = 100)]
        limit: usize,
    },
    /// Print an item's history, oldest first: a line per change, with its time in UTC, who wrote it, the fields it
    /// changed and its message
    History {
        /// The database, by name; needed only when the clone has several
        #[arg(long, value_name = "NAME")]
        db: Option<String>,
        /// The item, by ID
        id: ItemId,
    },
    /// Sync a database now, whatever its schedule: what this clone changed goes to every replica, and what they changed
    /// comes in. Without a name, every database this clone holds or its remote shares
    Sync {
        /// The database's name; a database the clone doesn't hold yet is taken from its remote
        name: Option<String>,
    },
    /// Show how syncing goes for each database, a line each: when it last synced, its last failure and why, when it
    /// syncs next, and whether it has writes no sync has shared yet. Syncs nothing
    Status {
        /// Only this database, by name
        #[arg(long, value_name = "NAME")]
        db: Option<String>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let result = run(&cli.folder, cli.command, &mut out).and_then(|code| {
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

fn run(folder: &Path, command: Command, out: &mut dyn Write) -> anyhow::Result<ExitCode> {
    match command {
        Command::Listdbs { include_deleted } => listdbs(folder, include_deleted, out),
        Command::Deletedb { name } => {
            sync_due(folder, &[&name]);
            let deleted = Store::delete_in_repository(folder, &name)
                .with_context(|| format!("deleting {name}"))?;
            sync_due(folder, &[&name]);
            writeln!(
                out,
                "deleted {name}: {} set aside; `sidedb restoredb {name}` brings {} back",
                items(deleted),
                if deleted == 1 { "it" } else { "them" }
            )
            .context("writing to stdout")?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Restoredb { name } => {
            sync_due(folder, &[&name]);
            let restored = Store::restore_in_repository(folder, &name)
                .with_context(|| format!("restoring {name}"))?;
            sync_due(folder, &[&name]);
            writeln!(out, "restored {name}: {} back", items(restored))
                .context("writing to stdout")?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Setschema { name, file } => {
            let json = std::fs::read_to_string(&file)
                .with_context(|| format!("reading {}", file.display()))?;
            let change = SchemaChange::from_json(&json)
                .with_context(|| format!("reading {}", file.display()))?;
            // In line with the schema the other replicas shared first: a lens starts from the latest version
            sync_due(folder, &[&name]);
            let version = Store::set_schema_in_repository(folder, &name, &change)
                .with_context(|| format!("changing the schema of {name}"))?;
            sync_due(folder, &[&name]);
            writeln!(
                out,
                "set the schema of {name}: version {version}, shared by its next sync"
            )
            .context("writing to stdout")?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Export {
            json: _,
            db,
            at,
            derived,
            ids,
        } => {
            let name = database_name(folder, db)?;
            sync_due(folder, &[&name]);
            let Some(rev) = at else {
                let store = Store::open_read_only_in_repository(folder, &name)
                    .with_context(|| format!("opening {name}"))?;
                if derived {
                    store.export_items_derived(&ids, out)
                } else {
                    store.export_items(&ids, out)
                }
                .with_context(|| format!("exporting {name}"))?;
                return Ok(ExitCode::SUCCESS);
            };
            let (repository, database) = synced(folder, &name)?;
            let then = repository
                .database_at(&database, &rev)
                .with_context(|| format!("reading {name} at {rev}"))?;
            let refused = repository
                .export(&then, &ids, out)
                .with_context(|| format!("exporting {name} at {rev}"))?;
            for item in &refused {
                eprintln!("left out {}: {:?}", item.item, item.reason);
            }
            Ok(if refused.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Command::Log { db, limit } => {
            let name = database_name(folder, db)?;
            sync_due(folder, &[&name]);
            let (repository, database) = synced(folder, &name)?;
            let commits = repository
                .log(&database, limit)
                .with_context(|| format!("reading {name}'s history"))?;
            for commit in &commits {
                let line = log_line(
                    &commit.id,
                    commit.time,
                    commit.author.as_ref(),
                    commit.items.len(),
                    &commit.message,
                );
                writeln!(out, "{line}").context("writing to stdout")?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::History { db, id } => history(folder, db, id, out),
        Command::Sync { name } => sync(folder, name, out),
        Command::Status { db } => status(folder, db, out),
    }
}

/// `sidedb status`: how syncing goes for the database `db` names, or for each one the clone holds, from what their
/// files record. It syncs nothing, so it shows a failure that a later command, waiting out the backoff, says nothing of.
fn status(folder: &Path, db: Option<String>, out: &mut dyn Write) -> anyhow::Result<ExitCode> {
    let names = match db {
        Some(name) => vec![name],
        None => Store::databases_in_repository(folder, false)
            .context("listing the databases")?
            .into_iter()
            .map(|database| database.name)
            .collect(),
    };
    if names.is_empty() {
        eprintln!("no database in this repository");
    }
    for name in &names {
        let found = Store::sync_status_in_repository(folder, name)
            .with_context(|| format!("reading how {name} syncs"))?;
        let status = &found.status;
        let failure = status
            .last_failure
            .as_ref()
            .filter(|failure| {
                status
                    .last_success
                    .is_none_or(|success| failure.time > success)
            })
            .map(|failure| (failure.time, failure.message.as_str(), status.failures));
        let line = status_line(
            name,
            found.schedule,
            status.last_success,
            failure,
            status.next_due,
            status.pending_writes,
        );
        writeln!(out, "{line}").context("writing to stdout")?;
    }
    Ok(ExitCode::SUCCESS)
}

/// One line of `status`, separated by tabs: the database's name; when it last synced; its failure since, if any (when,
/// how many in a row, and what was said, escaped as `log` escapes it: git's stderr is a remote's text too); when it syncs
/// next; and whether it has writes no sync has shared.
fn status_line(
    name: &str,
    schedule: SyncSchedule,
    last_success: Option<i64>,
    failure: Option<(i64, &str, u32)>,
    next_due: Option<i64>,
    pending_writes: bool,
) -> String {
    let mut parts = vec![
        name.to_owned(),
        last_success.map_or_else(
            || "never synced".to_owned(),
            |at| format!("synced {}", utc(at)),
        ),
    ];
    if let Some((at, message, in_a_row)) = failure {
        parts.push(format!(
            "failed {} ({in_a_row} in a row): {}",
            utc(at),
            escaped(message.lines().next().unwrap_or_default())
        ));
    }
    parts.push(match (schedule, next_due) {
        (SyncSchedule::WhenDue, Some(due)) => format!("next sync {}", utc(due)),
        (SyncSchedule::WhenDue, None) => "syncs when due".to_owned(),
        (SyncSchedule::WhenAsked, _) => "syncs when asked (sidedb sync)".to_owned(),
        (SyncSchedule::Never, _) => "can't sync (sidedb sync says why)".to_owned(),
    });
    if pending_writes {
        parts.push("writes not shared yet".to_owned());
    }
    parts.join("\t")
}

/// `sidedb history`: the item's commits, oldest first, from the clone's copy, synced first when due.
fn history(
    folder: &Path,
    db: Option<String>,
    id: ItemId,
    out: &mut dyn Write,
) -> anyhow::Result<ExitCode> {
    let name = database_name(folder, db)?;
    sync_due(folder, &[&name]);
    let store = Store::open_read_only_in_repository(folder, &name)
        .with_context(|| format!("opening {name}"))?;
    let history = store
        .history(id)
        .with_context(|| format!("reading {id}'s history"))?
        .with_context(|| format!("{name} has no item {id}"))?;
    if history.trimmed {
        writeln!(
            out,
            "(trimmed: the changes before these are merged into its state)"
        )
        .context("writing to stdout")?;
    }
    for commit in &history.commits {
        let line = history_line(
            commit.time,
            commit.author.as_ref(),
            commit.changed.as_deref(),
            commit.message.as_deref(),
        );
        writeln!(out, "{line}").context("writing to stdout")?;
    }
    Ok(ExitCode::SUCCESS)
}

/// One line of `history`, separated by tabs: a commit's time in UTC, who wrote it, the fields it changed and its
/// message's first line; `-` for what it doesn't record, `?` for fields a trim left unknown. What other replicas wrote
/// is escaped as `log` escapes it.
fn history_line(
    time: Option<i64>,
    author: Option<&Author>,
    changed: Option<&[String]>,
    message: Option<&str>,
) -> String {
    let changed = match changed {
        Some([]) => "-".to_owned(),
        Some(fields) => fields.join(", "),
        None => "?".to_owned(),
    };
    format!(
        "{}\t{}\t{}\t{}",
        time.map_or_else(|| "-".to_owned(), utc),
        author.map_or_else(|| "-".to_owned(), |author| escaped(&author.to_string())),
        escaped(&changed),
        escaped(message.and_then(|m| m.lines().next()).unwrap_or_default())
    )
}

/// `sidedb listdbs`: each database the clone holds, synced first when due, deleted ones only with `include_deleted`.
fn listdbs(folder: &Path, include_deleted: bool, out: &mut dyn Write) -> anyhow::Result<ExitCode> {
    let held = Store::databases_in_repository(folder, true).context("listing the databases")?;
    let names: Vec<&str> = held.iter().map(|d| d.name.as_str()).collect();
    sync_due(folder, &names);
    let databases =
        Store::databases_in_repository(folder, include_deleted).context("listing the databases")?;
    if databases.is_empty() {
        eprintln!("no database in this repository");
    }
    for database in &databases {
        writeln!(out, "{}", listing(database)).context("writing to stdout")?;
    }
    Ok(ExitCode::SUCCESS)
}

/// `sidedb sync`: the database `name` now, or every one the clone holds or its remote shares. One database's failure
/// fails the command; with several, the others still sync.
fn sync(folder: &Path, name: Option<String>, out: &mut dyn Write) -> anyhow::Result<ExitCode> {
    let names = match name {
        Some(name) => vec![name],
        None => Store::databases_to_sync_in_repository(folder).context("listing the databases")?,
    };
    if names.is_empty() {
        bail!("no database in this repository, and none shared by the one it syncs with");
    }
    let mut code = ExitCode::SUCCESS;
    for name in &names {
        let report = match Store::sync_in_repository(folder, name) {
            Ok(report) => report,
            Err(error) if names.len() == 1 => {
                return Err(error).with_context(|| format!("syncing {name}"));
            }
            Err(error) => {
                eprintln!("Error: syncing {name}: {error}");
                code = ExitCode::FAILURE;
                continue;
            }
        };
        writeln!(out, "{}", sync_line(name, &report)).context("writing to stdout")?;
        for refused in &report.refused {
            eprintln!("refused {} of {name}: {}", refused.item, refused.reason);
            code = ExitCode::FAILURE;
        }
    }
    Ok(code)
}

/// What a sync of `name` did, in one line.
fn sync_line(name: &str, report: &SyncReport) -> String {
    let mut parts = vec![format!(
        "synced {name}: {} in, {} out",
        items(report.pulled.len()),
        items(report.pushed.len())
    )];
    let fields = report.concurrent_writes.len();
    if fields > 0 {
        parts.push(format!(
            "{fields} field{} written on both sides, one value kept",
            if fields == 1 { "" } else { "s" }
        ));
    }
    if !report.deferred.is_empty() {
        parts.push(format!(
            "{} left for its next sync",
            items(report.deferred.len())
        ));
    }
    parts.join("; ")
}

/// Syncs each database of `names` when a sync is due, before a command reads it and after one writes it. A failure
/// warns, and the command goes on with the clone's copy; a database the clone doesn't hold is the command's to refuse.
fn sync_due(folder: &Path, names: &[&str]) {
    for name in names {
        let started = now_millis();
        match Store::sync_if_due_in_repository(folder, name) {
            Ok(status) => {
                if let Some(message) = status.as_ref().and_then(|s| failed_since(s, started)) {
                    eprintln!("{}", sync_warning(name, message));
                }
            }
            Err(Error::DatabaseNotFound(_)) => {}
            Err(error) => eprintln!("{}", sync_warning(name, &error.to_string())),
        }
    }
}

/// What the transport said of a sync that failed at `started` or later: one this call ran.
fn failed_since(status: &SyncStatus, started: i64) -> Option<&str> {
    status
        .last_failure
        .as_ref()
        .filter(|failure| failure.time >= started)
        .map(|failure| failure.message.as_str())
}

fn sync_warning(name: &str, message: &str) -> String {
    format!("warning: {name} didn't sync: {message}; it syncs again when due")
}

/// Now, in milliseconds since the epoch: the clock the library's schedule reads.
fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The database a command reads: the one `--db` names, else the clone's only one.
fn database_name(folder: &Path, db: Option<String>) -> anyhow::Result<String> {
    if let Some(name) = db {
        return Ok(name);
    }
    let databases =
        Store::databases_in_repository(folder, false).context("listing the databases")?;
    let names: Vec<&str> = databases.iter().map(|d| d.name.as_str()).collect();
    Ok(only(&names)?.to_owned())
}

/// The only one of the clone's databases, by their `names`.
fn only<'a>(names: &[&'a str]) -> anyhow::Result<&'a str> {
    match names {
        [] => bail!("no database in this repository"),
        [name] => Ok(name),
        _ => bail!(
            "this repository has several databases, {}: name one with --db",
            names.join(", ")
        ),
    }
}

/// What the database `name` shared, as the clone's last sync left it: what `export --at` and `log` read.
fn synced(folder: &Path, name: &str) -> anyhow::Result<(GitRepository, GitDatabase)> {
    let repository = GitRepository::last_sync_of(folder, name)
        .with_context(|| format!("reading {name}'s history"))?;
    let database = repository
        .database(name)
        .with_context(|| format!("reading {name}'s history"))?
        .with_context(|| format!("{name} hasn't synced yet: there is no shared history to read"))?;
    Ok((repository, database))
}

/// A count of items, as a person reads it.
fn items(count: usize) -> String {
    format!("{count} item{}", if count == 1 { "" } else { "s" })
}

/// One line of `log`, separated by tabs: the commit's ID, its time in UTC, its author (`unknown` for a sync from a clone
/// with no git user), how many items it changed and its message's first line. What the remote wrote is printed with its
/// control characters escaped, so a message can't drive the terminal.
fn log_line(id: &str, time: i64, author: Option<&Author>, items: usize, message: &str) -> String {
    format!(
        "{id}\t{}\t{}\t{items} item{}\t{}",
        utc(time),
        author.map_or_else(
            || "unknown".to_owned(),
            |author| escaped(&author.to_string())
        ),
        if items == 1 { "" } else { "s" },
        escaped(message.lines().next().unwrap_or_default())
    )
}

/// Text from a remote, its control characters (a newline, a tab, an escape) written as Rust escapes.
fn escaped(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_default().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// A time in milliseconds since the Unix epoch, as `YYYY-MM-DD HH:MM:SS UTC`: the civil date by Howard Hinnant's
/// algorithm, so no date library is needed.
fn utc(millis: i64) -> String {
    let seconds = millis.div_euclid(1000);
    let (days, of_day) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

/// One line of `listdbs`, separated by tabs: the name and its items; for a deleted database, that it is, and how many
/// items a restore brings back.
fn listing(database: &DatabaseSummary) -> String {
    line(
        &database.name,
        database.deleted,
        database.items,
        database.restorable,
    )
}

fn line(name: &str, deleted: bool, held: usize, restorable: usize) -> String {
    if deleted {
        format!("{name}\tdeleted\t{} to restore", items(restorable))
    } else {
        format!("{name}\t{}", items(held))
    }
}

#[cfg(test)]
mod tests;
