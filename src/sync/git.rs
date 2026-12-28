//! The git-ref transport (design §3.2): every item's document as a blob in one ref's tree, outside `refs/heads/`, so
//! the data travels with the repository without being in its working tree, and no branch rule or CI applies. A remote
//! that refuses such a ref gets a branch instead ([`places`], ADR-018).
//!
//! The tree: `items/<the ID's last two hex digits>/<id>.loro`, and `store.json`. A sync is:
//! - `list`: `git ls-remote` (the one remote query); a `git fetch` only when the ref moved; then `git ls-tree`. Each
//!   blob's version is read from its header once and cached by blob ID, so only changed blobs are read.
//! - `store`: buffered, checked against the listed tree.
//! - `finish`: the blobs and one commit on the fetched one written by one `git fast-import`, fed from memory (no
//!   temporary file, one pack); a `git push` that is never forced (rejected: [`TransportError::Conflict`], and the sync
//!   pulls again), then the tracking ref moved by compare-and-set.
//!
//! It runs the `git` command line: no library, and the user's own git configuration and credentials.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use loro::LoroDoc;

use super::{RemoteItem, ReplicaRecord, RevisionRefusal, Transport, TransportError, Version};
use crate::encoding::{LORO_VERSION, is_newer_loro};
use crate::{Author, ItemId, ReplicaId, SyncFailureKind};

/// The store's format in `store.json`.
const STORE_FORMAT: u64 = 1;
const ZERO_OID: &str = "0000000000000000000000000000000000000000";

/// The git command line, in one repository: every git command [`GitTransport`] runs goes through it, so its unit tests
/// put a scripted git in its place.
pub(crate) trait Git: std::fmt::Debug + Send {
    /// Runs `git <args>` with `input` on its stdin and `env` added to its environment, in the C locale; what it
    /// printed, and whether it succeeded. An error is git failing to start, or its pipes failing.
    fn run(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        env: &[(&str, &std::ffi::OsStr)],
    ) -> std::io::Result<GitOutput>;

    /// [`Git::run`], calling `heartbeat` every second or so until git ends.
    fn run_beating(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        heartbeat: &dyn Fn(),
    ) -> std::io::Result<GitOutput>;
}

/// One git, run by every transport a repository makes (ADR-006).
pub(crate) type GitHandle = std::sync::Arc<dyn Git + Sync>;

impl Git for GitHandle {
    fn run(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        env: &[(&str, &std::ffi::OsStr)],
    ) -> std::io::Result<GitOutput> {
        (**self).run(args, input, env)
    }

    fn run_beating(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        heartbeat: &dyn Fn(),
    ) -> std::io::Result<GitOutput> {
        (**self).run_beating(args, input, heartbeat)
    }
}

/// What a git command printed, and whether it exited with success.
#[derive(Debug, Clone, Default)]
pub(crate) struct GitOutput {
    pub(crate) success: bool,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

mod command_line;
mod places;
mod repository;

pub(crate) use places::database_ref;
use places::{Place, PlaceCommits, RemotePlaces, RemoteRef};
pub use repository::DatabaseRevision;
pub(crate) use repository::{GitRepository, PastState};

/// sidedb's own identity (design §3.2): every data commit's committer, the same on every machine, so a sync needs no
/// git user; and its author when the clone has no git user, which [`DatabaseRevision::author`] reads back as none.
pub(crate) const DATA_COMMIT_IDENTITY: (&str, &str) = ("sidedb", "sidedb@sidedb.invalid");

/// One database of a remote, through a clone: at a ref, or on a branch (ADR-018).
#[derive(Debug)]
pub struct GitTransport {
    git: Box<dyn Git>,
    remote: String,
    places: RemotePlaces,
    chosen_place: Option<Place>,
    git_dir: PathBuf,
    /// Its commits' author, when its database gave one (ADR-006): over what the clone's configuration says.
    author: Option<Author>,
    message: String,
    /// Blob ID → the version its document's header names.
    versions: HashMap<String, Version>,
    versions_changed: bool,
    /// The tree as the last `list` saw it: where the remote keeps it, the tracking commit, and each item's blob and
    /// version.
    listed_place: Place,
    listed_commit: Option<String>,
    /// The remote's commit as this transport last knew it: listed, or pushed.
    remote_commit: Option<String>,
    listed: BTreeMap<ItemId, (String, Version)>,
    /// Blobs read while listing, kept for the `fetch` that follows.
    read: HashMap<String, Vec<u8>>,
    pending: Vec<(ItemId, Vec<u8>)>,
    /// The `store.json` blob last found to be one this sidedb reads and writes.
    checked_store_json: Option<String>,
    /// The later Loro version that wrote the remote store, when one did: it's pulled from, never pushed to.
    newer_loro: Option<String>,
    /// The listed tree's record of replicas (design §4.2): each one's last merged commit and when; and the blob it
    /// was read from.
    replicas: BTreeMap<ReplicaId, ReplicaLine>,
    replicas_blob: Option<String>,
    stray_tree: Option<StrayTree>,
}

/// What a ref holds that the branch the database moved to doesn't: a clone that knows only the ref wrote it there.
#[derive(Debug)]
struct StrayTree {
    commit: String,
    items: BTreeMap<ItemId, (String, Version)>,
    replicas: BTreeMap<ReplicaId, ReplicaLine>,
    newer_loro: Option<String>,
}

/// One replica in the ref's `replicas` file: the commit it last merged whole, and when it said so.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ReplicaLine {
    commit: String,
    time: i64,
}

impl GitTransport {
    /// The ref `data_ref` of `remote` (a remote's name or URL), running its commands through `git`.
    pub(crate) fn with_git(
        git: Box<dyn Git>,
        remote: String,
        data_ref: String,
    ) -> Result<Self, TransportError> {
        let invalid = |why: &str| TransportError::Git {
            command: "check-ref-format".into(),
            stderr: format!("{data_ref}: {why}"),
        };
        if !data_ref.starts_with("refs/")
            || data_ref.starts_with("refs/heads/")
            || data_ref.starts_with("refs/tags/")
        {
            return Err(invalid(
                "a data ref is under refs/, outside refs/heads/ and refs/tags/",
            ));
        }
        checked(&*git, &["check-ref-format", &data_ref], None, &[])?;
        let git_dir = PathBuf::from(text(&checked(
            &*git,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            None,
            &[],
        )?));
        let mut transport = Self {
            git,
            places: RemotePlaces::on(&remote, data_ref),
            remote,
            chosen_place: None,
            git_dir,
            author: None,
            message: "sidedb sync".into(),
            versions: HashMap::new(),
            versions_changed: false,
            listed_place: Place::Ref,
            listed_commit: None,
            remote_commit: None,
            listed: BTreeMap::new(),
            read: HashMap::new(),
            pending: Vec::new(),
            checked_store_json: None,
            newer_loro: None,
            replicas: BTreeMap::new(),
            replicas_blob: None,
            stray_tree: None,
        };
        transport.load_versions();
        Ok(transport)
    }

    /// Making the branch from the start for [`Place::Branch`], and never for [`Place::Ref`]; without either, only when
    /// the remote refuses the ref.
    fn choosing(mut self, place: Option<Place>) -> Self {
        self.chosen_place = place;
        self
    }

    /// Its commits authored by `author`, as its database's writes are.
    pub(crate) fn authored_by(mut self, author: Author) -> Self {
        self.author = Some(author);
        self
    }

