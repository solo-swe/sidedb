//! The store's documents: how each is kept, read back and folded, what is logged of a write, and the index rebuilt from
//! them. Written against [`storage`](super::storage), as every rule of the store is.

use loro::{ExportMode, LoroDoc, LoroValue, VersionVector};

use super::storage::{LogEntry, StorageTransaction, StorageView};
use crate::changes::ChangeSource;
use crate::clash;
use crate::encoding::{LORO_VERSION, is_newer_loro};
use crate::query::ClashQuery;
use crate::schema::Schema;
use crate::{Clash, Item, ItemId, Kind, KindSchema, Refusal, ReplicaId, Result};

/// How many pending updates an item with a large snapshot may have before a write folds them into it.
pub(crate) const FOLD_AT: i64 = 32;

/// The most bytes of a small snapshot, which every write replaces: Loro writes and reads one in microseconds, and takes
/// several times as long to import even a few pending updates, at each read and each write (SDB-81).
pub(crate) const SMALL_SNAPSHOT: i64 = 16 * 1024;

/// The store's replica ID as kept, without drawing one.
pub(crate) fn kept_replica(view: &dyn StorageView) -> Result<Option<ReplicaId>> {
    Ok(view.meta("replica")?.and_then(|kept| kept.parse().ok()))
}

/// The store's replica ID, drawn the first time it's asked for and kept.
pub(crate) fn replica(tx: &dyn StorageTransaction) -> Result<ReplicaId> {
    if let Some(id) = kept_replica(tx)? {
        return Ok(id);
    }
    let id = ReplicaId::generate();
    tx.set_meta("replica", &id.to_string())?;
    Ok(id)
}

/// The Loro version that last wrote the store (design §4.3): `None` when it's this sidedb's or earlier, now recorded
/// as this one's; the later version when it's later, and the store is to be read and never written.
pub(crate) fn newer_loro(tx: &dyn StorageTransaction) -> Result<Option<String>> {
    match tx.meta("loro")? {
        Some(found) if is_newer_loro(&found) => Ok(Some(found)),
        Some(found) if found == LORO_VERSION => Ok(None),
        _ => {
            tx.set_meta("loro", LORO_VERSION)?;
            Ok(None)
        }
    }
}

/// The item's document as it stands: its snapshot with its pending updates imported. `None` when there's no such item.
pub(crate) fn load(view: &dyn StorageView, id: ItemId) -> Result<Option<LoroDoc>> {
    let Some(stored) = view.document(id)? else {
        return Ok(None);
    };
    // Loro folds a peer's consecutive changes with one message into one, here and on import alike (ADR-007): every
    // write's message starts with its stamp, so only writes by one author with one message in one millisecond fold
    let doc = LoroDoc::new();
    doc.import(&stored.snapshot)?;
    if !stored.updates.is_empty() {
        doc.import_batch(&stored.updates)?;
    }
    Ok(Some(doc))
}

/// The set-aside document `id`, `None` when there's none.
pub(crate) fn load_set_aside(view: &dyn StorageView, id: ItemId) -> Result<Option<LoroDoc>> {
    let Some(snapshot) = view.set_aside(id)? else {
        return Ok(None);
    };
    let doc = LoroDoc::new();
    doc.import(&snapshot)?;
    Ok(Some(doc))
}

/// Keeps `doc` set aside as `id`, replacing what was.
pub(crate) fn write_set_aside(
    tx: &dyn StorageTransaction,
    id: ItemId,
    doc: &LoroDoc,
) -> Result<()> {
    let snapshot = doc.export(ExportMode::snapshot())?;
    tx.write_set_aside(id, &doc.oplog_vv().encode(), &snapshot)
}

/// Every document a sync compares and pushes, with its version: the items, and what is set aside (design §3.6).
pub(crate) fn synced_versions(view: &dyn StorageView) -> Result<Vec<(ItemId, VersionVector)>> {
    let mut versions = view.versions()?;
    versions.extend(view.set_aside_versions()?);
    versions.sort_by_key(|(id, _)| *id);
    versions
        .into_iter()
        .map(|(id, version)| Ok((id, VersionVector::decode(&version)?)))
        .collect()
}

