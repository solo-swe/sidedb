//! Deriving (design §2.5): the schema's expressions, and the application's hook, run after a write or a merge, in its
//! transaction, for each item it changed and the items one link away from them, before or after it.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, Transaction};

use super::{db, index};
use crate::expression::KindRules;
use crate::query::{Direction, Edge};
use crate::{DerivedData, Item, ItemId, Kind, Neighbor, Result, Schema};

/// The items a write, a merge or a rebuild changed, by what deriving them again takes in.
#[derive(Debug, Default)]
pub(crate) struct ChangedItems {
    /// Written or merged: derived again, and so are the items one link away from them, whose neighbor changed.
    pub(crate) written: BTreeSet<ItemId>,
    /// Derived again by themselves: those a written item linked to before (a link it lost changes what they derive),
    /// and every item of a rebuilt index.
    pub(crate) alone: BTreeSet<ItemId>,
}

/// Derives again the items `changed` names, and the neighbors of those written, and writes what the hook and the
/// expressions give into the index: an expression's field takes the place of the hook's. Nothing without either, nor
/// in a store that doesn't keep the index: the application's store derives what it merged.
pub(crate) fn refresh(tx: &Transaction<'_>, schema: &Schema, changed: &ChangedItems) -> Result<()> {
    if !schema.derives() || !schema.keeps_index() {
        return Ok(());
    }
    let mut targets = changed.alone.clone();
    for id in &changed.written {
        targets.insert(*id);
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
        let neighbors = match DeriveScope::of(schema, item.kind()) {
            // Nothing is derived for it, so nothing it had derived can change: the index was rebuilt with these rules
            DeriveScope::Nothing => continue,
            DeriveScope::Item => Vec::new(),
            DeriveScope::Neighbors => neighbors(tx, schema, id)?,
        };
        let derived = derive(schema, &item, &neighbors);
        index::write_derived(tx, id, schema.get(item.kind()), &derived)?;
    }
    Ok(())
}

/// What deriving an item of a kind reads, beyond the item itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeriveScope {
    /// Nothing: neither the hook nor an expression derives anything for the kind.
    Nothing,
    /// The item alone: the kind's expressions don't read `neighbors`, and the hook doesn't derive for it.
    Item,
    /// The item and its neighbors: the hook derives for the kind, or an expression reads them.
    Neighbors,
}

impl DeriveScope {
    fn of(schema: &Schema, kind: &Kind) -> Self {
        let rules = schema.rules(kind);
        if schema.derive_hook().is_some_and(|hook| hook.derives(kind))
            || rules.is_some_and(KindRules::reads_neighbors)
        {
            Self::Neighbors
        } else if rules.is_some_and(|rules| !rules.is_empty()) {
            Self::Item
        } else {
            Self::Nothing
        }
    }
}

/// What the hook, when it derives for the item's kind, and then the expressions derive for `item`.
fn derive(schema: &Schema, item: &Item, neighbors: &[Neighbor]) -> DerivedData {
    let mut derived = schema
        .derive_hook()
        .filter(|hook| hook.derives(item.kind()))
        .map(|hook| hook.derive(item, neighbors))
        .unwrap_or_default();
    if let Some(rules) = schema.rules(item.kind()) {
        rules.apply(item, neighbors, &mut derived);
    }
    derived
}

/// Every item the store holds, read at the schema's version, with the links between them: derived from the documents
/// alone, never the index, which a sync with no application open leaves behind them. What an export derives with.
pub(crate) struct Graph {
    items: BTreeMap<ItemId, Item>,
    /// The links to each item, by the item they point to: in the order of the items they're from.
    incoming: BTreeMap<ItemId, Vec<Edge>>,
}

impl Graph {
    pub(crate) fn read(conn: &Connection, schema: &Schema) -> Result<Self> {
        let mut items = BTreeMap::new();
        for (id, _) in db::versions(conn)? {
            if let Some(item) = read(conn, schema, id)? {
                items.insert(id, item);
            }
        }
        let mut incoming: BTreeMap<ItemId, Vec<Edge>> = BTreeMap::new();
        for (id, item) in &items {
            for (link, to) in item.links() {
                incoming.entry(to.target).or_default().push(Edge {
                    link,
                    rel: to.rel.clone(),
                    from: *id,
                    to: to.target,
                });
            }
        }
        Ok(Self { items, incoming })
    }

    /// What the schema derives for `item`, as [`refresh`] does: the hook's, then the expressions'; only the fields its
    /// kind declares.
    pub(crate) fn derive(&self, schema: &Schema, item: &Item) -> DerivedData {
        let outgoing = item.links().map(|(link, to)| Edge {
            link,
            rel: to.rel.clone(),
            from: item.id(),
            to: to.target,
        });
        let incoming = self.incoming.get(&item.id()).into_iter().flatten().cloned();
        let neighbors: Vec<Neighbor> = outgoing
            .map(|edge| (edge.to, edge))
            .chain(incoming.map(|edge| (edge.from, edge)))
            .filter_map(|(other, edge)| {
                Some(Neighbor {
                    item: self.items.get(&other)?.clone(),
                    edge,
                })
            })
            .collect();
        let mut derived = derive(schema, item, &neighbors);
        let kind = schema.get(item.kind());
        derived
            .fields
            .retain(|field, _| kind.is_some_and(|kind| kind.is_derived(field)));
        derived
    }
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
