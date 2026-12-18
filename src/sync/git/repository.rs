//! A clone's databases, read through git and never written (design §4.4): what the `sidedb` command lists and exports.

use std::collections::{BTreeSet, HashMap};
use std::io::Write;

use loro::LoroDoc;

use super::{
    DATA_COMMIT_IDENTITY, Git, GitOutput, StoreJson, TreeListing, cat_blobs, checked, fnv1a,
    item_of_path, text,
};
use crate::sync::{
    Refusal, RefusedItem, RevisionRefusal, SyncLimits, TransportError, checked_document,
};
use crate::{Author, Error, History, Item, ItemId, Result};

/// How many blobs an export reads at once: with each at [`SyncLimits::document_bytes`], 256 MiB, a sync's pull limit.
const EXPORT_BATCH: usize = 16;

/// Where a [`GitRepository`] reads the refs: what the remote holds now, or the copy of it the clone's last sync left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefSource {
    /// The remote, by name or URL, as it is now: one `git ls-remote`, then one `git fetch` of the refs that may hold a
    /// database. The fetch adds git objects to the clone and writes no ref.
    Remote(String),
    /// The refs a [`GitTransport`](crate::GitTransport) syncing with the remote (a name or URL) fetched into the
    /// clone, as its last sync left them: no network, and nothing written.
    LastSync(String),
}

/// A database: a ref whose tree holds sidedb's `store.json` at its root (design §3.2), as one commit has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitDatabase {
    data_ref: String,
    commit: String,
    store: StoreJson,
    /// Its items, in ID order, each with its blob.
    items: Vec<(ItemId, String)>,
}

impl GitDatabase {
    /// The ref, as the application names it on the remote (`refs/atm/items`).
    #[must_use]
    pub fn data_ref(&self) -> &str {
        &self.data_ref
    }

    /// The commit it was read at.
    #[must_use]
    pub fn commit(&self) -> &str {
        &self.commit
    }

    /// How many items it holds: its tree's item documents.
    #[must_use]
    pub fn items(&self) -> usize {
        self.items.len()
    }

    /// The store format its `store.json` names (1 when it names none).
    #[must_use]
    pub fn format(&self) -> u64 {
        self.store.format
    }

    /// The Loro version that last wrote it, when its `store.json` names one.
    #[must_use]
    pub fn loro(&self) -> Option<&str> {
        self.store.loro.as_deref()
    }
}

/// One commit of a database's ref (design §4.5): one push. Everything in it is the remote's, unchecked: shown, never
/// acted on.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct DataCommit {
    pub id: String,
    /// When it was committed, in milliseconds since the Unix epoch, to the second.
    pub time: i64,
    /// Who synced it: the git user of the clone it came from, `None` when that clone had none (the commit's author is
    /// then sidedb's own) or the commit names no one.
    pub author: Option<Author>,
    /// The application's message ([`GitTransport::with_message`](crate::GitTransport::with_message)), never item
    /// text, without its trailing newlines.
    pub message: String,
    /// The items whose documents it added, changed or removed, in ID order.
    pub items: Vec<ItemId>,
}

/// Every item of a database at one commit (design §4.5), each checked as a sync checks it (§5): what
/// [`GitRepository::past_state`] reads, for setting a store back to it.
#[derive(Debug)]
pub struct PastState {
    data_ref: String,
    commit: String,
    /// The documents that passed the checks, in ID order.
    pub(crate) items: Vec<(ItemId, LoroDoc, Item)>,
    refused: Vec<RefusedItem>,
}

impl PastState {
    /// A past state of these documents, as `past_state` would read them, for a store's tests.
    #[cfg(test)]
    pub(crate) fn of(
        commit: &str,
        items: Vec<(ItemId, LoroDoc, Item)>,
        refused: Vec<RefusedItem>,
    ) -> Self {
        Self::from_documents("refs/sidedb/data", commit, items, refused)
    }