/// The item's clashes as a list gives them: none when it's deleted.
pub(crate) fn clashes_of(view: &dyn StorageView, id: ItemId) -> Result<Vec<Clash>> {
    view.clashes(&ClashQuery::new().item(id), None, None)
}

/// Rebuilds the index from the documents when it's missing or was built for another schema. Returns the items it indexed
/// again, whose derived data is to be derived again: none when the index was current.
pub(crate) fn ensure_index(tx: &dyn StorageTransaction, schema: &Schema) -> Result<Vec<ItemId>> {
    if tx.has_index_for(schema)? {
        return Ok(Vec::new());
    }
    tx.reset_index(schema)?;
    let mut indexed = Vec::new();
    for (id, version) in tx.versions()? {
        if let Some(doc) = load(tx, id)? {
            let item = schema.read(id, &doc)?;
            let kind = schema.get(item.kind());
            tx.write_index(&item, kind, &version)?;
            tx.write_clashes(id, &clash::unsettled(&doc, &item, kind)?)?;
            indexed.push(id);
        }
    }
    tx.finish_index(schema)?;
    Ok(indexed)
}

/// Replaces the item's stored document with `doc` whole, its pending updates folded in: how a trimmed document
/// replaces the full one (design §4.2). `item` is what it holds, the same as before, so what the index holds of it stays;
/// but its clashes are read from its history, and looked for again: a trim of a very large document can lose one, or
/// leave few enough changes to look through (ADR-010).
pub(crate) fn replace_document(
    tx: &dyn StorageTransaction,
    item: &Item,
    doc: &LoroDoc,
    schema: Option<&KindSchema>,
    time: i64,
) -> Result<()> {
    let id = item.id();
    let snapshot = doc.export(ExportMode::snapshot())?;
    tx.replace_document(id, &doc.oplog_vv().encode(), &snapshot)?;
    let listed = clashes_of(tx, id)?;
    tx.write_clashes(id, &clash::unsettled(doc, item, schema)?)?;
    if !clash::same_clashes(&clashes_of(tx, id)?, &listed) {
        log_change(tx, item, ChangeSource::Pull, time, true)?;
    }
    Ok(())
}

/// Takes the item out of the items: what a deletion sets aside. Logs it as deleted, by `source`.
pub(crate) fn remove_item(
    tx: &dyn StorageTransaction,
    item: &Item,
    source: ChangeSource,
    time: i64,
) -> Result<()> {
    tx.remove_item(item.id())?;
    tx.log(&LogEntry {
        item: item.id(),
        kind: item.kind().as_str(),
        deleted: true,
        source: Ok(source),
        time,
        clashes_changed: false,
    })
}

/// What a write stores for one item, in the caller's transaction.
pub(crate) struct ItemRow<'a> {
    pub item: &'a Item,
    pub doc: &'a LoroDoc,
    /// The version the document had when it was loaded; `None` for a new item.
    pub loaded: Option<&'a VersionVector>,
    /// The item's kind's schema; `None` for a kind the application doesn't know.
    pub schema: Option<&'a KindSchema>,
    /// Where the write came from, for its change log row.
    pub source: ChangeSource,
    /// When it was written, in milliseconds since the epoch, by the store's clock.
    pub time: i64,
    /// The document's unsettled clashes, when it holds changes new to this replica; `None` for this replica's own
    /// write, which knew every other one, so it can only settle a clash the index has already (ADR-010).
    pub clashes: Option<&'a [Clash]>,
}

