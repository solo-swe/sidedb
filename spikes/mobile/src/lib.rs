//! SDB-54's spike: sidedb's engine on a phone, synced through gix or S3, measured.
//!
//! One library for every place it runs: the `measure` binary on Linux and on an Android emulator (`adb shell`), and
//! an app through UniFFI ([`run_scenario`]). Each scenario reports what it took (time, requests, bytes, memory);
//! nothing asserts on time (the project's rule): the figures go in `docs/spikes/mobile.md`.

#[cfg(feature = "git")]
pub mod git;
#[cfg(feature = "s3")]
pub mod s3;

use std::path::Path;
use std::sync::{Arc, Barrier, Mutex};
use std::time::Instant;

use sidedb::fuzzing::{RemoteItem, Schema, Store, Transport, Version};
use sidedb::{Change, FieldType, ItemId, KindSchema, SyncReport, TransportError};

#[cfg(feature = "git")]
pub use git::{GitLocation, GixTransport};
#[cfg(feature = "s3")]
pub use s3::{S3Location, S3Transport};

uniffi::setup_scaffolding!();

/// Where the database is shared: a git host or an S3 bucket.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum SharedHome {
    #[cfg(feature = "git")]
    Git { location: GitLocation },
    #[cfg(feature = "s3")]
    S3 { location: S3Location },
    /// Nowhere: a build with neither transport, to measure sidedb's own size.
    Nowhere,
}

/// What one step cost.
#[derive(Debug, Clone, Default, serde::Serialize, uniffi::Record)]
pub struct Measurement {
    pub step: String,
    pub millis: u64,
    /// Round trips to the remote: a git fetch or push, an S3 request.
    pub requests: u64,
    pub gets: u64,
    pub puts: u64,
    pub conflicts: u64,
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub pulled: u64,
    pub pushed: u64,
    /// The replica's sidedb store and hidden git repository on disk after the step.
    pub disk_bytes: u64,
    /// The process's peak resident memory so far (Linux and Android: `VmHWM`).
    pub peak_memory_bytes: u64,
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum SpikeError {
    #[error("{message}")]
    Failed { message: String },
}

macro_rules! failed_from {
    ($($error:ty),*) => {$(
        impl From<$error> for SpikeError {
            fn from(e: $error) -> Self {
                Self::Failed { message: e.to_string() }
            }
        }
    )*};
}
failed_from!(std::io::Error, sidedb::Error, sidedb::TransportError);

/// What a transport did, counted as it goes; shared by the transport and the scenario reading it.
#[derive(Debug, Clone, Default)]
pub struct RequestCounter(Arc<Mutex<Counts>>);

#[derive(Debug, Clone, Copy, Default)]
struct Counts {
    connections: u64,
    gets: u64,
    puts: u64,
    conflicts: u64,
    sent: u64,
    received: u64,
}

impl RequestCounter {
    fn with(&self, f: impl FnOnce(&mut Counts)) {
        f(&mut self.0.lock().expect("never poisoned"));
    }

    pub fn add_connection(&self) {
        self.with(|c| c.connections += 1);
    }

    pub fn add_get(&self) {
        self.with(|c| c.gets += 1);
    }

    pub fn add_put(&self, bytes: usize) {
        self.with(|c| {
            c.puts += 1;
            c.sent += bytes as u64;
        });
    }

    pub fn add_received(&self, bytes: usize) {
        self.with(|c| c.received += bytes as u64);
    }

    pub fn add_conflict(&self) {
        self.with(|c| c.conflicts += 1);
    }

    fn take(&self) -> Counts {
        std::mem::take(&mut self.0.lock().expect("never poisoned"))
    }
}

/// Holds nothing and keeps nothing: a build with it alone still has all of sidedb's engine, for its size.
struct NoTransport;

impl Transport for NoTransport {
    fn list(&mut self) -> Result<Vec<RemoteItem>, TransportError> {
        Ok(Vec::new())
    }

    fn fetch(&mut self, id: ItemId) -> Result<Vec<u8>, TransportError> {
        Err(std::io::Error::other(format!("no item {id}")).into())
    }