    /// The database `data_ref` names at `commit`: these documents, which passed the checks, and those refused.
    pub(crate) fn from_documents(
        data_ref: &str,
        commit: &str,
        mut items: Vec<(ItemId, LoroDoc, Item)>,
        refused: Vec<RefusedItem>,
    ) -> Self {
        items.sort_by_key(|(id, ..)| *id);
        Self {
            data_ref: data_ref.to_owned(),
            commit: commit.to_owned(),
            items,
            refused,
        }
    }

    /// The database's ref.
    #[must_use]
    pub fn data_ref(&self) -> &str {
        &self.data_ref
    }

    /// The commit it was read at.
    #[must_use]
    pub fn commit(&self) -> &str {
        &self.commit
    }

    /// The items it holds, in ID order, as they were.
    pub fn items(&self) -> impl Iterator<Item = &Item> {
        self.items.iter().map(|(_, _, item)| item)
    }

    /// The documents that failed a check, each with why: left out, so a revert leaves those items as they are.
    #[must_use]
    pub fn refused(&self) -> &[RefusedItem] {
        &self.refused
    }
}

/// A git repository's databases, read and never written: no push, no replica record, no store file.
#[derive(Debug)]
pub struct GitRepository {
    git: Box<dyn Git>,
    source: RefSource,
}

impl GitRepository {
    /// [`GitRepository::new`], running its commands through `git`.
    pub(crate) fn with_git(git: Box<dyn Git>, source: RefSource) -> Self {
        Self { git, source }
    }

    /// [`GitRepository::last_sync_of`], running its commands through `git`.
    pub(crate) fn last_sync_of_with_git(
        git: Box<dyn Git>,
        name: &str,
    ) -> Result<Self, TransportError> {
        let remote = super::database_remote(&super::GitConfig::read(&*git)?, name);
        Ok(Self::with_git(git, RefSource::LastSync(remote)))
    }

    /// The database `name` (as [`Store::open_in_repository`](crate::Store::open_in_repository) names it) among the
    /// source's refs, at the ref sidedb syncs it through; `None` when the source holds none.
    ///
    /// # Errors
    /// As [`GitRepository::databases`].
    pub fn database(&self, name: &str) -> Result<Option<GitDatabase>, TransportError> {
        let wanted = super::database_ref(name);
        Ok(self
            .databases()?
            .into_iter()
            .find(|database| database.data_ref == wanted))
    }

    /// Where it reads the refs.
    #[must_use]
    pub fn source(&self) -> &RefSource {
        &self.source
    }

    fn git(&self, args: &[&str]) -> Result<GitOutput, TransportError> {
        checked(&*self.git, args, None, &[])
    }

    /// Every database among the source's refs, in the order of their names. A ref may hold any tree: one without
    /// `store.json` at its root isn't a database, and isn't listed.
    ///
    /// # Errors
    /// [`TransportError::Git`] when git fails: the remote can't be reached, or the folder isn't a git repository.
    pub fn databases(&self) -> Result<Vec<GitDatabase>, TransportError> {
        let refs = match &self.source {
            RefSource::Remote(remote) => self.remote_refs(remote)?,
            RefSource::LastSync(remote) => self.synced_refs(remote)?,
        };
        let mut found = Vec::new();
        for (data_ref, commit) in refs {
            let tree = self.git(&["ls-tree", "-r", "-z", &commit, "--", "items", "store.json"])?;
            let mut listing = TreeListing::parse(&tree.stdout);
            if let Some(store_json) = listing.store_json {
                listing.items.retain(|(id, _)| *id != ItemId::DATABASE);
                found.push((data_ref, commit, store_json, listing.items));
            }
        }
        let oids: Vec<&str> = found.iter().map(|(_, _, oid, _)| oid.as_str()).collect();
        let blobs: HashMap<String, Vec<u8>> = cat_blobs(&*self.git, &oids)?.into_iter().collect();
        Ok(found
            .into_iter()
            .map(|(data_ref, commit, store_json, mut items)| {
                items.sort();
                GitDatabase {
                    data_ref,
                    commit,
                    store: StoreJson::parse(blobs.get(&store_json).map_or(&[][..], Vec::as_slice)),
                    items,
                }
            })
            .collect())
    }

