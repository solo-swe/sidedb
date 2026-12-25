//! The database's record (design §3.6) as a store reads it at every call: the schema versions it keeps (ADR-004) and
//! its deletions. Decoded again only when its version changed: after a deletion it names every item set aside, so
//! decoding it at every call would cost a call in proportion to them (SDB-59).

use std::collections::BTreeSet;
use std::sync::Arc;

use super::deletion::DeletionRecord;
use super::loro_document::LoroVersion;
use super::storage::StorageView;
use super::{documents, versions};
use crate::schema::SchemaChain;
use crate::{ItemId, Result};

/// What the database's record holds, decoded.
#[derive(Debug, Default)]
pub(crate) struct DatabaseRecord {
    pub(crate) chain: SchemaChain,
    pub(crate) deletions: DeletionRecord,
    /// The items a deletion in force set aside ([`DeletionRecord::set_aside`]).
    pub(crate) set_aside: BTreeSet<ItemId>,
}

impl DatabaseRecord {
    /// The record as the store keeps it now: empty when it has none.
    fn read(view: &dyn StorageView) -> Result<Self> {
        Ok(documents::load_set_aside(view, ItemId::DATABASE)?
            .map(|doc| {
                let deletions = DeletionRecord::of(&doc);
                Self {
                    chain: versions::chain_of(&doc),
                    set_aside: deletions.set_aside(),
                    deletions,
                }
            })
            .unwrap_or_default())
    }
}

/// The record last decoded, with the version it was decoded at (`None`: the store had no record).
#[derive(Debug, Default)]
pub(crate) struct RecordCache {
    kept: Option<(Option<LoroVersion>, Arc<DatabaseRecord>)>,
}

impl RecordCache {
    /// The record as the store keeps it now: the one kept, when its version is the record's. Its version is read
    /// before it, so a record another process changes in between is kept at the older version, and decoded again at
    /// the next call.
    pub(crate) fn get(&mut self, view: &dyn StorageView) -> Result<Arc<DatabaseRecord>> {
        let version = view.set_aside_version(ItemId::DATABASE)?;
        if let Some((kept, record)) = &self.kept
            && *kept == version
        {
            return Ok(record.clone());
        }
        let record = Arc::new(DatabaseRecord::read(view)?);
        self.kept = Some((version, record.clone()));
        Ok(record)
    }
}

#[cfg(test)]
mod database_tests;
