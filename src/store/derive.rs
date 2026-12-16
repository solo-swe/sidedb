//! Running the schema's hook (design §2.5): after a write or a merge, in its transaction, for each item it changed and
//! the items one link away from them, before or after it.

use std::collections::BTreeSet;

use rusqlite::{Connection, Transaction};

use super::{db, index};
use crate::query::Direction;
use crate::{Item, ItemId, Neighbor, Result, Schema};

/// Derives again the items `changed` names and their neighbors, and writes what the hook gives into the index. Nothing
/// without a hook.
pub(crate) fn refresh(
    tx: &Transaction<'_>,
    schema: &Schema,
    changed: &BTreeSet<ItemId>,
) -> Result<()> {
    let Some(hook) = schema.derive_hook() else {
        return Ok(());
    };
    let mut targets = changed.clone();
    for id in changed {
        for direction in [Direction::Outgoing, Direction::Incoming] {
            for edge in index::links_of(tx, *id, None, direction)? {
                targets.insert(edge.from);
                targets.insert(edge.to);
            }
        }
    }
    for id in targets {
        let Some(item) = read(tx, schema, id)? else {
            continue;
        };
        let neighbors = neighbors(tx, schema, id)?;
        let derived = hook.derive(&item, &neighbors);
        index::write_derived(tx, id, schema.get(item.kind()), &derived)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;

/// The item, read at `schema`'s version.
fn read(conn: &Connection, schema: &Schema, id: ItemId) -> Result<Option<Item>> {
    db::load(conn, id)?
        .map(|doc| schema.read(id, &doc))
        .transpose()
}

/// The items one link away, in the order of their links: outgoing first, then incoming. A link to an item this replica
/// doesn't have is left out.
fn neighbors(conn: &Connection, schema: &Schema, id: ItemId) -> Result<Vec<Neighbor>> {
    let mut neighbors = Vec::new();
    for direction in [Direction::Outgoing, Direction::Incoming] {
        for edge in index::links_of(conn, id, None, direction)? {
            let other = match direction {
                Direction::Outgoing => edge.to,
                Direction::Incoming => edge.from,
            };
            if let Some(item) = read(conn, schema, other)? {
                neighbors.push(Neighbor { edge, item });
            }
        }
    }
    Ok(neighbors)
}
