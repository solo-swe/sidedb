//! The folder transport: replicas sharing a disk, and tests.
//!
//! Layout: `items/<the ID's last two hex digits>/<id>.loro`, the document, and `<id>.version` beside it. A store takes
//! the folder's `lock` file for the moment it compares and replaces one item, so two replicas never overwrite each
//! other.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::{RemoteItem, Transport, TransportError, Version};
use crate::ItemId;
use crate::clock::{Clock, SystemClock};

/// How long a store waits for another replica's lock before it takes it as left behind by a crash.
const STALE_LOCK: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct FolderTransport {
    root: PathBuf,
    /// The time a lock's age and the wait for it are measured with.
    clock: Arc<dyn Clock>,
}

impl FolderTransport {
    /// The folder at `root`, created on the first store when it doesn't exist.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            clock: Arc::new(SystemClock),
        }
    }

    #[cfg(test)]
    fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// The folder of the item's files: `items/<the ID's last two hex digits>`.
    fn item_folder(&self, id: ItemId) -> PathBuf {
        let name = id.to_string();
        self.root.join("items").join(&name[name.len() - 2..])
    }

    fn item_path(&self, id: ItemId, extension: &str) -> PathBuf {
        self.item_folder(id).join(format!("{id}.{extension}"))
    }

    fn lock(&self) -> Result<FolderLock, TransportError> {
        fs::create_dir_all(&self.root)?;
        let path = self.root.join("lock");
        let start = self.clock.now();
        loop {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(_) => return Ok(FolderLock { path }),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    let now = self.clock.now();
                    let age = fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|modified| now.duration_since(modified).ok());
                    let waited = now.duration_since(start).unwrap_or_default();
                    if lock_is_stale(age, waited) {
                        // Left behind by a replica that crashed while holding it
                        let _ = fs::remove_file(&path);
                    } else {
                        self.clock.sleep(Duration::from_millis(5));
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}

/// Whether another replica's lock is taken as left behind by a crash: it is older than [`STALE_LOCK`], or this store
/// has waited that long for it. `age` is `None` when the file's time can't be read, or lies in the future (a clock
/// set differently on another machine): only the wait decides then.
fn lock_is_stale(age: Option<Duration>, waited: Duration) -> bool {
    age.is_some_and(|age| age > STALE_LOCK) || waited > STALE_LOCK
}

/// The folder's lock, released when dropped.
struct FolderLock {
    path: PathBuf,
}

impl Drop for FolderLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn read_version(path: &Path) -> Result<Option<Version>, TransportError> {
    match fs::read(path) {
        Ok(bytes) => Version::from_bytes(&bytes).map(Some),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Writes `bytes` to a file beside `path`, then renames it over `path`: a reader sees the old file or the new, whole.
fn replace(path: &Path, bytes: &[u8]) -> Result<(), TransportError> {
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, bytes)?;
    fs::rename(&temporary, path)?;
    Ok(())
}

impl Transport for FolderTransport {
    fn list(&mut self) -> Result<Vec<RemoteItem>, TransportError> {
        let items = self.root.join("items");
        let fan_outs = match fs::read_dir(&items) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut listed = Vec::new();
        for fan_out in fan_outs {
            let fan_out = fan_out?;
            if !fan_out.file_type()?.is_dir() {
                continue;
            }
            for entry in fs::read_dir(fan_out.path())? {
                let path = entry?.path();
                if path.extension().is_none_or(|e| e != "version") {
                    continue;
                }
                // A file that isn't named after an ID isn't an item: left alone
                let Some(id) = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .and_then(|s| s.parse::<ItemId>().ok())
                else {
                    continue;
                };
                if let Some(version) = read_version(&path)? {
                    listed.push(RemoteItem { id, version });
                }
            }
        }
        listed.sort_by_key(|item| item.id);
        Ok(listed)
    }

    fn fetch(&mut self, id: ItemId) -> Result<Vec<u8>, TransportError> {
        Ok(fs::read(self.item_path(id, "loro"))?)
    }

    fn store(
        &mut self,
        id: ItemId,
        document: &[u8],
        version: &Version,
        expected: Option<&Version>,
    ) -> Result<(), TransportError> {
        let document_path = self.item_path(id, "loro");
        let version_path = self.item_path(id, "version");
        let _lock = self.lock()?;
        if read_version(&version_path)?.as_ref() != expected {
            return Err(TransportError::Conflict);
        }
        fs::create_dir_all(self.item_folder(id))?;
        // The document first: a crash between the two leaves a version older than its document, which the next
        // sync pulls and pushes again, harmlessly
        replace(&document_path, document)?;
        replace(&version_path, &version.to_bytes())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use loro::LoroDoc;

    use super::*;
    use crate::clock::FakeClock;

    fn folder() -> PathBuf {
        std::env::temp_dir().join(format!("sidedb-folder-{}", ItemId::generate()))
    }

    fn version(peer: u64, edits: u32) -> Version {
        let doc = LoroDoc::new();
        doc.set_peer_id(peer).unwrap();
        for n in 0..edits {
            doc.get_map("m").insert("k", n).unwrap();
            doc.commit();
        }
        Version(doc.oplog_vv())
    }

    #[test]
    fn a_folder_that_doesnt_exist_lists_nothing() {
        assert!(FolderTransport::new(folder()).list().unwrap().is_empty());
    }

    #[test]
    fn a_folder_it_cant_read_fails_the_list() {
        // Where the items' folder goes, a file
        let root = folder();
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("items"), b"").unwrap();
        assert!(matches!(
            FolderTransport::new(&root).list(),
            Err(TransportError::Io(_))
        ));
        fs::remove_dir_all(&root).unwrap();
        // Where an item's version goes, a folder
        let root = folder();
        let transport = FolderTransport::new(&root);
        fs::create_dir_all(transport.item_path(ItemId::generate(), "version")).unwrap();
        assert!(matches!(
            FolderTransport::new(&root).list(),
            Err(TransportError::Io(_))
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_folder_keeps_no_record_of_replicas_and_names_no_trim_floor_nor_commit() {
        let mut transport = FolderTransport::new(folder());
        let record = crate::ReplicaRecord {
            replica: crate::ReplicaId::generate(),
            time: 1,
            merged_all: true,
            forget_before: 0,
        };
        assert_eq!(transport.finish(&record).unwrap(), []);
        assert_eq!(transport.trim_floor(ItemId::generate(), 0).unwrap(), None);
        assert_eq!(transport.last_commit(), None);
    }

    #[test]
    fn a_version_shows_the_changes_it_holds() {
        let shown = format!("{:?}", version(7, 2));
        assert!(shown.starts_with("Version("), "{shown}");
        assert!(shown.contains('7'), "{shown}");
    }

    #[test]
    fn a_stored_document_is_listed_and_fetched() {
        let root = folder();
        let mut transport = FolderTransport::new(&root);
        let (a, b) = (ItemId::generate(), ItemId::generate());
        transport.store(b, b"bee", &version(1, 2), None).unwrap();
        transport.store(a, b"ay", &version(1, 1), None).unwrap();
        let listed = transport.list().unwrap();
        assert_eq!(listed.iter().map(|i| i.id).collect::<Vec<_>>(), [a, b]);
        assert_eq!(listed[1].version, version(1, 2));
        assert_eq!(transport.fetch(b).unwrap(), b"bee");
        let name = b.to_string();
        assert!(
            root.join("items")
                .join(&name[name.len() - 2..])
                .join(format!("{name}.loro"))
                .exists()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_store_replaces_only_the_version_it_expects() {
        let root = folder();
        let mut transport = FolderTransport::new(&root);
        let id = ItemId::generate();
        let (first, second) = (version(1, 1), version(1, 2));
        transport.store(id, b"one", &first, None).unwrap();
        assert!(matches!(
            transport.store(id, b"x", &second, None),
            Err(TransportError::Conflict)
        ));
        assert!(matches!(
            transport.store(id, b"x", &second, Some(&version(2, 1))),
            Err(TransportError::Conflict)
        ));
        transport.store(id, b"two", &second, Some(&first)).unwrap();
        assert_eq!(transport.fetch(id).unwrap(), b"two");
        assert!(!root.join("lock").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn files_not_named_after_an_item_are_left_alone() {
        let root = folder();
        let mut transport = FolderTransport::new(&root);
        let id = ItemId::generate();
        transport.store(id, b"doc", &version(1, 1), None).unwrap();
        fs::write(root.join("items").join("README.version"), b"x").unwrap();
        fs::create_dir_all(root.join("items").join("zz")).unwrap();
        fs::write(root.join("items").join("zz").join("notes.version"), b"x").unwrap();
        fs::write(root.join("items").join("zz").join("notes.txt"), b"x").unwrap();
        assert_eq!(transport.list().unwrap().len(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_malformed_version_file_is_an_error() {
        let root = folder();
        let mut transport = FolderTransport::new(&root);
        let id = ItemId::generate();
        transport.store(id, b"doc", &version(1, 1), None).unwrap();
        fs::write(transport.item_path(id, "version"), b"\xff\xff\xff").unwrap();
        assert!(matches!(
            transport.list(),
            Err(TransportError::MalformedVersion)
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn fetching_an_item_it_lacks_is_an_error() {
        let mut transport = FolderTransport::new(folder());
        assert!(matches!(
            transport.fetch(ItemId::generate()),
            Err(TransportError::Io(_))
        ));
    }

    /// A folder holding another replica's lock, written at `written` on the fake clock's time line, and a transport
    /// whose clock reads `now`.
    fn locked_folder(
        written: Duration,
        now: Duration,
    ) -> (PathBuf, FolderTransport, Arc<FakeClock>) {
        let root = folder();
        fs::create_dir_all(&root).unwrap();
        let start = 1_000_000_000_000;
        let lock = fs::File::create(root.join("lock")).unwrap();
        lock.set_modified(std::time::UNIX_EPOCH + Duration::from_millis(start) + written)
            .unwrap();
        drop(lock);
        let clock = Arc::new(FakeClock::at_millis(start));
        clock.advance(now);
        let transport = FolderTransport::new(&root).with_clock(clock.clone());
        (root, transport, clock)
    }

    #[test]
    fn a_lock_left_by_a_crash_is_taken_at_once_when_stale() {
        let (root, mut transport, clock) = locked_folder(Duration::ZERO, STALE_LOCK * 2);
        let before = clock.now();
        transport
            .store(ItemId::generate(), b"doc", &version(1, 1), None)
            .unwrap();
        assert_eq!(clock.now(), before, "taken without waiting");
        assert!(!root.join("lock").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_fresh_lock_is_waited_for_and_taken_once_the_wait_passes_the_limit() {
        // Written just now, or ahead of this machine's clock: its age doesn't decide, the wait does
        for written in [Duration::ZERO, STALE_LOCK * 10] {
            let (root, mut transport, clock) = locked_folder(written, Duration::ZERO);
            let before = clock.now();
            transport
                .store(ItemId::generate(), b"doc", &version(1, 1), None)
                .unwrap();
            let waited = clock.now().duration_since(before).unwrap();
            assert!(waited > STALE_LOCK, "{written:?}: waited {waited:?}");
            assert!(
                waited <= STALE_LOCK + Duration::from_millis(5),
                "{written:?}: waited {waited:?}"
            );
            assert!(!root.join("lock").exists());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn a_lock_is_stale_past_its_age_or_the_wait_never_at_them() {
        let just = STALE_LOCK + Duration::from_millis(1);
        let cases = [
            (Some(Duration::ZERO), Duration::ZERO, false),
            (Some(STALE_LOCK), Duration::ZERO, false),
            (Some(just), Duration::ZERO, true),
            (Some(Duration::ZERO), STALE_LOCK, false),
            (Some(Duration::ZERO), just, true),
            (Some(STALE_LOCK), STALE_LOCK, false),
            (Some(just), just, true),
            // The file's time unknown, or ahead of this machine's clock: only the wait counts
            (None, Duration::ZERO, false),
            (None, STALE_LOCK, false),
            (None, just, true),
        ];
        for (age, waited, stale) in cases {
            assert_eq!(lock_is_stale(age, waited), stale, "{age:?}, {waited:?}");
        }
    }
}