    /// The remote's refs that may hold a database, each with its commit, fetched into the clone's objects.
    fn remote_refs(&self, remote: &str) -> Result<Vec<(String, String)>, TransportError> {
        let listed = self.git(&["ls-remote", "--", remote])?;
        let mut refs: Vec<(String, String)> = text(&listed)
            .lines()
            .filter_map(|line| {
                let (commit, name) = line.split_once('\t')?;
                (is_object_id(commit) && may_hold_a_database(name))
                    .then(|| (name.to_owned(), commit.to_owned()))
            })
            .collect();
        refs.sort();
        if refs.is_empty() {
            return Ok(refs);
        }
        // Named on stdin, never as arguments: a remote may have many, and their names are the remote's
        let names = refs.iter().fold(String::new(), |mut names, (name, _)| {
            names.push_str(name);
            names.push('\n');
            names
        });
        checked(
            &*self.git,
            &[
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--stdin",
                "--",
                remote,
            ],
            Some(names.as_bytes()),
            &[],
        )?;
        Ok(refs)
    }

    /// The refs a sync with `remote` fetched (`refs/sidedb/<the remote's hash>/<ref>`), named as the remote names them.
    fn synced_refs(&self, remote: &str) -> Result<Vec<(String, String)>, TransportError> {
        let prefix = format!("refs/sidedb/{:016x}", fnv1a(remote.as_bytes()));
        let listed = self.git(&[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "--",
            &prefix,
        ])?;
        let mut refs: Vec<(String, String)> = text(&listed)
            .lines()
            .filter_map(|line| {
                let (commit, name) = line.split_once(' ')?;
                let rest = name.strip_prefix(&prefix)?.strip_prefix('/')?;
                Some((format!("refs/{rest}"), commit.to_owned()))
            })
            .collect();
        refs.sort();
        Ok(refs)
    }

    /// Writes the database's items as JSON, in the format of [`Store::export`](crate::Store::export): every item when
    /// `ids` is empty, else the items it names, in ID order either way. Every document is checked as a sync checks it
    /// (design §5): its size, its header, and that it is the item it's stored as. One that fails is left out, and
    /// returned with the reason.
    ///
    /// # Errors
    /// [`Error::ItemNotFound`] for the first of `ids` the database doesn't hold, before anything is written;
    /// [`Error::Transport`] for a store of a format this sidedb doesn't read, or when git fails; [`Error::Io`] when
    /// `out` can't be written.
    pub fn export(
        &self,
        database: &GitDatabase,
        ids: &[ItemId],
        out: &mut dyn Write,
    ) -> Result<Vec<RefusedItem>> {
        database.store.check()?;
        let selected: Vec<&(ItemId, String)> = if ids.is_empty() {
            database.items.iter().collect()
        } else {
            let mut selected = Vec::new();
            for id in ids.iter().collect::<BTreeSet<_>>() {
                let at = database
                    .items
                    .binary_search_by_key(id, |(item, _)| *item)
                    .map_err(|_| Error::ItemNotFound(*id))?;
                selected.push(&database.items[at]);
            }
            selected
        };
        let mut first = true;
        crate::export::write_header(out)?;
        let refused = self.read_checked(&selected, &mut |doc, item| {
            crate::export::write_item(out, &item, &History::of(&doc), None, first)?;
            first = false;
            Ok(())
        })?;
        crate::export::write_footer(out)?;
        Ok(refused)
    }