    fn store(
        &mut self,
        _id: ItemId,
        _document: &[u8],
        _version: &Version,
        _expected: Option<&Version>,
    ) -> Result<(), TransportError> {
        Ok(())
    }
}

/// The schema every scenario uses: a task, as atm's, with a searched description.
fn schema() -> Schema {
    Schema::new().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("status", FieldType::Scalar)
            .field("description", FieldType::Text)
            .index("status")
            .search("description"),
    )
}

/// One device: its sidedb store and its transport, in a folder of its own.
pub struct Replica {
    folder: std::path::PathBuf,
    store: Store,
    transport: Box<dyn Transport + Send>,
    counter: RequestCounter,
}

impl Replica {
    /// # Errors
    /// What the store or the transport can't open.
    pub fn open(folder: &Path, remote: &SharedHome) -> Result<Self, SpikeError> {
        std::fs::create_dir_all(folder)?;
        let counter = RequestCounter::default();
        let transport: Box<dyn Transport + Send> = match remote {
            #[cfg(feature = "git")]
            SharedHome::Git { location } => Box::new(GixTransport::open(
                folder,
                location.clone(),
                counter.clone(),
            )?),
            SharedHome::Nowhere => Box::new(NoTransport),
            #[cfg(feature = "s3")]
            SharedHome::S3 { location } => Box::new(S3Transport::new(location, counter.clone())?),
        };
        let store = Store::open(folder.join("store"), schema())?;
        Ok(Self {
            folder: folder.to_owned(),
            store,
            transport,
            counter,
        })
    }

    /// Creates `count` tasks, each with a title, a status and a paragraph of description.
    ///
    /// # Errors
    /// What the store can't write.
    pub fn create(&mut self, count: usize) -> Result<Vec<ItemId>, SpikeError> {
        let changes = (0..count).map(|i| {
            Change::create("task")
                .set("title", format!("Task {i}"))
                .set("status", "todo")
                .set_text(
                    "description",
                    format!("Task {i}: sign people in, check their tokens, and keep the session for a day."),
                )
        });
        Ok(self.store.put_all(changes)?)
    }

    /// Edits each of `ids` once: its status set, and a line added to its description.
    ///
    /// # Errors
    /// What the store can't write.
    pub fn edit(&mut self, ids: &[ItemId], round: usize) -> Result<(), SpikeError> {
        let changes = ids.iter().map(|id| {
            Change::update(*id)
                .set(
                    "status",
                    if round.is_multiple_of(2) {
                        "doing"
                    } else {
                        "todo"
                    },
                )
                .insert_text("description", 0, format!("Edit {round}. "))
        });
        self.store.put_all(changes)?;
        Ok(())
    }

    /// Syncs, and measures it.
    ///
    /// # Errors
    /// A sync that failed.
    pub fn sync(&mut self, step: &str) -> Result<Measurement, SpikeError> {
        self.counter.take();
        let started = Instant::now();
        let report: SyncReport = self.store.sync(&mut *self.transport)?;
        let millis = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let counts = self.counter.take();
        Ok(Measurement {
            step: step.to_owned(),
            millis,
            requests: counts.connections + counts.gets + counts.puts,
            gets: counts.gets,
            puts: counts.puts,
            conflicts: counts.conflicts,
            bytes_sent: counts.sent,
            bytes_received: counts.received,
            pulled: report.pulled.len() as u64,
            pushed: report.pushed.len() as u64,
            disk_bytes: folder_bytes(&self.folder),
            peak_memory_bytes: peak_memory(),
        })
    }
}

/// The scenarios the spike measures.
#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum Scenario {
    /// A device creates `items` tasks and syncs; a second device's first sync; one change pushed, then 100; a sync
    /// with nothing new; one change pulled.
    Basics { items: u32 },
    /// `items` tasks edited `edits` times in all, a sync every `per_sync` edits; then a new device's first sync.
    History {
        items: u32,
        edits: u32,
        per_sync: u32,
    },
    /// Two devices each change `items` tasks and sync at the same moment: one push is refused, and pulls and pushes
    /// again.
    Concurrent { items: u32 },
}