    /// Its commits' message: the application's, never item text (design §3.2).
    #[must_use]
    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = message.into();
        self
    }

    fn git(&self, args: &[&str]) -> Result<GitOutput, TransportError> {
        checked(&*self.git, args, None, &[])
    }

    /// Runs a git that may take long: one that reaches the remote, or reads or writes many objects.
    fn long_git(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        heartbeat: &dyn Fn(),
    ) -> Result<GitOutput, TransportError> {
        succeeded(args, self.git.run_beating(args, input, heartbeat)?)
    }

    /// Reads every blob of a listed tree it hasn't read yet, in one `cat-file` (SDB-46): `store.json` and the replicas
    /// file when they changed (one git lacks reads as empty), and the items whose versions aren't known. An item's blob
    /// git lacks fails the list: the tree names it, so the clone is damaged.
    fn read_tree_blobs(
        &mut self,
        items: &[(ItemId, String)],
        store_json: Option<String>,
        replicas: Option<String>,
        heartbeat: &dyn Fn(),
    ) -> Result<(), TransportError> {
        let store_json_unread = store_json
            .clone()
            .filter(|oid| self.checked_store_json.as_ref() != Some(oid));
        let replicas_changed = replicas != self.replicas_blob;
        let unknown: Vec<&str> = items
            .iter()
            .map(|(_, oid)| oid.as_str())
            .filter(|oid| !self.versions.contains_key(*oid))
            .collect();
        let wanted: Vec<&str> = store_json_unread
            .iter()
            .chain(replicas.iter().filter(|_| replicas_changed))
            .map(String::as_str)
            .chain(unknown.iter().copied())
            .collect();
        let mut found: HashMap<String, Vec<u8>> = cat_blobs(&*self.git, &wanted, heartbeat)?
            .into_iter()
            .collect();
        let bytes_of = |oid: &str| found.get(oid).cloned().unwrap_or_default();
        match store_json {
            Some(oid) if store_json_unread.is_some() => {
                self.newer_loro = check_store_json(&bytes_of(&oid))?;
                self.checked_store_json = Some(oid);
            }
            Some(_) => {}
            None => {
                self.newer_loro = None;
                self.checked_store_json = None;
            }
        }
        if replicas_changed {
            self.replicas = replicas
                .as_deref()
                .map(|oid| parse_replicas(&bytes_of(oid)))
                .unwrap_or_default();
            self.replicas_blob = replicas;
        }
        self.keep_versions(&unknown, &mut found)
    }

    /// Keeps the version of each of the items' blobs `oids`, and its bytes for the fetch that follows.
    fn keep_versions(
        &mut self,
        oids: &[&str],
        found: &mut HashMap<String, Vec<u8>>,
    ) -> Result<(), TransportError> {
        for oid in oids {
            // The same blob may be several items'
            if self.versions.contains_key(*oid) {
                continue;
            }
            let Some(bytes) = found.remove(*oid) else {
                return Err(TransportError::Git {
                    command: "cat-file".into(),
                    stderr: format!("{oid} missing"),
                });
            };
            self.versions
                .insert((*oid).to_owned(), version_of_blob(&bytes));
            self.versions_changed = true;
            self.read.insert((*oid).to_owned(), bytes);
        }
        Ok(())
    }

    fn items_of(&self, blobs: Vec<(ItemId, String)>) -> BTreeMap<ItemId, (String, Version)> {
        let with_version = |(id, oid): (ItemId, String)| {
            let version = self.versions[&oid].clone();
            (id, (oid, version))
        };
        blobs.into_iter().map(with_version).collect()
    }

    fn read_stray_tree(
        &mut self,
        commit: String,
        heartbeat: &dyn Fn(),
    ) -> Result<StrayTree, TransportError> {
        let TreeListing {
            items,
            store_json,
            replicas,
        } = self.tree_of(&commit)?;
        let unknown: Vec<&str> = items
            .iter()
            .map(|(_, oid)| oid.as_str())
            .filter(|oid| !self.versions.contains_key(*oid))
            .collect();
        let files = store_json.iter().chain(&replicas).map(String::as_str);
        let wanted: Vec<&str> = files.chain(unknown.iter().copied()).collect();
        let mut found: HashMap<String, Vec<u8>> = cat_blobs(&*self.git, &wanted, heartbeat)?
            .into_iter()
            .collect();
        let bytes_of = |oid: Option<String>| {
            let bytes = oid.and_then(|oid| found.get(&oid).cloned());
            bytes.unwrap_or_default()
        };
        let newer_loro = check_store_json(&bytes_of(store_json))?;
        let replicas = parse_replicas(&bytes_of(replicas));
        self.keep_versions(&unknown, &mut found)?;
        Ok(StrayTree {
            commit,
            items: self.items_of(items),
            replicas,
            newer_loro,
        })
    }

    fn tree_of(&self, commit: &str) -> Result<TreeListing, TransportError> {
        let tree = self.git(&[
            "ls-tree",
            "-r",
            "-z",
            commit,
            "--",
            "items",
            "store.json",
            "replicas",
        ])?;
        Ok(TreeListing::parse(&tree.stdout))
    }

    /// The document whose blob is `oid`.
    fn document(&mut self, oid: &str) -> Result<Vec<u8>, TransportError> {
        if let Some(bytes) = self.read.remove(oid) {
            return Ok(bytes);
        }
        Ok(self.git(&["cat-file", "blob", oid])?.stdout)
    }

    /// The replicas both places record, each as it was recorded last.
    fn recorded_replicas(&self) -> BTreeMap<ReplicaId, ReplicaLine> {
        let mut recorded = self.replicas.clone();
        for (id, line) in self.stray_tree.iter().flat_map(|stray| &stray.replicas) {
            if recorded.get(id).is_none_or(|known| known.time < line.time) {
                recorded.insert(*id, line.clone());
            }
        }
        recorded
    }

    fn cache_path(&self) -> PathBuf {
        let tracking = &self.places.at(Place::Ref).tracking;
        let hash = fnv1a(tracking.as_bytes());
        self.git_dir
            .join("sidedb")
            .join(format!("versions-{hash:016x}"))
    }

    /// The cache of blob versions: a line per blob, its ID and its version in hex. A line that doesn't parse is
    /// skipped: the blob is read again.
    fn load_versions(&mut self) {
        let Ok(cache) = std::fs::read_to_string(self.cache_path()) else {
            return;
        };
        for line in cache.lines() {
            if let Some((oid, hex)) = line.split_once(' ')
                && let Some(bytes) = from_hex(hex)
                && let Ok(version) = Version::from_bytes(&bytes)
            {
                self.versions.insert(oid.to_owned(), version);
            }
        }
    }

    fn save_versions(&mut self) -> Result<(), TransportError> {
        if !self.versions_changed {
            return Ok(());
        }
        // Only the blobs the tree still has: the cache doesn't grow past it
        let live = self.live_blobs();
        let mut cache = String::new();
        for (oid, version) in &self.versions {
            if live.contains(oid) {
                let _ = writeln!(cache, "{oid} {}", to_hex(&version.to_bytes()));
            }
        }
        let path = self.cache_path();
        std::fs::create_dir_all(self.git_dir.join("sidedb"))?;
        let temporary = path.with_file_name(unique("versions"));
        std::fs::write(&temporary, cache)?;
        std::fs::rename(&temporary, &path)?;
        self.versions_changed = false;
        Ok(())
    }

    /// The items' blobs in the trees last listed.
    fn live_blobs(&self) -> std::collections::HashSet<String> {
        let strays = self.stray_tree.iter().flat_map(|stray| &stray.items);
        let items = self.listed.iter().chain(strays);
        items.map(|(_, (oid, _))| oid.clone()).collect()
    }

    /// The remote's commit at each place, from the one remote query.
    fn remote_commits(&self, heartbeat: &dyn Fn()) -> Result<PlaceCommits, TransportError> {
        let [data_ref, branch] =
            [Place::Ref, Place::Branch].map(|place| &self.places.at(place).name);
        let query = ["ls-remote", "--", &self.remote, data_ref, branch];
        let output = self.long_git(&query, None, heartbeat)?;
        Ok(self.places.on_the_remote(&text(&output)))
    }

    /// Brings the clone's own refs in line with the remote's: a fetch only when one moved.
    fn follow(&self, remote: &PlaceCommits, heartbeat: &dyn Fn()) -> Result<(), TransportError> {
        let [data_ref, branch] = [Place::Ref, Place::Branch].map(|place| self.places.at(place));
        let kept = self.git(&[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "--",
            &data_ref.tracking,
            &branch.tracking,
        ])?;
        let kept = self.places.in_the_clone(&text(&kept));
        let mut moved = Vec::new();
        for place in [Place::Ref, Place::Branch] {
            let RemoteRef { name, tracking } = self.places.at(place);
            match (remote.at(place), kept.at(place)) {
                // The remote ref was deleted (design §5): the next push makes it again
                (None, Some(_)) => drop(self.git(&["update-ref", "-d", tracking])?),
                // Forced into the tracking ref: a rewritten remote ref is merged like any other
                (Some(theirs), ours) if ours != Some(theirs) => {
                    moved.push(format!("+{name}:{tracking}"));
                }
                _ => {}
            }
        }
        if !moved.is_empty() {
            let fetch = [
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--",
                &self.remote,
            ];
            let moved = moved.iter().map(String::as_str);
            let fetch: Vec<&str> = fetch.into_iter().chain(moved).collect();
            self.long_git(&fetch, None, heartbeat)?;
        }
        Ok(())
    }

    /// Refuses a branch of the database's name that holds none: someone else's, whose tree sidedb never writes over.
    fn check_branch(&self, tree: &TreeListing) -> Result<(), TransportError> {
        if self.listed_place == Place::Branch && tree.store_json.is_none() {
            return Err(TransportError::Revision {
                rev: self.places.at(Place::Branch).name.clone(),
                reason: RevisionRefusal::NoStore,
            });
        }
        Ok(())
    }
}