    /// Reads the items' blobs a batch at a time, checks each as a sync does (design §5), and hands `each` those that
    /// pass, in order; returns those that don't, with why.
    fn read_checked(
        &self,
        selected: &[&(ItemId, String)],
        each: &mut dyn FnMut(LoroDoc, Item) -> Result<()>,
    ) -> Result<Vec<RefusedItem>> {
        let limit = SyncLimits::default().document_bytes;
        let mut refused = Vec::new();
        for batch in selected.chunks(EXPORT_BATCH) {
            let oids: Vec<&str> = batch.iter().map(|(_, oid)| oid.as_str()).collect();
            let blobs: HashMap<String, Vec<u8>> =
                cat_blobs(&*self.git, &oids)?.into_iter().collect();
            for (id, oid) in batch {
                let bytes = blobs.get(oid).ok_or_else(|| TransportError::Git {
                    command: "cat-file".into(),
                    stderr: format!("{oid}: no such blob in the clone"),
                })?;
                if bytes.len() > limit {
                    refused.push(RefusedItem {
                        item: *id,
                        reason: Refusal::TooLarge {
                            bytes: bytes.len(),
                            limit,
                        },
                    });
                    continue;
                }
                match checked_document(*id, bytes) {
                    Ok((doc, item)) => each(doc, item)?,
                    Err(reason) => refused.push(RefusedItem { item: *id, reason }),
                }
            }
        }
        Ok(refused)
    }

    /// The database's ref's commits that changed items, newest first, at most `limit` of them (design §4.5): one
    /// `git log`. A merge commit lists no items. Configuration that would change what `git log` prints (signatures,
    /// following renames, relative paths, hiding the first commit's files) is overridden.
    ///
    /// # Errors
    /// [`TransportError::Git`] when git fails, or prints what doesn't read as its log.
    pub fn log(
        &self,
        database: &GitDatabase,
        limit: usize,
    ) -> Result<Vec<DataCommit>, TransportError> {
        let max_count = format!("--max-count={limit}");
        let listed = self.git(&[
            "log",
            "--format=%H%x00%ct%x00%an%x00%ae%x00%B",
            "-z",
            "--raw",
            "--root",
            "--no-renames",
            "--no-relative",
            "--no-follow",
            "--no-show-signature",
            &max_count,
            "--end-of-options",
            database.commit(),
            "--",
            "items",
        ])?;
        parse_log(&listed.stdout)
    }

    /// The database as it was at `rev`, a commit ID (hex digits, abbreviated or not) or a tag's name (design §4.5).
    /// A commit must be in the database's history; a tag may name any commit, as long as its tree is a database. A tag
    /// is read where the refs are ([`RefSource`]): from the remote, fetching it and writing no ref, or from the clone.
    /// The result exports as any database does.
    ///
    /// # Errors
    /// [`TransportError::Revision`] for a `rev` that isn't a commit ID or a tag name, names nothing, names a commit
    /// outside the history, or names a tree without `store.json`; [`TransportError::Git`] when git fails.
    pub fn database_at(
        &self,
        database: &GitDatabase,
        rev: &str,
    ) -> Result<GitDatabase, TransportError> {
        let refuse = |reason| TransportError::Revision {
            rev: rev.to_owned(),
            reason,
        };
        let commit = if is_commit_id(rev) {
            let commit = self
                .commit_of(rev)?
                .ok_or(refuse(RevisionRefusal::Unknown))?;
            if !self.is_ancestor(&commit, database.commit())? {
                return Err(refuse(RevisionRefusal::OutsideHistory {
                    data_ref: database.data_ref.clone(),
                }));
            }
            commit
        } else {
            let tag = format!("refs/tags/{rev}");
            if rev.is_empty()
                || rev.len() > 200
                || !self
                    .git
                    .run(&["check-ref-format", &tag], None, &[])?
                    .success
            {
                return Err(refuse(RevisionRefusal::Malformed));
            }
            let target = match &self.source {
                RefSource::Remote(remote) => self
                    .fetch_tag(remote, &tag)?
                    .ok_or(refuse(RevisionRefusal::Unknown))?,
                RefSource::LastSync(_) => tag,
            };
            self.commit_of(&target)?
                .ok_or(refuse(RevisionRefusal::Unknown))?
        };
        let tree = self.git(&["ls-tree", "-r", "-z", &commit, "--", "items", "store.json"])?;
        let mut listing = TreeListing::parse(&tree.stdout);
        let store_json = listing.store_json.ok_or(refuse(RevisionRefusal::NoStore))?;
        // The database's own record is sidedb's, never an item (design §3.6)
        listing.items.retain(|(id, _)| *id != ItemId::DATABASE);
        let bytes = cat_blobs(&*self.git, &[&store_json])?
            .pop()
            .map(|(_, bytes)| bytes)
            .unwrap_or_default();
        listing.items.sort();
        Ok(GitDatabase {
            data_ref: database.data_ref.clone(),
            commit,
            store: StoreJson::parse(&bytes),
            items: listing.items,
        })
    }

