//! Which state of an item a read gave (ADR-016), and the document taken back to it to write from there.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use loro::{Frontiers, LoroDoc};

use crate::history::is_trimmed_away;
use crate::{Error, ItemId, ItemRevisionId, Result};

/// The most bytes of an [`ItemVersion`]'s text: about 2,000 revisions, where most versions are one or two.
const MAX_TEXT: usize = 64 * 1024;

/// The state of an item a read gave ([`Item::version`](crate::Item::version)): what
/// [`Items::update`](crate::Items::update) takes, so a change made since is merged with and never written over unseen.
///
/// It is written and read as text (`Display`, `FromStr`), one word to keep in a page's form or on a command line. What
/// the text says is sidedb's own: compare two versions, and read nothing else from them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ItemVersion {
    /// The last revisions of the item's history at that state: one, or more after a merge.
    heads: BTreeSet<ItemRevisionId>,
}

impl ItemVersion {
    /// The state `doc` reads as now.
    pub(crate) fn of(doc: &LoroDoc) -> Self {
        let heads = doc
            .state_frontiers()
            .iter()
            .map(|id| ItemRevisionId {
                peer: id.peer,
                counter: id.counter,
            })
            .collect();
        Self { heads }
    }

    /// Whether the revision is one of its last.
    #[cfg(test)]
    pub(crate) fn ends_with(&self, revision: ItemRevisionId) -> bool {
        self.heads.contains(&revision)
    }

    /// Takes `doc`, the item `id`'s, back to this version, to be written there by a peer of its own, which it returns
    /// ([`merge_back`]). `None` when it is what `doc` reads as already: nothing was written since.
    ///
    /// # Errors
    /// [`Error::UnknownVersion`] when `doc` doesn't hold it, never there or dropped by a trim.
    pub(crate) fn check_out(&self, id: ItemId, doc: &LoroDoc) -> Result<Option<u64>> {
        if *self == Self::of(doc) {
            return Ok(None);
        }
        let unknown = || Error::UnknownVersion {
            item: id,
            version: self.clone(),
        };
        let held = doc.oplog_vv();
        if !self.heads.iter().all(|head| held.includes_id(head.id())) {
            return Err(unknown());
        }
        let named: Frontiers = self.heads.iter().map(|head| head.id()).collect();
        if is_trimmed_away(doc, &named) {
            return Err(unknown());
        }
        // Text can name a revision beside a later one that knew it: the later one alone is the version
        let version = doc.frontiers_to_vv(&named).ok_or_else(unknown)?;
        let heads = doc.vv_to_frontiers(&version);
        if heads == doc.state_frontiers() {
            return Ok(None);
        }
        // Each checkout draws a new peer: the store's own may have written since this version, and Loro refuses a peer
        // that writes twice from one point
        doc.set_detached_editing(true);
        doc.checkout(&heads)?;
        Ok(Some(doc.peer_id()))
    }
}

/// Merges what was written to `doc` since [`ItemVersion::check_out`] with everything else it holds.
pub(crate) fn merge_back(doc: &LoroDoc) -> Result<()> {
    doc.try_checkout_to_latest()?;
    doc.set_detached_editing(false);
    Ok(())
}

impl fmt::Display for ItemVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (n, head) in self.heads.iter().enumerate() {
            if n > 0 {
                f.write_str("+")?;
            }
            write!(f, "{head}")?;
        }
        Ok(())
    }
}

/// As its text.
impl serde::Serialize for ItemVersion {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Text that isn't an [`ItemVersion`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not an item's version: one is what reading the item gave")]
pub struct MalformedItemVersion;

impl FromStr for ItemVersion {
    type Err = MalformedItemVersion;

    fn from_str(text: &str) -> std::result::Result<Self, MalformedItemVersion> {
        if text.len() > MAX_TEXT {
            return Err(MalformedItemVersion);
        }
        let heads = text
            .split('+')
            .map(str::parse)
            .collect::<std::result::Result<_, _>>()
            .map_err(|_| MalformedItemVersion)?;
        let version = Self { heads };
        // One text for each version: its revisions in order and each once, and no other way to write a number
        if version.to_string() == text {
            Ok(version)
        } else {
            Err(MalformedItemVersion)
        }
    }
}

#[cfg(test)]
mod tests;
