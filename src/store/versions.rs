//! The schema versions a database keeps (ADR-004), in its record (design §3.6) as `schema:<version>` fields, each the
//! version's JSON: they sync with the record, and accumulate as its fields do.
//!
//! Kept in the record rather than a document of their own: it already syncs like an item, through every transport,
//! and no application sees it, which is all the chain needs.

use rusqlite::{Connection, Transaction};

use super::{Committer, db, deletion};
use crate::schema::{KindDecl, check_aggregates, first_kinds};
use crate::schema::{Schema, SchemaChain, VersionEntry, VersionKinds};
use crate::{Error, ItemId, Result, Scalar, SchemaChange, Value, VersionId};

/// The record's fields that hold the versions: `schema:<version>`.
const PREFIX: &str = "schema:";

/// The chain the database's record holds.
pub(crate) fn stored(conn: &Connection) -> Result<SchemaChain> {
    Ok(db::load_set_aside(conn, ItemId::DATABASE)?
        .map(|doc| chain_of(&doc))
        .unwrap_or_default())
}

/// The chain the record `doc` holds. It came from a replica, maybe another's: a record that doesn't read holds none.
pub(crate) fn chain_of(doc: &loro::LoroDoc) -> SchemaChain {
    let Ok(record) = crate::Item::read(ItemId::DATABASE, doc) else {
        return SchemaChain::default();
    };
    let versions: Vec<(&str, &str)> = record
        .fields()
        .filter_map(|(name, value)| match value {
            Value::Scalar(Scalar::String(json)) => {
                Some((name.strip_prefix(PREFIX)?, json.as_str()))
            }
            _ => None,
        })
        .collect();
    SchemaChain::of(versions)
}

impl super::Store {
    /// Every schema version the database keeps, each after its parent.
    pub(crate) fn schema_versions(&self) -> Result<Vec<crate::SchemaVersion>> {
        Ok(stored(&self.conn)?.versions())
    }

    /// The kinds at `version`, or at the version the store reads and writes at.
    ///
    /// # Errors
    /// [`Error::UnknownSchemaVersion`] for a version the database doesn't keep.
    pub(crate) fn schema_description(
        &self,
        version: Option<&VersionId>,
    ) -> Result<crate::SchemaDescription> {
        let chain = stored(&self.conn)?;
        crate::SchemaDescription::of(&chain, version.or(self.schema_version()))
    }
}

/// Writes versions to the record, as one commit of `committer`'s.
pub(crate) fn publish(
    tx: &Transaction<'_>,
    committer: Committer,
    versions: &[(VersionId, VersionEntry)],
) -> Result<()> {
    if versions.is_empty() {
        return Ok(());
    }
    deletion::write_record(tx, committer, "set the schema", |fields| {
        for (id, entry) in versions {
            fields.insert(&format!("{PREFIX}{id}"), entry.json())?;
        }
        Ok(())
    })?;
    Ok(())
}

/// A store's schema, settled against the chain the database keeps.
pub(crate) struct SettledSchema {
    pub(crate) schema: Schema,
    /// The versions of the application's the chain lacks: published when the store may write.
    pub(crate) missing: Vec<(VersionId, VersionEntry)>,
    /// How many versions the chain holds that this sidedb can't read.
    pub(crate) unreadable: usize,
}

/// The schema a store opens with, against the chain the database keeps.
///
/// - [`Schema::stored`] is put at the chain's head: the last in name order when concurrent changes made several. A
///   database with no chain yet is read as its documents hold it.
/// - An application's schema must start from the chain's first version, when it has one; the versions it adds since
///   are the missing ones.
///
/// Either way, the schema learns what every field the chain drops reads as for an older version.
pub(crate) fn settle(conn: &Connection, schema: Schema) -> Result<SettledSchema> {
    settle_on(&stored(conn)?, schema)
}

/// [`settle`] against `chain`, decoded already.
pub(crate) fn settle_on(chain: &SchemaChain, mut schema: Schema) -> Result<SettledSchema> {
    let declared = schema.entries()?.to_vec();
    let mut missing = Vec::new();
    if let Some(version) = schema.pinned().cloned() {
        let kinds = chain
            .kinds_at(&version)
            .ok_or_else(|| Error::UnknownSchemaVersion(version.clone()))?;
        schema.set_kinds(Some(version), kinds.kinds.clone());
    } else if schema.is_stored() {
        // Every version the chain keeps has its kinds
        if let Some(head) = chain.heads().pop()
            && let Some(kinds) = chain.kinds_at(&head)
        {
            schema.set_kinds(Some(head), kinds.kinds.clone());
        }
    } else if let Some((first, _)) = declared.first() {
        if !chain.entries.is_empty() && !chain.entries.contains_key(first) {
            return Err(Error::SchemaChangeRefused(format!(
                "the schema's first version {first} isn't the database's: change the schema with a lens from the one it has"
            )));
        }
        missing = declared
            .into_iter()
            .filter(|(id, _)| !chain.entries.contains_key(id))
            .collect();
    }
    schema.add_dropped(chain.dropped());
    Ok(SettledSchema {
        schema,
        missing,
        unreadable: chain.unreadable,
    })
}