    /// Every item of the database, each checked as a sync checks it (design §5); a document that fails is left out,
    /// and listed with why.
    ///
    /// # Errors
    /// [`Error::Transport`] for a store of a format this sidedb doesn't read, or when git fails.
    pub fn past_state(&self, database: &GitDatabase) -> Result<PastState> {
        database.store.check()?;
        let selected: Vec<&(ItemId, String)> = database.items.iter().collect();
        let mut items = Vec::with_capacity(selected.len());
        let refused = self.read_checked(&selected, &mut |doc, item| {
            items.push((item.id(), doc, item));
            Ok(())
        })?;
        Ok(PastState {
            data_ref: database.data_ref.clone(),
            commit: database.commit.clone(),
            items,
            refused,
        })
    }

    /// Every document of the database at its commit as it is in the tree, the database's record among them, unchecked:
    /// what a sync from it would fetch, and check.
    ///
    /// # Errors
    /// [`Error::Transport`] for a store of a format this sidedb doesn't read, or when git fails.
    pub(crate) fn documents(&self, database: &GitDatabase) -> Result<Vec<(ItemId, Vec<u8>)>> {
        database.store.check()?;
        let tree = self.git(&["ls-tree", "-r", "-z", &database.commit, "--", "items"])?;
        let listing = TreeListing::parse(&tree.stdout);
        let oids: Vec<&str> = listing.items.iter().map(|(_, oid)| oid.as_str()).collect();
        let blobs: HashMap<String, Vec<u8>> = cat_blobs(&*self.git, &oids)?.into_iter().collect();
        Ok(listing
            .items
            .iter()
            .filter_map(|(id, oid)| Some((*id, blobs.get(oid)?.clone())))
            .collect())
    }

    /// The commit `rev` names in the clone, peeling a tag; `None` when it names none.
    fn commit_of(&self, rev: &str) -> Result<Option<String>, TransportError> {
        let peeled = format!("{rev}^{{commit}}");
        let output = self.git.run(
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &peeled,
            ],
            None,
            &[],
        )?;
        let commit = text(&output);
        Ok((output.success && is_object_id(&commit)).then_some(commit))
    }

    /// Whether `commit` is `head` or one of its ancestors. Git says no by failing silently; failing with a message is
    /// an error.
    fn is_ancestor(&self, commit: &str, head: &str) -> Result<bool, TransportError> {
        let args = ["merge-base", "--is-ancestor", commit, head];
        let output = self.git.run(&args, None, &[])?;
        if output.success || output.stderr.is_empty() {
            return Ok(output.success);
        }
        checked(&*self.git, &args, None, &[]).map(|_| true)
    }

    /// The commit the remote's tag `tag` (`refs/tags/<name>`) names, its objects fetched into the clone, writing no
    /// ref; `None` when the remote has no such tag. An annotated tag is peeled to its commit by the remote.
    fn fetch_tag(&self, remote: &str, tag: &str) -> Result<Option<String>, TransportError> {
        let listed = self.git(&["ls-remote", "--tags", "--", remote, tag])?;
        let peeled_name = format!("{tag}^{{}}");
        let (mut peeled, mut direct) = (None, None);
        for line in text(&listed).lines() {
            let Some((oid, name)) = line.split_once('\t') else {
                continue;
            };
            if !is_object_id(oid) {
                continue;
            }
            if name == peeled_name {
                peeled = Some(oid.to_owned());
            } else if name == tag {
                direct = Some(oid.to_owned());
            }
        }
        // An annotated tag's own object peels to its commit too; the remote's peeled line saves resolving it
        let Some(oid) = peeled.or(direct) else {
            return Ok(None);
        };
        let request = format!("{tag}\n");
        checked(
            &*self.git,
            &[
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--stdin",
                "--",
                remote,
            ],
            Some(request.as_bytes()),
            &[],
        )?;
        Ok(Some(oid))
    }
}

