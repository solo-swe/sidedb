//! A clone's databases, read through git and never written (design §4.4): what the `sidedb` command lists and exports.

use std::collections::{BTreeSet, HashMap};
use std::io::Write;

use super::{Git, GitOutput, StoreJson, TreeListing, cat_blobs, checked, fnv1a, text};
use crate::sync::{Refusal, RefusedItem, SyncLimits, TransportError, checked_document};
use crate::{Error, History, ItemId, Result};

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
            let listing = TreeListing::parse(&tree.stdout);
            if let Some(store_json) = listing.store_json {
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
        let limit = SyncLimits::default().document_bytes;
        let mut refused = Vec::new();
        let mut first = true;
        crate::export::write_header(out)?;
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
                    Ok((doc, item)) => {
                        crate::export::write_item(out, &item, &History::of(&doc), first)?;
                        first = false;
                    }
                    Err(reason) => refused.push(RefusedItem { item: *id, reason }),
                }
            }
        }
        crate::export::write_footer(out)?;
        Ok(refused)
    }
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
