//! A clone's databases as its remote shares them, read through git and never written (design §4.4): what a database's
//! log and its past (`Database::at`, `Database::revert`) read.

use std::collections::{BTreeSet, HashMap};

use loro::LoroDoc;

use super::{
    DATA_COMMIT_IDENTITY, Git, GitOutput, StoreJson, TreeListing, cat_blobs, checked, fnv1a,
    item_of_path, text,
};
use crate::sync::{RefusedItem, RevisionRefusal, TransportError};
use crate::{Author, Item, ItemId, Result};

/// A database: a ref whose tree holds sidedb's `store.json` at its root (design §3.2), as one commit has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitDatabase {
    data_ref: String,
    commit: String,
    store: StoreJson,
}

impl GitDatabase {
    /// The commit it was read at.
    pub(crate) fn commit(&self) -> &str {
        &self.commit
    }
}

/// One commit of a database's ref (design §4.5): one push. Everything in it is the remote's, unchecked: shown, never
/// acted on.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct DatabaseRevision {
    pub id: String,
    /// When it was committed, in milliseconds since the Unix epoch, to the second.
    pub time: i64,
    /// Who synced it: the git user of the clone it came from, `None` when that clone had none (the commit's author is
    /// then sidedb's own) or the commit names no one.
    pub author: Option<Author>,
    /// The message the sync was given ([`SyncOptions::message`](crate::SyncOptions::message)), never item
    /// text, without its trailing newlines.
    pub message: String,
    /// The items whose documents it added, changed or removed, in ID order.
    pub items: Vec<ItemId>,
}

/// Every item of a database at one commit (design §4.5), each checked as a sync checks it (§5): what a revert sets
/// items back to.
#[derive(Debug)]
pub(crate) struct PastState {
    commit: String,
    /// The documents that passed the checks, in ID order.
    pub(crate) items: Vec<(ItemId, LoroDoc, Item)>,
    refused: Vec<RefusedItem>,
}

impl PastState {
    /// The database at `commit`: these documents, which passed the checks, and those refused.
    pub(crate) fn from_documents(
        commit: &str,
        mut items: Vec<(ItemId, LoroDoc, Item)>,
        refused: Vec<RefusedItem>,
    ) -> Self {
        items.sort_by_key(|(id, ..)| *id);
        Self {
            commit: commit.to_owned(),
            items,
            refused,
        }
    }

    /// The commit it was read at.
    pub(crate) fn commit(&self) -> &str {
        &self.commit
    }

    /// The documents that failed a check, each with why: left out, so a revert leaves those items as they are.
    pub(crate) fn refused(&self) -> &[RefusedItem] {
        &self.refused
    }
}

/// A git repository's databases as its last syncs left them, read and never written: no network, no push, no replica
/// record, no store file.
#[derive(Debug)]
pub(crate) struct GitRepository {
    git: Box<dyn Git>,
    /// The remote, by name or URL, whose refs a sync fetched into the clone.
    remote: String,
}

impl GitRepository {
    /// The refs a sync of the database `name` with its remote fetched into the clone, read through `git`.
    pub(crate) fn last_sync_of_with_git(
        git: Box<dyn Git>,
        name: &str,
    ) -> Result<Self, TransportError> {
        let remote = super::database_remote(&super::GitConfig::read(&*git)?, name);
        Ok(Self { git, remote })
    }

    /// The database `name` among the synced refs, at the ref sidedb syncs it through; `None` when the clone holds none.
    ///
    /// # Errors
    /// As [`GitRepository::databases`].
    pub(crate) fn database(&self, name: &str) -> Result<Option<GitDatabase>, TransportError> {
        let mut found = self.databases()?;
        // Where it is kept: on its branch, once there is one (ADR-018)
        let at = [
            super::places::database_branch(name),
            super::database_ref(name),
        ]
        .iter()
        .find_map(|wanted| found.iter().position(|found| found.data_ref == *wanted));
        Ok(at.map(|at| found.swap_remove(at)))
    }

    fn git(&self, args: &[&str]) -> Result<GitOutput, TransportError> {
        checked(&*self.git, args, None, &[])
    }

    /// Every database among the synced refs, in the order of their names. A ref may hold any tree: one without
    /// `store.json` at its root isn't a database, and isn't listed.
    ///
    /// # Errors
    /// [`TransportError::Git`] when git fails: the folder isn't a git repository.
    pub(crate) fn databases(&self) -> Result<Vec<GitDatabase>, TransportError> {
        let refs = self.synced_refs(&self.remote)?;
        let mut found = Vec::new();
        for (data_ref, commit) in refs {
            if let Some(store_json) = self.store_json_of(&commit)? {
                found.push((data_ref, commit, store_json));
            }
        }
        let oids: Vec<&str> = found.iter().map(|(_, _, oid)| oid.as_str()).collect();
        let blobs: HashMap<String, Vec<u8>> =
            cat_blobs(&*self.git, &oids, &|| {})?.into_iter().collect();
        Ok(found
            .into_iter()
            .map(|(data_ref, commit, store_json)| GitDatabase {
                data_ref,
                commit,
                store: StoreJson::parse(blobs.get(&store_json).map_or(&[][..], Vec::as_slice)),
            })
            .collect())
    }

