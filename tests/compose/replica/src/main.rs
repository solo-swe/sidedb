//! One replica of the compose tests, run in a client container by the driver (`tests/compose.rs`) one command at a
//! time. Each case has its own store, clone and data ref under `/data/<case>`, so cases never share state. What it
//! prints is a line per fact, for the driver to read.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use sidedb::{
    Change, FieldType, GitTransport, ItemId, KindSchema, Lens, Mapping, Schema, Store, SyncLimits,
    Value,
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
    /// Makes `count` edits to the title, each its own commit
    Edits { id: ItemId, count: usize },
    /// Prints a scalar or list field, or `none`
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
    /// Prints every item, as the export's JSON, at the database's own schema: the same on every replica, whatever
    /// version it runs
    Dump,
}

/// The application's schema at `version`: 0 for the other cases. For the versions case (ADR-004), 1 is a task with an
/// owner; 2 renames it the assignee; 3 makes it a list, the assignees.
fn schema(version: u32) -> Schema {
    let task = KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("status", FieldType::Scalar)
        .index("status");
    if version == 0 {
        return Schema::new().kind("task", task);
    }
    let mut schema = Schema::new().kind("task", task.field("owner", FieldType::Scalar));
    if version >= 2 {
        schema = schema.lens(Lens::new().rename_field("task", "owner", "assignee"));
    }
    if version >= 3 {
        schema = schema.lens(
            Lens::new()
                .convert_field(
                    "task",
                    "assignee",
                    FieldType::List,
                    Mapping::Wrap,
                    Mapping::Head,
                )
                .rename_field("task", "assignee", "assignees"),
        );
    }
    schema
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
    let schema = if matches!(cli.command, Action::Dump) {
        Schema::stored()
    } else {
        schema(cli.schema_version)
    };
    let mut store =
        Store::open_in_repository(&clone, "replica", schema).context("opening the store")?;
    match cli.command {
        Action::Create { status } => {
            let id = store.put(Change::create("task").set("status", status))?;
            println!("{id}");
        }
        Action::Set { id, field, value } => {
            store.put(Change::update(id).set(field, value))?;
        }
        Action::Push { id, field, value } => {
            store.put(Change::update(id).push(field, value))?;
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
                Some(Value::List(values)) => println!("{values:?}"),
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