impl Transport for GitTransport {
    fn list(&mut self) -> Result<Vec<RemoteItem>, TransportError> {
        self.list_beating(&|| {})
    }

    fn list_beating(&mut self, heartbeat: &dyn Fn()) -> Result<Vec<RemoteItem>, TransportError> {
        self.pending.clear();
        let remote = self.remote_commits(heartbeat)?;
        self.follow(&remote, heartbeat)?;
        self.listed_place = remote.kept();
        self.listed_commit = remote.at(self.listed_place).cloned();
        self.remote_commit.clone_from(&self.listed_commit);
        self.listed.clear();
        self.stray_tree = None;
        let Some(commit) = self.listed_commit.clone() else {
            self.replicas.clear();
            self.replicas_blob = None;
            return Ok(Vec::new());
        };

        let tree = self.tree_of(&commit)?;
        self.check_branch(&tree)?;
        let TreeListing {
            items: blobs,
            store_json,
            replicas,
        } = tree;
        self.read_tree_blobs(&blobs, store_json, replicas, heartbeat)?;
        self.listed = self.items_of(blobs);
        let left_at_the_ref = remote
            .at(Place::Ref)
            .filter(|_| self.listed_place == Place::Branch);
        if let Some(stray) = left_at_the_ref {
            let holds_it = ["merge-base", "--is-ancestor", stray, &commit];
            if self.git(&holds_it).is_err() {
                self.stray_tree = Some(self.read_stray_tree(stray.clone(), heartbeat)?);
            }
        }
        // Blobs read before and still in a tree stay for a fetch; the rest go
        let live = self.live_blobs();
        self.read.retain(|oid, _| live.contains(oid));
        self.save_versions()?;
        Ok(remote_items(&self.listed))
    }

    fn fetch(&mut self, id: ItemId) -> Result<Vec<u8>, TransportError> {
        let listed = self.listed.get(&id).map(|(oid, _)| oid.clone());
        self.document(&listed.ok_or_else(|| not_listed(id))?)
    }

    fn strays(&self) -> Vec<RemoteItem> {
        let stray = self.stray_tree.as_ref();
        stray.map_or_else(Vec::new, |stray| remote_items(&stray.items))
    }

    fn fetch_stray(&mut self, id: ItemId) -> Result<Vec<u8>, TransportError> {
        let stray = self.stray_tree.as_ref();
        let listed = stray.and_then(|stray| stray.items.get(&id));
        let oid = listed.map(|(oid, _)| oid.clone());
        self.document(&oid.ok_or_else(|| not_listed(id))?)
    }

    fn store(
        &mut self,
        id: ItemId,
        document: &[u8],
        _version: &Version,
        expected: Option<&Version>,
    ) -> Result<(), TransportError> {
        if self.listed.get(&id).map(|(_, v)| v) != expected {
            return Err(TransportError::Conflict);
        }
        self.pending.push((id, document.to_vec()));
        Ok(())
    }

    /// Commits the stored documents, and the replica's record: the commit it listed, when it merged all of it. A
    /// replica not yet recorded is recorded by a commit of its own, its first sync's; otherwise a sync with nothing to
    /// push writes nothing, and the record stays where it was, which holds trims back no further than it should. A
    /// commit only to record a replica that fails (no push rights, or another push won) is let go: the next sync
    /// tries again, and a replica that can't push has no changes to lose.
    ///
    /// Strays it merged whole are recorded too, by a commit that has theirs as a second parent: no replica reads them
    /// again.
    fn finish(&mut self, record: &ReplicaRecord) -> Result<Vec<ReplicaId>, TransportError> {
        self.finish_beating(record, &|| {})
    }