    /// The blob of `store.json` at the root of `commit`'s tree, `None` when it holds none: whether it is a database.
    fn store_json_of(&self, commit: &str) -> Result<Option<String>, TransportError> {
        let tree = self.git(&["ls-tree", "-z", commit, "--", "store.json"])?;
        Ok(TreeListing::parse(&tree.stdout).store_json)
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

    /// The database's ref's commits that changed items, newest first, at most `limit` of them, only those before the
    /// commit `after` when it's given (design §4.5): one `git log`. A merge commit, which took strays in (ADR-018),
    /// lists the items it changed on its branch. Configuration that
    /// would change what `git log` prints (signatures, following renames, relative paths, hiding the first commit's
    /// files) is overridden.
    ///
    /// # Errors
    /// [`TransportError::Revision`] for an `after` outside the database's history; [`TransportError::Git`] when git
    /// fails, or prints what doesn't read as its log.
    pub(crate) fn log(
        &self,
        database: &GitDatabase,
        limit: usize,
        after: Option<&str>,
    ) -> Result<Vec<DatabaseRevision>, TransportError> {
        let after = after
            .map(|rev| self.commit_in_history(database, rev))
            .transpose()?;
        // The log from `after` starts with it, unless it changed no item: one more is asked for, and it's dropped
        let count = limit.saturating_add(usize::from(after.is_some()));
        // As many as git counts
        let max_count = format!("--max-count={}", count.min(i32::MAX as usize));
        let listed = self.git(&[
            "log",
            "--format=%H%x00%ct%x00%an%x00%ae%x00%B",
            "-z",
            "--raw",
            "--root",
            "--diff-merges=first-parent",
            "--no-renames",
            "--no-relative",
            "--no-follow",
            "--no-show-signature",
            &max_count,
            "--end-of-options",
            after.as_deref().unwrap_or(database.commit()),
            "--",
            "items",
        ])?;
        let mut commits = parse_log(&listed.stdout)?;
        if after.is_some() && commits.first().map(|commit| &commit.id) == after.as_ref() {
            commits.remove(0);
        }
        commits.truncate(limit);
        Ok(commits)
    }

    /// The commit whose ID is `rev`, abbreviated or not.
    ///
    /// # Errors
    /// [`TransportError::Revision`] when there's none, or it's outside the database's history.
    fn commit_in_history(
        &self,
        database: &GitDatabase,
        rev: &str,
    ) -> Result<String, TransportError> {
        let commit = self
            .commit_of(rev)?
            .ok_or_else(|| refused(rev, RevisionRefusal::Unknown))?;
        if !self.is_ancestor(&commit, database.commit())? {
            return Err(refused(
                rev,
                RevisionRefusal::OutsideHistory {
                    data_ref: database.data_ref.clone(),
                },
            ));
        }
        Ok(commit)
    }

    /// The database as it was at `rev`, a commit ID (hex digits, abbreviated or not) or a tag's name in the clone
    /// (design §4.5). A commit must be in the database's history; a tag may name any commit, as long as its tree is a
    /// database.
    ///
    /// # Errors
    /// [`TransportError::Revision`] for a `rev` that isn't a commit ID or a tag name, names nothing, names a commit
    /// outside the history, or names a tree without `store.json`; [`TransportError::Git`] when git fails.
    pub(crate) fn database_at(
        &self,
        database: &GitDatabase,
        rev: &str,
    ) -> Result<GitDatabase, TransportError> {
        let refuse = |reason| refused(rev, reason);
        let commit = if is_commit_id(rev) {
            self.commit_in_history(database, rev)?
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
            self.commit_of(&tag)?
                .ok_or(refuse(RevisionRefusal::Unknown))?
        };
        let store_json = self
            .store_json_of(&commit)?
            .ok_or(refuse(RevisionRefusal::NoStore))?;
        let bytes = cat_blobs(&*self.git, &[&store_json], &|| {})?
            .pop()
            .map(|(_, bytes)| bytes)
            .unwrap_or_default();
        Ok(GitDatabase {
            data_ref: database.data_ref.clone(),
            commit,
            store: StoreJson::parse(&bytes),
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
        let blobs: HashMap<String, Vec<u8>> =
            cat_blobs(&*self.git, &oids, &|| {})?.into_iter().collect();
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
}

fn refused(rev: &str, reason: RevisionRefusal) -> TransportError {
    TransportError::Revision {
        rev: rev.to_owned(),
        reason,
    }
}

/// `git log`'s output for [`GitRepository::log`]: per commit, its ID, commit time, author's name and email and message,
/// each ended by a NUL; then, after a newline, a raw entry per file it changed, `:<modes, blobs, status>` and the path,
/// each ended by a NUL. Every field is cut at its NUL, so no byte of a message can be read as a field of its own.
fn parse_log(stdout: &[u8]) -> Result<Vec<DatabaseRevision>, TransportError> {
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
        let message = log_field(&mut rest, "message")?;
        let message = super::places::message_given(&message).to_owned();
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
        commits.push(DatabaseRevision {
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

#[cfg(test)]
mod tests;
