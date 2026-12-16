//! One replica of the compose tests, run in a client container by the driver (`tests/compose.rs`) one command at a
//! time. Each case has its own store, clone and data ref under `/data/<case>`, so cases never share state. What it
//! prints is a line per fact, for the driver to read.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use sidedb::{
    Change, DerivedData, FieldType, GitTransport, Hook, Item, ItemId, KindSchema, Neighbor, Schema,
    Store, SyncLimits, Value,
};

#[derive(Parser)]
#[command(about = "A sidedb replica for the compose tests")]
struct Cli {
    /// The case: its store, clone and data ref are its own
    #[arg(long)]
    case: String,
    /// The git server's address
    #[arg(long, default_value = "git://git/data.git")]
    remote: String,
    /// The application's version, for the migration case: 0, the other cases' schema; 1 to 3, a task with an owner,
    /// then an assignee copied from it (2, writable from 1), then the owner dropped (3)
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
    /// Makes `count` edits to the title, each its own commit
    Edits { id: ItemId, count: usize },
    /// Prints a scalar field, or `none`
    Get { id: ItemId, field: String },
    /// Syncs; prints what it did
    Sync {
        /// Drops every replica the remote hasn't heard from since
        #[arg(long)]
        no_ttl: bool,
        /// Trims this item's history in this sync. A trim request lives in the store's memory, so it is made in the
        /// process that syncs
        #[arg(long)]
        trim: Option<ItemId>,
    },
    /// Prints every item, as the export's JSON
    Dump,
}

fn schema(version: u32) -> Schema {
    let task = KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("status", FieldType::Scalar)
        .index("status");
    match version {
        0 => Schema::new().kind("task", task),
        1 => Schema::new().kind("task", task.field("owner", FieldType::Scalar).version(1)),
        2 => Schema::new()
            .kind(
                "task",
                task.field("owner", FieldType::Scalar)
                    .field("assignee", FieldType::Scalar)
                    .version(2)
                    .writable_from(1),
            )
            .hook(Steps),
        _ => Schema::new()
            .kind(
                "task",
                task.field("owner", FieldType::Scalar)
                    .field("assignee", FieldType::Scalar)
                    .version(3),
            )
            .hook(Steps),
    }
}

/// The migration case's steps. 2, expand: `assignee` follows `owner`, which stays (version 1 may still write it).
/// 3, contract: `owner` is moved into `assignee` a last time and unset.
#[derive(Debug)]
struct Steps;

impl Hook for Steps {
    fn version(&self) -> &'static str {
        "1"
    }

    fn derive(&self, _: &Item, _: &[Neighbor]) -> DerivedData {
        DerivedData::new()
    }

    fn migrate(&self, item: &Item, to: u32) -> Option<Change> {
        let owner = item.field("owner")?;
        let Value::Scalar(scalar) = owner else {
            return None;
        };
        let change = Change::update(item.id());
        let change = if item.field("assignee") == Some(owner) {
            change
        } else {
            change.set("assignee", scalar.clone())
        };
        match to {
            2 if item.field("assignee") != Some(owner) => {
                Some(change.message("assignee follows owner"))
            }
            3 => Some(change.unset("owner").message("owner dropped")),
            _ => None,
        }
    }
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let dir = PathBuf::from("/data").join(&cli.case);
    let clone = dir.join("clone");
    std::fs::create_dir_all(&clone).with_context(|| format!("creating {}", clone.display()))?;
    if !clone.join(".git").exists() {
        let status = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&clone)
            .status()
            .context("running git init")?;
        if !status.success() {
            bail!("git init: {status}");
        }
    }
    let mut store = Store::open_in_repository(&clone, "replica", schema(cli.schema_version))
        .context("opening the store")?;
    match cli.command {
        Action::Create { status } => {
            let id = store.put(Change::create("task").set("status", status))?;
            println!("{id}");
        }
        Action::Set { id, field, value } => {
            store.put(Change::update(id).set(field, value))?;
        }
        Action::Edits { id, count } => {
            for n in 0..count {
                store.put(Change::update(id).set("title", format!("edit {n}")))?;
            }
        }
        Action::Get { id, field } => {
            let item = store.get(id)?.with_context(|| format!("no item {id}"))?;
            match item.field(&field) {
                Some(Value::Scalar(value)) => println!("{value:?}"),
                _ => println!("none"),
            }
        }
        Action::Sync { no_ttl, trim } => {
            if let Some(id) = trim {
                store.trim(id);
            }
            let data_ref = format!("refs/sidedb-compose/{}", cli.case);
            let mut transport = GitTransport::new(&clone, &cli.remote, &data_ref)?
                .with_author("sidedb compose", "compose@example.invalid");
            let limits = if no_ttl {
                SyncLimits {
                    replica_ttl: Duration::ZERO,
                    ..SyncLimits::default()
                }
            } else {
                SyncLimits::default()
            };
            let report = store.sync_with(&mut transport, limits).context("syncing")?;
            println!("pushed {}", report.pushed.len());
            println!("pulled {}", report.pulled.len());
            println!("deferred {}", report.deferred.len());
            println!("trimmed {}", report.trimmed.len());
            println!("dropped {}", report.dropped_replicas.len());
            for refused in report.refused {
                println!("refused {} {:?}", refused.item, refused.reason);
            }
        }
        Action::Dump => {
            let mut out = std::io::stdout().lock();
            store.export(&mut out)?;
        }
    }
    Ok(())
}