    fn finish_beating(
        &mut self,
        record: &ReplicaRecord,
        heartbeat: &dyn Fn(),
    ) -> Result<Vec<ReplicaId>, TransportError> {
        let mut replicas = self.recorded_replicas();
        let dropped: Vec<ReplicaId> = replicas
            .iter()
            .filter(|(id, line)| line.time < record.forget_before && **id != record.replica)
            .map(|(id, _)| *id)
            .collect();
        for id in &dropped {
            replicas.remove(id);
        }
        let first_record = !replicas.contains_key(&record.replica);
        if record.merged_all {
            // On an empty remote, the zero ID: no commit it holds yet, so no floor until its next push
            let commit = self
                .listed_commit
                .clone()
                .unwrap_or_else(|| ZERO_OID.to_owned());
            replicas.insert(
                record.replica,
                ReplicaLine {
                    commit,
                    time: record.time,
                },
            );
        }
        let record_only = self.pending.is_empty();
        let stray = self.stray_tree.as_ref();
        let merged = stray
            .filter(|_| record.merged_all)
            .map(|stray| stray.commit.clone());
        let strays_loro = stray.and_then(|stray| stray.newer_loro.as_ref());
        if let Some(found) = self.newer_loro.as_ref().or(strays_loro) {
            // Read, never written (design §4.3): not even a replica's record
            if record_only {
                return Ok(Vec::new());
            }
            let found = found.clone();
            self.pending.clear();
            return Err(TransportError::NewerDocumentFormat {
                found,
                supported: LORO_VERSION.to_owned(),
            });
        }
        let records_itself = first_record && replicas.contains_key(&record.replica);
        if record_only && !records_itself && merged.is_none() {
            return Ok(Vec::new());
        }
        let push = PendingPush {
            documents: std::mem::take(&mut self.pending),
            replicas,
            merged,
        };
        match self.commit_and_push(&push, heartbeat) {
            Ok(()) => Ok(dropped),
            Err(_) if record_only => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    fn last_revision(&self) -> Option<String> {
        self.remote_commit.clone()
    }

    fn trim_floor(
        &mut self,
        id: ItemId,
        forget_before: i64,
    ) -> Result<Option<Version>, TransportError> {
        let Some((_, listed)) = self.listed.get(&id) else {
            return Ok(None);
        };
        let mut floor = listed.0.clone();
        let path = path_of_item(id);
        let commits: Vec<String> = self
            .recorded_replicas()
            .values()
            .filter(|line| line.time >= forget_before)
            .map(|line| line.commit.clone())
            .collect();
        for commit in commits {
            // A commit this clone lacks, or one without the item: what that replica holds of it can't be told
            let Ok(found) = self.git(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{commit}:{path}"),
            ]) else {
                return Ok(None);
            };
            let oid = text(&found);
            if !self.versions.contains_key(&oid) {
                let bytes = self.git(&["cat-file", "blob", &oid])?.stdout;
                self.versions.insert(oid.clone(), version_of_blob(&bytes));
            }
            floor = lowest(&floor, &self.versions[&oid].0);
        }
        Ok((!floor.is_empty()).then_some(Version(floor)))
    }
}

fn remote_items(listed: &BTreeMap<ItemId, (String, Version)>) -> Vec<RemoteItem> {
    let items = listed.iter().map(|(id, (_, version))| RemoteItem {
        id: *id,
        version: version.clone(),
    });
    items.collect()
}

fn not_listed(id: ItemId) -> TransportError {
    TransportError::Git {
        command: "fetch".into(),
        stderr: format!("no item {id} in the listed tree"),
    }
}

/// What a sync's commit adds to the listed one.
struct PendingPush {
    documents: Vec<(ItemId, Vec<u8>)>,
    replicas: BTreeMap<ReplicaId, ReplicaLine>,
    /// The commit of the strays it took in.
    merged: Option<String>,
}

/// The blobs of a data commit's tree that sidedb reads, from `git ls-tree -r -z`; any other entry is left alone.
struct TreeListing {
    items: Vec<(ItemId, String)>,
    store_json: Option<String>,
    replicas: Option<String>,
}

impl TreeListing {
    fn parse(stdout: &[u8]) -> Self {
        let mut listing = Self {
            items: Vec::new(),
            store_json: None,
            replicas: None,
        };
        for entry in stdout.split(|b| *b == 0) {
            let Ok(entry) = std::str::from_utf8(entry) else {
                continue;
            };
            let Some((meta, path)) = entry.split_once('\t') else {
                continue;
            };
            let mut meta = meta.split(' ');
            let (Some(_mode), Some("blob"), Some(oid)) = (meta.next(), meta.next(), meta.next())
            else {
                continue;
            };
            if path == "store.json" {
                listing.store_json = Some(oid.to_owned());
            } else if path == "replicas" {
                listing.replicas = Some(oid.to_owned());
            } else if let Some(id) = item_of_path(path) {
                listing.items.push((id, oid.to_owned()));
            }
        }
        listing
    }
}

/// The version both hold: each peer's lower counter.
fn lowest(a: &loro::VersionVector, b: &loro::VersionVector) -> loro::VersionVector {
    let mut low = loro::VersionVector::new();
    for (peer, counter) in a.iter() {
        let both = b.get(peer).copied().unwrap_or(0).min(*counter);
        if both > 0 {
            low.insert(*peer, both);
        }
    }
    low
}

/// Whether a failed `git push` lost to another replica's push, so the sync pulls again and retries: what git says
/// when the ref moved before the push started (`[rejected]`, client side) and when it moved during the push, at the
/// server (`incorrect old value provided`, `cannot lock ref`: two pushes racing). Anything else, such as a hook's
/// refusal, fails the sync: also a branch whose name leaves no room for the ref, which no other try can lock either.
fn push_lost_a_race(said: &str) -> bool {
    if said.contains("exists; cannot create") {
        return false;
    }
    [
        "[rejected]",
        "non-fast-forward",
        "fetch first",
        "(incorrect old value provided)",
        "cannot lock ref",
    ]
    .iter()
    .any(|sign| said.contains(sign))
}

/// The commands that reach the remote.
const NETWORK_COMMANDS: [&str; 3] = ["fetch", "push", "ls-remote"];

/// How long a sync shows it is alive while a git that nothing stops when its connection goes silent reaches the remote
/// (ADR-015).
const UNLIMITED_GIT: Duration = Duration::from_mins(10);

/// Who sets what a command that reaches the remote runs with: sidedb, but for what the user set (ADR-015, design §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NetworkSettings {
    users_ssh: bool,
    users_http_limit: bool,
}

impl NetworkSettings {
    /// `ssh_in_environment`: whether `GIT_SSH_COMMAND` or `GIT_SSH` names an ssh command.
    fn beside(config: &GitConfig, ssh_in_environment: bool) -> Self {
        let sets = |key: &str| config.get(key).is_some_and(|value| !value.is_empty());
        Self {
            users_ssh: ssh_in_environment || sets("core.sshcommand"),
            users_http_limit: sets("http.lowspeedlimit") || sets("http.lowspeedtime"),
        }
    }

    /// The options git is given before its command: over HTTP, it gives up on a connection that carried nothing for a
    /// minute. A server at work sends a sign of life every few seconds.
    fn git_options(self) -> &'static [&'static str] {
        if self.users_http_limit {
            &[]
        } else {
            &["-c", "http.lowSpeedLimit=1", "-c", "http.lowSpeedTime=60"]
        }
    }

    /// ssh as sidedb has git run it, unless the user names their own: never asking for a host key or a passphrase, and
    /// giving up on a server that doesn't answer for a minute.
    fn ssh_command(self) -> Option<&'static str> {
        (!self.users_ssh).then_some(
            "ssh -o BatchMode=yes -o ConnectTimeout=60 -o ServerAliveInterval=15 -o ServerAliveCountMax=4",
        )
    }

    /// Whether a command that has run for `elapsed` still counts as alive.
    fn vouches_for(self, elapsed: Duration) -> bool {
        !self.users_ssh || elapsed < UNLIMITED_GIT
    }
}

/// What git prints for whatever ref a server declines, in the server's words after it.
const REF_REFUSED: &str = "[remote rejected]";

/// What git and ssh say when the remote answered and declined: its own refusal of a ref, HTTP's of a request, and a
/// login that failed or that git would have to ask the user for.
const REFUSAL_SIGNS: [&str; 9] = [
    REF_REFUSED,
    "returned error: 401",
    "returned error: 403",
    "returned error: 413",
    "Authentication failed",
    "terminal prompts disabled",
    "Permission denied (",
    "ERROR: Permission to ",
    "access denied or repository not exported",
];

/// What git, curl and ssh say when nothing answered, or no repository is there.
const UNREACHABLE_SIGNS: [&str; 19] = [
    "Could not resolve host",
    "Could not resolve proxy",
    "unable to look up",
    "Failed to connect to",
    "Couldn't connect to server",
    "unable to connect to",
    "Connection refused",
    "Connection reset",
    "Connection closed by",
    "Connection timed out",
    "Operation timed out",
    "Operation too slow",
    "Timeout, server",
    "Network is unreachable",
    "No route to host",
    "does not appear to be a git repository",
    "Repository not found",
    "returned error: 404",
    "' not found",
];

/// What kind of failure `git <command>` ended in, by what it printed: git has one exit code for all of them, and prints
/// in one language (`LC_ALL=C`). A refusal's text may be the remote's own and say anything, so its signs count first.
pub(super) fn failure_kind(command: &str, said: &str) -> SyncFailureKind {
    let says = |signs: &[&str]| signs.iter().any(|sign| said.contains(sign));
    if !NETWORK_COMMANDS.contains(&command) {
        SyncFailureKind::Other
    } else if says(&REFUSAL_SIGNS) {
        SyncFailureKind::Refused
    } else if says(&UNREACHABLE_SIGNS) {
        SyncFailureKind::Unreachable
    } else {
        SyncFailureKind::Other
    }
}