/// An aggregate a schema update refuses (ADR-008), by its kind's name, its own, and why.
fn aggregate_refused((kind, name, reason): (String, String, String)) -> Error {
    Error::ExpressionRefused { kind, name, reason }
}

/// The most fields of a kind the index has a column for (ADR-011): an SQLite table has at most 2,000.
const MAX_COLUMNS: usize = 500;

/// # Errors
/// [`Error::SchemaChangeRefused`] for a kind with more indexed and derived fields than [`MAX_COLUMNS`].
fn check_columns(kinds: &VersionKinds) -> Result<()> {
    for (kind, schema) in &kinds.kinds {
        let columns = schema.columns().len();
        if columns > MAX_COLUMNS {
            return Err(Error::SchemaChangeRefused(format!(
                "kind {kind} has {columns} indexed and derived fields, over the limit of {MAX_COLUMNS}"
            )));
        }
    }
    Ok(())
}

/// Adds `change` to the database's chain, as one commit of `committer`'s; the version it names.
pub(crate) fn set(
    tx: &Transaction<'_>,
    committer: Committer,
    change: &SchemaChange,
) -> Result<VersionId> {
    let chain = stored(tx)?;
    if chain.unreadable > 0 {
        return Err(Error::UnreadableSchema(chain.unreadable));
    }
    let Some(lens) = &change.lens else {
        let entry = VersionEntry {
            parent: None,
            kinds: change.kinds.clone(),
            lens: None,
        };
        let id = entry.id();
        // The version it makes is there already: an application ensuring its schema at each start
        if chain.entries.contains_key(&id) {
            return Ok(id);
        }
        if !chain.entries.is_empty() {
            return Err(Error::SchemaChangeRefused(
                "the database has a schema: change it with a lens".into(),
            ));
        }
        for (kind, decl) in change.kinds.iter().flatten() {
            decl.check_expressions()
                .map_err(|(name, reason)| Error::ExpressionRefused {
                    kind: kind.clone(),
                    name,
                    reason,
                })?;
        }
        let kinds = first_kinds(&change.kinds.clone().unwrap_or_default());
        check_aggregates(&kinds.kinds).map_err(aggregate_refused)?;
        check_columns(&kinds)?;
        publish(tx, committer, &[(id.clone(), entry)])?;
        return Ok(id);
    };
    let parent = match &change.parent {
        Some(parent) if chain.entries.contains_key(parent) => parent.clone(),
        Some(parent) => return Err(Error::UnknownSchemaVersion(parent.clone())),
        None => match chain.heads().as_slice() {
            [] => {
                return Err(Error::SchemaChangeRefused(
                    "the database has no schema yet: set its kinds first".into(),
                ));
            }
            [head] => head.clone(),
            heads => return Err(Error::SeveralSchemaHeads(heads.to_vec())),
        },
    };
    let entry = VersionEntry {
        parent: Some(parent.clone()),
        kinds: None,
        lens: Some(lens.clone()),
    };
    let id = entry.id();
    let from = chain
        .kinds_at(&parent)
        .expect("every version the chain keeps has its kinds");
    let to = lens
        .check_expressions()
        .and_then(|()| lens.apply(from, id.as_str()))
        .map_err(|(op, reason)| Error::LensRefused {
            version: id.to_string(),
            op,
            reason,
        })?;
    check_aggregates(&to.kinds).map_err(aggregate_refused)?;
    check_columns(&to)?;
    if let Some(expected) = &change.kinds {
        let reached: std::collections::BTreeMap<String, KindDecl> = to
            .kinds
            .iter()
            .map(|(name, schema)| (name.as_str().to_owned(), KindDecl::of(schema)))
            .collect();
        if &reached != expected {
            return Err(Error::SchemaMismatch(format!(
                "the lens leads to {}",
                serde_json::to_string(&reached).expect("kinds are strings and maps")
            )));
        }
    }
    // Checked as a new one is: a version the database keeps already adds nothing
    if !chain.entries.contains_key(&id) {
        publish(tx, committer, &[(id.clone(), entry)])?;
    }
    Ok(id)
}