/// Writes the item's document, its index rows and its change log row. The document is a new snapshot when the item is
/// new, its stored snapshot is at most [`SMALL_SNAPSHOT`] or it has [`FOLD_AT`] pending updates; otherwise the changes
/// since it was loaded are one more pending update. Returns the items it linked to before the write.
pub(crate) fn write(tx: &dyn StorageTransaction, row: &ItemRow<'_>) -> Result<Vec<ItemId>> {
    let id = row.item.id();
    let had_clashes = tx.has_clashes(id)?;
    // As they were listed, before the index has the item's tombstone as it is now
    let listed = if had_clashes {
        clashes_of(tx, id)?
    } else {
        Vec::new()
    };
    let version = row.doc.oplog_vv().encode();
    let state = tx.item_state(id)?;
    match row.loaded {
        Some(loaded)
            if state.snapshot_bytes > SMALL_SNAPSHOT && state.pending_updates + 1 < FOLD_AT =>
        {
            let update = row.doc.export(ExportMode::updates(loaded))?;
            tx.append_update(id, &version, &update)?;
        }
        _ => {
            // This replica's own second write of a millisecond; a trimmed document has no change to fold from
            let folds = row.clashes.is_none()
                && state.written_at.is_some()
                && state.written_at == row.item.last_updated_at()
                && !row.doc.is_shallow();
            let snapshot = if folds {
                folded(row.doc)?.export(ExportMode::snapshot())?
            } else {
                row.doc.export(ExportMode::snapshot())?
            };
            tx.write_snapshot(id, row.item.kind(), &version, &snapshot)?;
        }
    }
    let former_targets = tx.write_index(row.item, row.schema, &version)?;
    match row.clashes {
        Some(clashes) => tx.write_clashes(id, clashes)?,
        None if had_clashes => {
            tx.write_clashes(id, &clash::unsettled(row.doc, row.item, row.schema)?)?;
        }
        None => {}
    }
    let clashes_changed = (had_clashes || row.clashes.is_some_and(|found| !found.is_empty()))
        && !clash::same_clashes(&clashes_of(tx, id)?, &listed);
    log_change(tx, row.item, row.source, row.time, clashes_changed)?;
    Ok(former_targets)
}

/// The document with its writes of one millisecond folded into one revision, as a replica that imports them has them
/// (ADR-007): Loro folds changes it imports, and never one into a change it read from a snapshot.
fn folded(doc: &LoroDoc) -> Result<LoroDoc> {
    let folded = LoroDoc::new();
    folded.import(&doc.export(ExportMode::all_updates())?)?;
    // A field written empty is a root container no change holds: opened, the snapshot has it again
    if let LoroValue::Map(roots) = doc.get_deep_value() {
        for (name, value) in roots.iter() {
            match value {
                LoroValue::String(_) => drop(folded.get_text(name.as_str())),
                LoroValue::List(_) => drop(folded.get_list(name.as_str())),
                LoroValue::Double(_) => drop(folded.get_counter(name.as_str())),
                _ => drop(folded.get_map(name.as_str())),
            }
        }
    }
    Ok(folded)
}

/// Logs the item as it now is, and whether its clashes changed.
fn log_change(
    tx: &dyn StorageTransaction,
    item: &Item,
    source: ChangeSource,
    time: i64,
    clashes_changed: bool,
) -> Result<()> {
    tx.log(&LogEntry {
        item: item.id(),
        kind: item.kind().as_str(),
        deleted: item.is_deleted(),
        source: Ok(source),
        time,
        clashes_changed,
    })
}

/// Logs a change to the database's own record: a cursor moves past it, as past any change, and a feed gives nothing for
/// it.
pub(crate) fn log_record(
    tx: &dyn StorageTransaction,
    kind: &str,
    source: ChangeSource,
    time: i64,
) -> Result<()> {
    tx.log(&LogEntry {
        item: ItemId::DATABASE,
        kind,
        deleted: false,
        source: Ok(source),
        time,
        clashes_changed: false,
    })
}

/// Logs an item a sync refused, with why; `kind` is the store's own copy's, or none for an item it lacks.
pub(crate) fn log_refusal(
    tx: &dyn StorageTransaction,
    id: ItemId,
    kind: Option<&Kind>,
    reason: &Refusal,
    time: i64,
) -> Result<()> {
    tx.log(&LogEntry {
        item: id,
        kind: kind.map_or("", Kind::as_str),
        deleted: false,
        source: Err(reason),
        time,
        clashes_changed: false,
    })
}