/// The `replicas` file: a line per replica, `<replica ID> <commit> <time>`. It's read from the remote, so a line that
/// doesn't parse is left out, as is a commit that isn't a hex object ID.
fn parse_replicas(bytes: &[u8]) -> BTreeMap<ReplicaId, ReplicaLine> {
    let mut replicas = BTreeMap::new();
    for line in String::from_utf8_lossy(bytes).lines() {
        let mut parts = line.split(' ');
        let (Some(id), Some(commit), Some(time), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let commit_is_oid =
            matches!(commit.len(), 40 | 64) && commit.bytes().all(|b| b.is_ascii_hexdigit());
        if let (Ok(id), true, Ok(time)) = (id.parse(), commit_is_oid, time.parse()) {
            replicas.insert(
                id,
                ReplicaLine {
                    commit: commit.to_ascii_lowercase(),
                    time,
                },
            );
        }
    }
    replicas
}

fn format_replicas(replicas: &BTreeMap<ReplicaId, ReplicaLine>) -> String {
    let mut file = String::new();
    for (id, line) in replicas {
        let _ = writeln!(file, "{id} {} {}", line.commit, line.time);
    }
    file
}

impl GitTransport {
    /// Pushes to where the database is kept; to its branch too, making it, when the remote refuses the ref (ADR-018).
    /// Refused there as well, it fails with what the remote said of the ref.
    fn commit_and_push(
        &mut self,
        push: &PendingPush,
        heartbeat: &dyn Fn(),
    ) -> Result<(), TransportError> {
        let place = match self.chosen_place {
            Some(Place::Branch) => Place::Branch,
            _ => self.listed_place,
        };
        let refused = match self.commit_and_push_to(place, push, heartbeat) {
            Err(TransportError::Git { command, stderr })
                if command == "push" && stderr.contains(REF_REFUSED) =>
            {
                TransportError::Git { command, stderr }
            }
            done => return done,
        };
        // A replica's own record isn't worth a branch
        let may_make_the_branch =
            place == Place::Ref && self.chosen_place.is_none() && !push.documents.is_empty();
        if !may_make_the_branch {
            return Err(refused);
        }
        match self.commit_and_push_to(Place::Branch, push, heartbeat) {
            // Another replica made it first
            Err(TransportError::Conflict) => Err(TransportError::Conflict),
            Err(_) => Err(refused),
            Ok(()) => Ok(()),
        }
    }

    /// Writes the push's commit through one `git fast-import` (SDB-42): its blobs fed from memory, byte for byte (no
    /// filter or line-ending conversion applies), into one pack (or loose objects, below git's `fastimport.unpackLimit`),
    /// the commit's tree the listed one with the stored items replaced; then pushes it. fast-import puts a commit on a
    /// ref: one of its own, deleted at once, so nothing but the push and the tracking ref names the commit.
    fn commit_and_push_to(
        &mut self,
        place: Place,
        push: &PendingPush,
        heartbeat: &dyn Fn(),
    ) -> Result<(), TransportError> {
        let (commit, blobs) = self.write_commit(place, push, heartbeat)?;
        let RemoteRef { name, tracking } = self.places.at(place);
        // `--no-verify`: the clone's own hooks are for its branches; sidedb's data ref is internal to it
        let pushed = self.git.run_beating(
            &[
                "push",
                "--porcelain",
                "--no-verify",
                "--",
                &self.remote,
                &format!("{commit}:{name}"),
            ],
            None,
            heartbeat,
        )?;
        if !pushed.success {
            let said = format!(
                "{}{}",
                String::from_utf8_lossy(&pushed.stdout),
                String::from_utf8_lossy(&pushed.stderr)
            );
            if push_lost_a_race(&said) {
                return Err(TransportError::Conflict);
            }
            return Err(TransportError::Git {
                command: "push".into(),
                stderr: said.trim().to_owned(),
            });
        }
        // The tracking ref follows by compare-and-set: another sync in this clone that moved it wins, and the next
        // list fetches again
        let listed_here = self
            .listed_commit
            .as_deref()
            .filter(|_| place == self.listed_place);
        let old = listed_here.unwrap_or(ZERO_OID);
        let _ = self.git(&["update-ref", tracking, &commit, old]);
        self.remote_commit = Some(commit);
        // What it pushed, as the tree now holds it, its versions read from the documents here and kept for the next
        // transport on the clone (SDB-46): a blob's ID is its bytes' hash, so the version kept for it is that of the
        // very bytes written, and the next list doesn't read them back. A cache that can't be written costs only that
        // read; the push stands
        for ((id, document), oid) in push.documents.iter().zip(blobs) {
            let version = version_of_blob(document);
            self.versions.insert(oid.clone(), version.clone());
            self.listed.insert(*id, (oid, version));
            self.versions_changed = true;
        }
        let _ = self.save_versions();
        Ok(())
    }

    /// The commit's ID, and those of the documents' blobs.
    fn write_commit(
        &self,
        place: Place,
        push: &PendingPush,
        heartbeat: &dyn Fn(),
    ) -> Result<(String, Vec<String>), TransportError> {
        // Committed by sidedb, so a sync needs no git user; authored by the clone's git user when it has one, as its
        // writes to items are (as much of it as the database's author mode records), and by sidedb otherwise
        let (sidedb, sidedb_email) = DATA_COMMIT_IDENTITY;
        let author = match &self.author {
            Some(author) => Some(author.clone()),
            None => clone_user(&GitConfig::read(&*self.git)?),
        };
        let author = match author {
            Some(author) => identity(&author.name, author.email.as_deref().unwrap_or_default()),
            None => identity(sidedb, sidedb_email),
        };
        let store_json =
            format!("{{\"format\":{STORE_FORMAT},\"fan_out\":2,\"loro\":\"{LORO_VERSION}\"}}\n");
        let push_ref = format!("refs/sidedb/push/{}", unique("push"));
        let stream = ImportStream {
            documents: &push.documents,
            files: &[
                ("store.json", store_json.as_bytes()),
                ("replicas", format_replicas(&push.replicas).as_bytes()),
            ],
            parent: self.listed_commit.as_deref(),
            merged: push.merged.as_deref(),
            push_ref: &push_ref,
            author: &author,
            committer: &identity(sidedb, sidedb_email),
            message: &place.message(&self.message),
        }
        .bytes();
        let imported = self.long_git(
            &["fast-import", "--quiet", "--done", "--date-format=now"],
            Some(&stream),
            heartbeat,
        )?;
        // A blob's ID per document, then the commit's
        let oids: Vec<String> = text(&imported).lines().map(str::to_owned).collect();
        let Some((commit, blobs)) = oids
            .split_last()
            .filter(|(_, blobs)| blobs.len() == push.documents.len())
        else {
            return Err(TransportError::Git {
                command: "fast-import".into(),
                stderr: format!(
                    "{} object IDs for {} objects",
                    oids.len(),
                    push.documents.len() + 1
                ),
            });
        };
        let _ = self.git(&["update-ref", "-d", &push_ref, commit]);
        Ok((commit.clone(), blobs.to_vec()))
    }
}

/// A push's commit as a `git fast-import` stream (SDB-42).
struct ImportStream<'a> {
    /// Each a blob, marked `:1` to `:n` in order, at its item's path.
    documents: &'a [(ItemId, Vec<u8>)],
    /// Files of the tree written inline: `store.json`, `replicas`.
    files: &'a [(&'a str, &'a [u8])],
    /// The listed commit, whose tree the commit's starts from; an empty tree without one.
    parent: Option<&'a str>,
    /// A second parent, whose tree isn't read.
    merged: Option<&'a str>,
    /// The ref fast-import puts the commit on.
    push_ref: &'a str,
    /// `Name <email>`, from [`identity`].
    author: &'a str,
    committer: &'a str,
    message: &'a str,
}