/// Runs `scenario` against `remote`, with each device's files under `folder`.
///
/// # Errors
/// A step that failed.
#[uniffi::export]
pub fn run_scenario(
    folder: String,
    scenario: Scenario,
    remote: SharedHome,
) -> Result<Vec<Measurement>, SpikeError> {
    let folder = Path::new(&folder);
    #[cfg(feature = "s3")]
    if let SharedHome::S3 { location } = &remote {
        S3Transport::new(location, RequestCounter::default())?.create_bucket()?;
    }
    let mut out = Vec::new();
    match scenario {
        Scenario::Basics { items } => {
            let mut a = Replica::open(&folder.join("a"), &remote)?;
            let ids = a.create(items as usize)?;
            out.push(a.sync(&format!("first push of {items} items"))?);
            let mut b = Replica::open(&folder.join("b"), &remote)?;
            out.push(b.sync(&format!("new device's first sync of {items} items"))?);
            a.edit(&ids[..1], 1)?;
            out.push(a.sync("push of 1 change")?);
            a.edit(&ids[..100.min(ids.len())], 2)?;
            out.push(a.sync("push of 100 changes")?);
            out.push(a.sync("sync with nothing new")?);
            out.push(b.sync("pull of 100 changes")?);
            a.edit(&ids[..1], 3)?;
            a.sync("push of 1 change")?;
            out.push(b.sync("pull of 1 change")?);
        }
        Scenario::History {
            items,
            edits,
            per_sync,
        } => {
            let mut a = Replica::open(&folder.join("a"), &remote)?;
            let ids = a.create(items as usize)?;
            a.sync("seed")?;
            let mut done = 0;
            let mut round = 0;
            let started = Instant::now();
            while done < edits as usize {
                let batch = (per_sync as usize).min(edits as usize - done);
                let chosen: Vec<ItemId> = (0..batch).map(|i| ids[(done + i) % ids.len()]).collect();
                a.edit(&chosen, round)?;
                a.sync("history")?;
                done += batch;
                round += 1;
            }
            out.push(Measurement {
                step: format!("{edits} edits in {round} syncs"),
                millis: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                disk_bytes: folder_bytes(&folder.join("a")),
                peak_memory_bytes: peak_memory(),
                ..Measurement::default()
            });
            let mut full = Replica::open(&folder.join("full"), &shallow(&remote, false))?;
            out.push(full.sync("new device, full history")?);
            let mut tip = Replica::open(&folder.join("tip"), &shallow(&remote, true))?;
            out.push(tip.sync("new device, the tip only")?);
        }
        Scenario::Concurrent { items } => {
            let mut a = Replica::open(&folder.join("a"), &remote)?;
            let ids = a.create(items as usize)?;
            a.sync("seed")?;
            let mut b = Replica::open(&folder.join("b"), &remote)?;
            b.sync("seed")?;
            a.edit(&ids, 1)?;
            b.edit(&ids, 2)?;
            let barrier = Arc::new(Barrier::new(2));
            let results = std::thread::scope(|scope| {
                let handles: Vec<_> = [
                    ("device A, at the same moment", &mut a),
                    ("device B, at the same moment", &mut b),
                ]
                .into_iter()
                .map(|(step, replica)| {
                    let barrier = Arc::clone(&barrier);
                    scope.spawn(move || {
                        barrier.wait();
                        replica.sync(step)
                    })
                })
                .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().expect("no panic"))
                    .collect::<Vec<_>>()
            });
            for result in results {
                out.push(result?);
            }
            out.push(a.sync("device A again")?);
            out.push(b.sync("device B again")?);
        }
    }
    Ok(out)
}

fn shallow(remote: &SharedHome, shallow: bool) -> SharedHome {
    let _ = shallow;
    match remote {
        #[cfg(feature = "git")]
        SharedHome::Git { location } => SharedHome::Git {
            location: GitLocation {
                shallow,
                ..location.clone()
            },
        },
        _ => remote.clone(),
    }
}

/// The bytes of every file under `path`.
#[must_use]
pub fn folder_bytes(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| match entry.metadata() {
            Ok(m) if m.is_dir() => folder_bytes(&entry.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// The process's peak resident memory, from `/proc/self/status`; 0 where there's none.
#[must_use]
pub fn peak_memory() -> u64 {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|rest| {
            rest.trim()
                .trim_end_matches("kB")
                .trim()
                .parse::<u64>()
                .ok()
        })
        .map_or(0, |kb| kb * 1024)
}
