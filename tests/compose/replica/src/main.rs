//! One replica of the compose tests, run in a client container by the driver (`tests/compose.rs`) one command at a
//! time. Each case has its own clone under `/data/<case>` and its own database, named after the case, synced through
//! the git server, so cases never share state. What it prints is a line per fact, for the driver to read.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use sidedb::{Database, GitRepository, Repository, RepositoryOptions, SyncOptions};
use sidedb::{
    Change, Error, FieldType, Item, ItemId, Kind, KindSchema, Lens, Mapping, Query, SchemaChange,
    Settings, SyncMode, Value, VersionId,
};

#[derive(Parser)]
#[command(about = "A sidedb replica for the compose tests")]
struct Cli {
    /// The case: its clone and its database are its own
    #[arg(long)]
    case: String,
    /// The git server's address
    #[arg(long, default_value = "git://git/data.git")]
    remote: String,
    /// The application's version (`schema`): 0, the other cases' schema; 1 to 3, the versions case's
    #[arg(long, default_value_t = 0)]
    schema_version: u32,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Creates a task; prints its ID
    Create { status: String },
    /// Sets a scalar field
    Set {
        id: ItemId,
        field: String,
        value: String,
    },
    /// Adds to a list field
    Push {
        id: ItemId,
        field: String,
        value: String,
    },
    /// Prints a scalar or list field, or `none`
    Get { id: ItemId, field: String },
    /// Syncs; prints what it did
    Sync,
    /// Prints every item, deleted ones too, a JSON line each, at the database's own schema: the same on every replica,
    /// whatever version it runs
    Dump,
}

/// The application's chain of schema changes up to `version`: 0 for the other cases. For the versions case (ADR-004),
/// 1 is a task with an owner; 2 renames it the assignee; 3 makes it a list, the assignees. Each is ensured in turn, its
/// parent the one before, so a lens made elsewhere never comes between them; the last is the version the replica
/// works at.
fn ensure_schema(db: &Database, version: u32) -> sidedb::Result<VersionId> {
    let task = KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("status", FieldType::Scalar)
        .index("status");
    if version == 0 {
        return db
            .schema()
            .update(&SchemaChange::first().kind("task", task));
    }
    let mut at = db
        .schema()
        .update(&SchemaChange::first().kind("task", task.field("owner", FieldType::Scalar)))?;
    if version >= 2 {
        at = db.schema().update(
            &SchemaChange::new(Lens::new().rename_field("task", "owner", "assignee")).parent(at),
        )?;
    }
    if version >= 3 {
        at = db.schema().update(
            &SchemaChange::new(
                Lens::new()
                    .convert_field(
                        "task",
                        "assignee",
                        FieldType::List,
                        Mapping::Wrap,
                        Mapping::Head,
                    )
                    .rename_field("task", "assignee", "assignees"),
            )
            .parent(at),
        )?;
    }
    Ok(at)
}

fn git(clone: &Path, args: &[&str]) -> anyhow::Result<()> {
    let status = Command::new("git")
        .args(args)
        .current_dir(clone)
        .status()
        .with_context(|| format!("running git {args:?}"))?;
    if !status.success() {
        bail!("git {args:?}: {status}");
    }
    Ok(())
}

/// The case's clone, its `origin` the git server; made by the first command
fn clone(case: &str, remote: &str) -> anyhow::Result<PathBuf> {
    let clone = PathBuf::from("/data").join(case).join("clone");
    std::fs::create_dir_all(&clone).with_context(|| format!("creating {}", clone.display()))?;
    if !clone.join(".git").exists() {
        git(&clone, &["init", "--quiet"])?;
        git(&clone, &["remote", "add", "origin", remote])?;
    }
    Ok(clone)
}

/// The case's database, made in this clone by its first command; it syncs only when told, so what each command pushes
/// and pulls is the driver's to say
fn open(clone: &Path, case: &str) -> anyhow::Result<Database> {
    let repo = GitRepository::open(&RepositoryOptions::new(clone)).context("opening the clone")?;
    let db = match repo.create(case) {
        Ok(db) => db,
        Err(Error::DatabaseExists(_)) => repo.database(case)?,
        Err(error) => return Err(error).context("creating the database"),
    };
    db.update(&Settings::new().sync(SyncMode::Manual))?;
    Ok(db)
}

fn item(db: &Database, id: ItemId) -> anyhow::Result<Item> {
    let mut shown = db.items().show(&[id])?;
    Ok(shown.next().with_context(|| format!("no item {id}"))??)
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let clone = clone(&cli.case, &cli.remote)?;
    let db = open(&clone, &cli.case)?;
    if matches!(cli.command, Action::Dump) {
        let mut out = String::new();
        for item in db.items().list(&Query::all().with_deleted())? {
            out.push_str(&serde_json::to_string(&item)?);
            out.push('\n');
        }
        print!("{out}");
        return Ok(());
    }
    let version = ensure_schema(&db, cli.schema_version).context("ensuring the schema")?;
    let db = db.at_schema(&version)?;
    let items = db.items();
    match cli.command {
        Action::Create { status } => {
            let id = items.create(&Kind::new("task"), &Change::new().set("status", status))?;
            println!("{id}");
        }
        Action::Set { id, field, value } => {
            let change = Change::new().set(field, value);
            items.update(id, item(&db, id)?.version(), &change)?;
        }
        Action::Push { id, field, value } => {
            let change = Change::new().push(field, value);
            items.update(id, item(&db, id)?.version(), &change)?;
        }
        Action::Get { id, field } => {
            match item(&db, id)?.field(&field) {
                Some(Value::Scalar(value)) => println!("{value:?}"),
                Some(Value::List(values)) => println!("{values:?}"),
                _ => println!("none"),
            }
        }
        Action::Sync => {
            let now = SyncOptions::new().now();
            let report = db.sync_with(&now).context("syncing")?.unwrap_or_default();
            println!("pushed {}", report.pushed.len());
            println!("pulled {}", report.pulled.len());
            println!("deferred {}", report.deferred.len());
            println!("trimmed {}", report.trimmed.len());
            println!("dropped {}", report.dropped_replicas.len());
            for refused in report.refused {
                println!("refused {} {:?}", refused.item, refused.reason);
            }
        }
        Action::Dump => unreachable!("printed above"),
    }
    Ok(())
}