impl ImportStream<'_> {
    /// The stream: the blobs; the commit, marked `:n+1`, dated now; a `get-mark` for each mark in order, so git prints
    /// their IDs a line each; and `done`, so a stream cut short fails (`--done`). Every piece of data is framed by its
    /// length, so no byte of a document or the message is read as a command.
    fn bytes(&self) -> Vec<u8> {
        fn data(out: &mut Vec<u8>, bytes: &[u8]) {
            out.extend(format!("data {}\n", bytes.len()).bytes());
            out.extend(bytes);
            out.push(b'\n');
        }
        let mut out = Vec::new();
        for (n, (_, document)) in self.documents.iter().enumerate() {
            out.extend(format!("blob\nmark :{}\n", n + 1).bytes());
            data(&mut out, document);
        }
        let commit = self.documents.len() + 1;
        out.extend(
            format!(
                "commit {}\nmark :{commit}\nauthor {} now\ncommitter {} now\n",
                self.push_ref, self.author, self.committer
            )
            .bytes(),
        );
        // As `git commit-tree -m` writes it: a message ends its last line
        let mut message = self.message.to_owned();
        if !message.is_empty() && !message.ends_with('\n') {
            message.push('\n');
        }
        data(&mut out, message.as_bytes());
        if let Some(parent) = self.parent {
            out.extend(format!("from {parent}\n").bytes());
        }
        if let Some(merged) = self.merged {
            out.extend(format!("merge {merged}\n").bytes());
        }
        for (path, bytes) in self.files {
            out.extend(format!("M 100644 inline {path}\n").bytes());
            data(&mut out, bytes);
        }
        for (n, (id, _)) in self.documents.iter().enumerate() {
            out.extend(format!("M 100644 :{} {}\n", n + 1, path_of_item(*id)).bytes());
        }
        out.push(b'\n');
        for mark in 1..=commit {
            out.extend(format!("get-mark :{mark}\n").bytes());
        }
        out.extend(b"done\n");
        out
    }
}

/// A commit's `Name <email>` for fast-import, which takes it as written: the angle brackets and line breaks git leaves
/// out of an identity left out here too, and the name left out when none is left.
fn identity(name: &str, email: &str) -> String {
    let clean = |text: &str| -> String {
        text.chars()
            .filter(|c| !matches!(c, '<' | '>' | '\n' | '\r' | '\0'))
            .collect::<String>()
            .trim()
            .to_owned()
    };
    let name = clean(name);
    let email = clean(email);
    if name.is_empty() {
        format!("<{email}>")
    } else {
        format!("{name} <{email}>")
    }
}

/// The folder the store of the application named `name` is kept in, for the clone `git` runs in: in the clone's git
/// folder (shared by its worktrees), never committed and never in the working tree, under a hash of the name, so that
/// nothing there names what it holds (design §4.1).
pub(crate) fn store_folder(git: &dyn Git, name: &str) -> Result<PathBuf, TransportError> {
    let hash = fnv1a(format!("sidedb store\0{name}").as_bytes());
    Ok(stores_folder(git)?.join(format!("{hash:016x}")))
}

/// The clone's git configuration as git resolves it (the clone's, the user's, the system's, includes followed), read
/// whole by one `git config --list -z` (SDB-46): what a sync reads of it, in one process. Read anew for each sync and
/// never kept past it, so a changed setting is seen at the next.
#[derive(Debug, Default)]
pub(crate) struct GitConfig {
    /// Each entry in git's order, its key as git prints it: the section and the name in lower case, a subsection as
    /// written.
    entries: Vec<(String, String)>,
}

impl GitConfig {
    pub(crate) fn read(git: &dyn Git) -> Result<Self, TransportError> {
        let output = checked(git, &["config", "--list", "-z"], None, &[])?;
        Ok(Self::parse(&output.stdout))
    }

    /// `git config --list -z`'s output: entries ended by NUL, each its key, a newline and its value; a key with no
    /// value (a bare boolean) has no newline, and reads as empty.
    fn parse(stdout: &[u8]) -> Self {
        let entries = stdout
            .split(|b| *b == 0)
            .filter(|entry| !entry.is_empty())
            .map(|entry| {
                let entry = String::from_utf8_lossy(entry);
                match entry.split_once('\n') {
                    Some((key, value)) => (key.to_owned(), value.to_owned()),
                    None => (entry.into_owned(), String::new()),
                }
            })
            .collect();
        Self { entries }
    }

    /// The value of `key` (`section.name` or `section.subsection.name`, the section and the name in lower case), the
    /// last one set winning, as `git config --get` reads it.
    fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Whether the clone has a remote by this name: one with a setting of its own (`remote.<name>.*`), as `git remote`
    /// lists them.
    fn has_remote(&self, name: &str) -> bool {
        self.entries.iter().any(|(key, _)| {
            key.strip_prefix("remote.")
                .and_then(|rest| rest.rsplit_once('.'))
                .is_some_and(|(remote, _)| remote == name)
        })
    }
}

/// The remote the database `name` syncs with: `sidedb.<name>.remote` in git's configuration, `origin` without one.
fn database_remote(config: &GitConfig, name: &str) -> String {
    config
        .get(&format!("sidedb.{name}.remote"))
        .unwrap_or("origin")
        .to_owned()
}

/// The transport the database `name` syncs through: its ref on the remote the clone's configuration names
/// (`sidedb.<name>.remote`, `origin` without one); or that remote's name, when it is neither one of the clone's remotes
/// nor a URL or a path.
pub(crate) fn database_transport(
    git: Box<dyn Git>,
    config: &GitConfig,
    name: &str,
) -> Result<Result<GitTransport, String>, TransportError> {
    Ok(match synced_remote(config, name) {
        Ok(remote) => {
            let place = Place::chosen_in(config, name)?;
            Ok(GitTransport::with_git(git, remote, database_ref(name))?.choosing(place))
        }
        Err(remote) => Err(remote),
    })
}

/// The remote the database `name` syncs with, as [`database_transport`] picks it; `Err` with its name when the clone
/// has none such.
pub(crate) fn synced_remote(config: &GitConfig, name: &str) -> Result<String, String> {
    let remote = database_remote(config, name);
    if config.has_remote(&remote) || remote.contains(['/', ':', '\\']) {
        Ok(remote)
    } else {
        Err(remote)
    }
}

/// The clone's git user (SDB-39): `user.name` and `user.email`, as git's configuration gives them (the clone's, the
/// user's, the system's); `None` without a name, as git takes no author without one. How much of it a write records is
/// the database's author mode ([`Settings`](crate::Settings)).
pub(crate) fn clone_user(config: &GitConfig) -> Option<Author> {
    let user = config.get("user.name").filter(|user| !user.is_empty())?;
    Some(Author::new(user).email(config.get("user.email").unwrap_or_default()))
}

/// The databases the clone's `origin` shares, by name: at a ref or on a branch. None without an `origin`.
pub(crate) fn shared_databases(git: &dyn Git) -> Result<Vec<String>, TransportError> {
    if !GitConfig::read(git)?.has_remote("origin") {
        return Ok(Vec::new());
    }
    let [refs, branches] = places::EVERY_DATABASE;
    let query = ["ls-remote", "--refs", "--", "origin", refs, branches];
    let listing = text(&checked(git, &query, None, &[])?);
    Ok(places::database_names(&listing))
}

/// The folder of the clone's stores, each in a folder of its own.
pub(crate) fn stores_folder(git: &dyn Git) -> Result<PathBuf, TransportError> {
    let git_dir = text(&checked(
        git,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        None,
        &[],
    )?);
    Ok(PathBuf::from(git_dir).join("sidedb"))
}

/// Runs git; a failure is [`TransportError::Git`] with its stderr.
fn checked(
    git: &dyn Git,
    args: &[&str],
    input: Option<&[u8]>,
    env: &[(&str, &std::ffi::OsStr)],
) -> Result<GitOutput, TransportError> {
    succeeded(args, git.run(args, input, env)?)
}