/// `git log`'s output for [`GitRepository::log`]: per commit, its ID, commit time, author's name and email and message,
/// each ended by a NUL; then, after a newline, a raw entry per file it changed, `:<modes, blobs, status>` and the path,
/// each ended by a NUL. Every field is cut at its NUL, so no byte of a message can be read as a field of its own.
fn parse_log(stdout: &[u8]) -> Result<Vec<DataCommit>, TransportError> {
    let mut rest = stdout;
    let mut commits = Vec::new();
    while !rest.is_empty() {
        let id = log_field(&mut rest, "commit ID")?;
        if !is_object_id(&id) {
            return Err(unreadable_log(&format!("{id:?} isn't a commit ID")));
        }
        let time: i64 = log_field(&mut rest, "time")?
            .parse()
            .map_err(|_| unreadable_log("a time that isn't a number"))?;
        let name = log_field(&mut rest, "author")?;
        let email = log_field(&mut rest, "email")?;
        let author = (!name.is_empty() && (name.as_str(), email.as_str()) != DATA_COMMIT_IDENTITY)
            .then(|| Author::new(name).email(email));
        let message = log_field(&mut rest, "message")?
            .trim_end_matches('\n')
            .to_owned();
        rest = rest.strip_prefix(b"\n").unwrap_or(rest);
        let mut items = BTreeSet::new();
        while rest.first() == Some(&b':') {
            log_field(&mut rest, "raw entry")?;
            if let Some(item) = item_of_path(&log_field(&mut rest, "path")?)
                && item != ItemId::DATABASE
            {
                items.insert(item);
            }
        }
        commits.push(DataCommit {
            id,
            time: time.saturating_mul(1000),
            author,
            message,
            items: items.into_iter().collect(),
        });
    }
    Ok(commits)
}

/// The text up to the next NUL, which it moves `rest` past.
fn log_field(rest: &mut &[u8], what: &str) -> Result<String, TransportError> {
    let end = rest
        .iter()
        .position(|b| *b == 0)
        .ok_or_else(|| unreadable_log(&format!("no end to a {what}")))?;
    let value = String::from_utf8_lossy(&rest[..end]).into_owned();
    *rest = &rest[end + 1..];
    Ok(value)
}

fn unreadable_log(what: &str) -> TransportError {
    TransportError::Git {
        command: "log".into(),
        stderr: format!("unreadable output: {what}"),
    }
}

/// Whether `rev` is a commit ID as a person types one: 4 to 64 hex digits.
fn is_commit_id(rev: &str) -> bool {
    (4..=64).contains(&rev.len()) && rev.bytes().all(|b| b.is_ascii_hexdigit())
}

/// An object ID as git prints it: 40 hex digits (SHA-1), or 64 (SHA-256).
fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether a remote's ref may hold a database (design §5): under `refs/`, outside branches and tags and the refs hosts
/// keep for reviews and builds, named only with letters, digits, `-`, `_`, `.` and `/`, as an application's data ref
/// is. Any other name is the remote's, unchecked, and never reaches a git command.
fn may_hold_a_database(name: &str) -> bool {
    const NOT_DATA: [&str; 8] = [
        "refs/heads/",
        "refs/tags/",
        "refs/pull/",           // GitHub
        "refs/merge-requests/", // GitLab
        "refs/keep-around/",    // GitLab
        "refs/pipelines/",      // GitLab
        "refs/environments/",   // GitLab
        "refs/changes/",        // Gerrit
    ];
    name.starts_with("refs/")
        && !NOT_DATA.iter().any(|prefix| name.starts_with(prefix))
        && name.len() <= 255
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
        && !name.contains("..")
        // As git refuses: an empty part (`//`, a trailing `/`), one starting with `.`, or one ending in `.lock`
        && name.split('/').all(|part| {
            !part.is_empty() && !part.starts_with('.') && part.strip_suffix(".lock").is_none()
        })
}

#[cfg(test)]
mod tests;