fn succeeded(args: &[&str], output: GitOutput) -> Result<GitOutput, TransportError> {
    if output.success {
        Ok(output)
    } else {
        Err(TransportError::Git {
            command: args.first().copied().unwrap_or_default().to_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

/// Reads blobs through one `git cat-file --batch`; a blob git lacks is left out.
fn cat_blobs(
    git: &dyn Git,
    oids: &[&str],
    heartbeat: &dyn Fn(),
) -> Result<Vec<(String, Vec<u8>)>, TransportError> {
    if oids.is_empty() {
        return Ok(Vec::new());
    }
    let request: String = oids.iter().fold(String::new(), |mut request, oid| {
        let _ = writeln!(request, "{oid}");
        request
    });
    let batch = ["cat-file", "--batch"];
    let output = git.run_beating(&batch, Some(request.as_bytes()), heartbeat)?;
    parse_batch(oids, &succeeded(&batch, output)?.stdout)
}

/// The blobs in `git cat-file --batch`'s answer to `oids`, in their order: each is `<oid> <type> <size>`, then its
/// bytes and a newline, or `<oid> missing`. A missing object or one that isn't a blob is left out.
fn parse_batch(oids: &[&str], stdout: &[u8]) -> Result<Vec<(String, Vec<u8>)>, TransportError> {
    let unreadable = |what: String| TransportError::Git {
        command: "cat-file".into(),
        stderr: what,
    };
    let mut rest = stdout;
    let mut blobs = Vec::new();
    for oid in oids {
        let end = rest
            .iter()
            .position(|b| *b == b'\n')
            .ok_or_else(|| unreadable(format!("no answer for {oid}")))?;
        let header = String::from_utf8_lossy(&rest[..end]).into_owned();
        rest = &rest[end + 1..];
        let mut parts = header.split_whitespace();
        let (Some(_), Some(kind), Some(size)) = (parts.next(), parts.next(), parts.next()) else {
            continue; // "<oid> missing"
        };
        let size: usize = size
            .parse()
            .map_err(|_| unreadable(format!("unreadable header {header:?}")))?;
        let bytes = rest
            .get(..size)
            .ok_or_else(|| unreadable(format!("{oid}: fewer than {size} bytes")))?;
        if kind == "blob" {
            blobs.push(((*oid).to_owned(), bytes.to_vec()));
        }
        rest = rest.get(size + 1..).unwrap_or_default();
    }
    Ok(blobs)
}

/// A name no other sync uses at the same time, in this process or another: for a work folder or a temporary file.
fn unique(prefix: &str) -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{prefix}-{}-{n}.tmp", std::process::id())
}

/// What a ref's `store.json` says (design §3.2). Only its three values are read, without a JSON parser: a field that's
/// missing or doesn't read counts as this sidedb's own value (no Loro version for `loro`), and the rest is ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StoreJson {
    format: u64,
    fan_out: u64,
    loro: Option<String>,
}

impl StoreJson {
    fn parse(bytes: &[u8]) -> Self {
        let json = String::from_utf8_lossy(bytes);
        // What follows `"key":`, its leading spaces skipped
        let value_of = |key: &str| -> Option<&str> {
            let at = json.find(&format!("\"{key}\""))?;
            let rest = json[at + key.len() + 2..].trim_start();
            Some(rest.strip_prefix(':')?.trim_start())
        };
        let number = |key: &str, default: u64| -> u64 {
            let Some(value) = value_of(key) else {
                return default;
            };
            let digits: String = value.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().unwrap_or(default)
        };
        let loro = value_of("loro")
            .and_then(|value| value.strip_prefix('"'))
            .and_then(|value| value.split_once('"'))
            .map(|(version, _)| version.to_owned());
        Self {
            format: number("format", STORE_FORMAT),
            fan_out: number("fan_out", 2),
            loro,
        }
    }

    /// Refuses a store of a later format or another fan-out: this sidedb neither reads nor writes it.
    fn check(&self) -> Result<(), TransportError> {
        if self.format > STORE_FORMAT || self.fan_out != 2 {
            return Err(TransportError::UnsupportedStore {
                found: self.format,
                fan_out: self.fan_out,
                supported: STORE_FORMAT,
            });
        }
        Ok(())
    }
}

/// Refuses a `store.json` of a later format or another fan-out, and returns the Loro version that wrote it when it's
/// later than this sidedb's (design §4.3).
fn check_store_json(bytes: &[u8]) -> Result<Option<String>, TransportError> {
    let store = StoreJson::parse(bytes);
    store.check()?;
    Ok(store.loro.filter(|version| is_newer_loro(version)))
}

/// The version a blob's header names. A blob whose header doesn't read lists with an empty version: nothing to pull,
/// and a replica that has the item pushes its own copy over it.
pub(crate) fn version_of_blob(bytes: &[u8]) -> Version {
    LoroDoc::decode_import_blob_meta(bytes, true).map_or_else(
        |_| Version(loro::VersionVector::new()),
        |meta| Version(meta.partial_end_vv),
    )
}

fn path_of_item(id: ItemId) -> String {
    let name = id.to_string();
    format!("items/{}/{name}.loro", &name[name.len() - 2..])
}

/// The item a tree path holds: only `items/<its last two hex digits>/<id>.loro`; anything else isn't an item.
fn item_of_path(path: &str) -> Option<ItemId> {
    let id: ItemId = path
        .strip_prefix("items/")?
        .get(3..)?
        .strip_suffix(".loro")?
        .parse()
        .ok()?;
    (path_of_item(id) == path).then_some(id)
}

fn text(output: &GitOutput) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    })
}

fn from_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
pub(crate) mod scripted;
#[cfg(test)]
mod transport_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_connection_is_given_up_on_unless_the_user_says_otherwise() {
        let limit = ["-c", "http.lowSpeedLimit=1", "-c", "http.lowSpeedTime=60"];
        // The configuration, an ssh command in the environment; then whether sidedb limits HTTP, and names the ssh
        let cases = [
            ("", false, true, true),
            ("core.sshcommand\n", false, true, true),
            ("core.sshcommand\nplink\0", false, true, false),
            ("", true, true, false),
            ("http.lowspeedtime\n5\0", false, false, true),
            ("http.lowspeedlimit\n0\0", false, false, true),
            ("http.proxy\nx\0", false, true, true),
        ];
        for (config, ssh_in_environment, limits_http, names_ssh) in cases {
            let config = GitConfig::parse(config.as_bytes());
            let settings = NetworkSettings::beside(&config, ssh_in_environment);
            let options: &[&str] = if limits_http { &limit } else { &[] };
            assert_eq!(settings.git_options(), options, "{config:?}");
            let ssh = settings.ssh_command();
            assert_eq!(ssh.is_some(), names_ssh, "{config:?}");
            assert!(ssh.is_none_or(|ssh| ssh.contains("ServerAliveInterval=15")));
            // sidedb's own ends by itself; the user's is vouched for no longer than ten minutes
            for (minutes, alive) in [(0, true), (9, true), (10, names_ssh), (600, names_ssh)] {
                let elapsed = Duration::from_mins(minutes);
                assert_eq!(settings.vouches_for(elapsed), alive, "{config:?} {minutes}");
            }
        }
    }

    #[test]
    fn a_push_lost_a_race_when_the_ref_moved_before_or_during_it() {
        let lost = [
            // The ref moved before: git refuses on the client
            "!\tabc:refs/x\t[rejected] (fetch first)",
            "!\tabc:refs/x\t[rejected] (non-fast-forward)",
            // During: the server saw another push land first (git 2.53, from the compose tests)
            "!\tabc:refs/x\t[remote rejected] (incorrect old value provided)\nremote: error: cannot lock ref \
             'refs/x': is at c755 but expected ce3e",
            "remote: error: cannot lock ref 'refs/x': Unable to create 'refs/x.lock': File exists.",
        ];
        for said in lost {
            assert!(push_lost_a_race(said), "{said}");
        }
        let failed = [
            "",
            "!\tabc:refs/x\t[remote rejected] (pre-receive hook declined)\nremote: refused by the test server",
            "fatal: unable to connect to git:\nConnection refused",
            "fatal: the remote end hung up unexpectedly",
        ];
        for said in failed {
            assert!(!push_lost_a_race(said), "{said}");
        }
    }

    /// What follows every failure over ssh, and says nothing by itself.
    const OVER_SSH: &str = "\nfatal: Could not read from remote repository.\n\nPlease make sure you have the correct \
                            access rights\nand the repository exists.";

    fn assert_kind(command: &str, said: &[&str], kind: SyncFailureKind) {
        for said in said {
            for said in [(*said).to_owned(), format!("{said}{OVER_SSH}")] {
                assert_eq!(failure_kind(command, &said), kind, "{command}: {said}");
            }
        }
    }

    #[test]
    fn a_remote_that_declines_refused() {
        let said = [
            "!\tabc:refs/x\t[remote rejected] (pre-receive hook declined)",
            "!\tabc:refs/x\t[remote rejected] (deny updating a hidden ref)",
            // What a hook prints is the remote's own text
            "remote: Could not resolve host: ci\n!\tabc:refs/x\t[remote rejected] (hook declined)",
            "fatal: unable to access 'https://h/x/': The requested URL returned error: 403",
            "error: RPC failed; HTTP 413 curl 22 The requested URL returned error: 413",
            "fatal: Authentication failed for 'https://h/x/'",
            "fatal: could not read Username for 'https://h': terminal prompts disabled",
            "git@h: Permission denied (publickey).",
            "ERROR: Permission to a/b.git denied to c.",
            "fatal: remote error: access denied or repository not exported: /x",
        ];
        for command in NETWORK_COMMANDS {
            assert_kind(command, &said, SyncFailureKind::Refused);
        }
    }

    #[test]
    fn a_remote_that_doesnt_answer_or_isnt_there_is_unreachable() {
        let said = [
            "fatal: unable to access 'https://h/x/': Could not resolve host: h",
            "fatal: unable to access 'http://h/x/': Failed to connect to h port 80 after 0 ms: Could not connect to server",
            "error: RPC failed; curl 28 Operation too slow. Less than 1000 bytes/sec transferred the last 10 seconds",
            "ssh: connect to host h port 22: Connection refused",
            "ssh: connect to host h port 22: Network is unreachable",
            "Timeout, server h not responding.",
            "fatal: unable to connect to h:\nh[0: 1.2.3.4]: errno=No route to host",
            "fatal: '/x.git' does not appear to be a git repository",
            "ERROR: Repository not found.",
            "fatal: repository 'https://h/x/' not found",
        ];
        for command in NETWORK_COMMANDS {
            assert_kind(command, &said, SyncFailureKind::Unreachable);
        }
    }

    #[test]
    fn an_answer_sidedb_doesnt_know_or_of_a_command_of_the_clones_own_is_another_failure() {
        let unknown = [
            "",
            "Host key verification failed.",
            "fatal: unable to access 'https://h/x/': The requested URL returned error: 503",
            "fatal: the remote end hung up unexpectedly",
        ];
        for command in NETWORK_COMMANDS {
            assert_kind(command, &unknown, SyncFailureKind::Other);
        }
        let known = ["fatal: Permission denied (13)", "Connection refused"];
        for command in ["fast-import", "cat-file", ""] {
            assert_kind(command, &known, SyncFailureKind::Other);
        }
    }

    #[test]
    fn an_item_path_round_trips_and_nothing_else_is_an_item() {
        let id = ItemId::generate();
        assert_eq!(item_of_path(&path_of_item(id)), Some(id));
        let name = id.to_string();
        let cases = [
            format!("items/zz/{name}.loro"),
            format!("items/{name}.loro"),
            format!("items/{}/{name}.txt", &name[name.len() - 2..]),
            format!("other/{}/{name}.loro", &name[name.len() - 2..]),
            "items/ab/not-an-id.loro".to_owned(),
            "store.json".to_owned(),
            String::new(),
        ];
        for path in cases {
            assert_eq!(item_of_path(&path), None, "{path:?}");
        }
    }

    #[test]
    fn store_json_of_a_later_format_or_another_fan_out_is_refused() {
        let cases: [(&str, bool); 9] = [
            (r#"{"format":1,"fan_out":2,"loro":"1.21.1"}"#, true),
            (r#"{ "format" : 1 }"#, true),
            ("", true),
            ("not json at all", true),
            (r#"{"format":"two"}"#, true),
            (r#"{"format":0,"fan_out":2}"#, true),
            (r#"{"format":2,"fan_out":2}"#, false),
            (r#"{"format":1,"fan_out":3}"#, false),
            (r#"{"fan_out":0}"#, false),
        ];
        for (json, accepted) in cases {
            assert_eq!(
                check_store_json(json.as_bytes()).is_ok(),
                accepted,
                "{json:?}"
            );
        }
    }

    #[test]
    fn store_json_names_the_loro_that_wrote_it_when_its_later() {
        let ours = format!(r#"{{"format":1,"loro":"{LORO_VERSION}"}}"#);
        let cases = [
            (ours.as_str(), None),
            (r#"{"format":1,"loro":"0.1.0"}"#, None),
            (r#"{"format":1}"#, None),
            (r#"{"format":1,"loro":17}"#, None),
            (r#"{"format":1,"loro":"99.0.0"}"#, Some("99.0.0")),
            (r#"{"format":1, "loro" : "99.0.0"}"#, Some("99.0.0")),
            (r#"{"format":1,"loro":"garbage"}"#, Some("garbage")),
        ];
        for (json, newer) in cases {
            assert_eq!(
                check_store_json(json.as_bytes()).unwrap().as_deref(),
                newer,
                "{json:?}"
            );
        }
    }

    #[test]
    fn the_replicas_file_round_trips_and_lines_that_dont_parse_are_left_out() {
        let (a, b) = (ReplicaId::generate(), ReplicaId::generate());
        let commit = "ab".repeat(20);
        let replicas = BTreeMap::from([
            (
                a,
                ReplicaLine {
                    commit: commit.clone(),
                    time: 5,
                },
            ),
            (
                b,
                ReplicaLine {
                    commit: "cd".repeat(32),
                    time: -1,
                },
            ),
        ]);
        assert_eq!(
            parse_replicas(format_replicas(&replicas).as_bytes()),
            replicas
        );
        let bad = [
            String::new(),
            format!("{a} {commit}"),
            format!("{a} {commit} 5 extra"),
            format!("not-an-id {commit} 5"),
            format!("{a} {} 5", "zz".repeat(20)),
            format!("{a} {} 5", "ab".repeat(19)),
            format!("{a} {commit} soon"),
        ];
        for line in bad {
            assert_eq!(parse_replicas(line.as_bytes()), BTreeMap::new(), "{line:?}");
        }
        let upper = format!("{a} {} 5", commit.to_uppercase());
        assert_eq!(parse_replicas(upper.as_bytes())[&a].commit, commit);
    }

    #[test]
    fn the_lowest_version_holds_each_peers_lower_counter() {
        let vv = |pairs: &[(u64, i32)]| {
            let mut vv = loro::VersionVector::new();
            for (peer, counter) in pairs {
                vv.insert(*peer, *counter);
            }
            vv
        };
        let cases = [
            (
                vv(&[(1, 5), (2, 3)]),
                vv(&[(1, 2), (2, 7)]),
                vv(&[(1, 2), (2, 3)]),
            ),
            (vv(&[(1, 5)]), vv(&[(2, 7)]), vv(&[])),
            (vv(&[]), vv(&[(1, 1)]), vv(&[])),
        ];
        for (a, b, low) in cases {
            assert_eq!(lowest(&a, &b), low);
            assert_eq!(lowest(&b, &a), low);
        }
    }

    #[test]
    fn hex_round_trips_and_refuses_what_isnt() {
        for bytes in [vec![], vec![0], vec![0xab, 0x01, 0xff]] {
            assert_eq!(from_hex(&to_hex(&bytes)), Some(bytes));
        }
        for bad in ["a", "zz", "0g"] {
            assert_eq!(from_hex(bad), None, "{bad:?}");
        }
    }
}
