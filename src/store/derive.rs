//! Deriving (design §2.5): the schema's expressions run after a write or a merge, in its transaction, for each item it
//! changed and the items one link away from them, before or after it.

use std::collections::{BTreeMap, BTreeSet};

use super::documents;
use super::storage::{AggregateKey, StorageTransaction, StorageView};
use crate::expression::KindRules;
use crate::expression::PartValue;
use crate::query::Direction;
use crate::schema::Schema;
use crate::{DerivedData, Item, ItemId, Kind, Neighbor, Result};

/// The items a write, a merge or a rebuild changed, by what deriving them again takes in.
#[derive(Debug, Default)]
pub(crate) struct ChangedItems {
    /// Written or merged, each with what it was before, at the store's version (`None` when it's new here): derived
    /// again, and so are the items one link away whose expressions read what changed.
    pub(crate) written: BTreeMap<ItemId, Option<Item>>,
    /// Derived again by themselves: those a written item linked to before (a link it lost changes what they derive),
    /// and every item of a rebuilt index.
    pub(crate) alone: BTreeSet<ItemId>,
}

impl ChangedItems {
    /// Records that `id`, which was `before`, was written: what it was before the first write of a transaction is
    /// kept, so that the changes of them all are compared.
    pub(crate) fn wrote(&mut self, id: ItemId, before: Option<Item>) {
        self.written.entry(id).or_insert(before);
    }
}

/// Rebuilds the index, and all that is derived with it, when it's missing or was built for another schema.
pub(crate) fn ensure_index(tx: &dyn StorageTransaction, schema: &Schema) -> Result<()> {
    let rebuilt = ChangedItems {
        alone: documents::ensure_index(tx, schema)?.into_iter().collect(),
        ..ChangedItems::default()
    };
    refresh(tx, schema, &rebuilt)
}

/// Derives again the items `changed` names, and the neighbors of those written that may derive differently, and
/// writes what the expressions give into the index; then the totals of the aggregates whose parts changed (ADR-008).
/// Nothing when no kind has an expression or an aggregate.
pub(crate) fn refresh(
    tx: &dyn StorageTransaction,
    schema: &Schema,
    changed: &ChangedItems,
) -> Result<()> {
    if !schema.derives() {
        return Ok(());
    }
    let mut totals = BTreeSet::new();
    for id in targets(tx, schema, changed)? {
        let Some(item) = read(tx, schema, id)? else {
            continue;
        };
        let neighbors = match DeriveScope::of(schema, item.kind()) {
            // Nothing is derived for it, so nothing it had derived can change: the index was rebuilt with these rules
            DeriveScope::Nothing => None,
            DeriveScope::Item => Some(Vec::new()),
            DeriveScope::Neighbors => Some(neighbors(tx, schema, id)?),
        };
        if let Some(neighbors) = neighbors {
            let derived = derive(schema, &item, &neighbors);
            let kind = schema.get(item.kind()).map(|own| (item.kind(), own));
            tx.write_derived(id, kind, &derived)?;
        }
        if !schema.parts_of(item.kind()).is_empty() {
            totals.extend(tx.replace_parts(id, &parts(schema, &item))?);
        }
        // Its own write took its totals from the index: they're written again, 0 with no parts
        for name in schema
            .get(item.kind())
            .into_iter()
            .flat_map(|k| k.aggregates.keys())
        {
            totals.insert(AggregateKey {
                target: id,
                kind: item.kind().clone(),
                name: name.clone(),
            });
        }
    }
    for key in totals {
        // A target this replica doesn't have, or one of another kind, has no total: its parts wait for it. The parts
        // name only the schema's aggregates: an index built for another schema was rebuilt, parts and all
        let here = tx.kind_of(key.target)?.as_ref() == Some(&key.kind);
        if let Some(aggregate) = schema.aggregate(&key.kind, &key.name).filter(|_| here) {
            tx.write_total(&key, aggregate.combination())?;
        }
    }
    Ok(())
}

/// The parts `item` gives to aggregates (ADR-008): one per aggregate and target it links to by the aggregate's relation,
/// however many links of it point there.
fn parts(schema: &Schema, item: &Item) -> BTreeMap<AggregateKey, PartValue> {
    let mut parts = BTreeMap::new();
    for rule in schema.parts_of(item.kind()) {
        let Some(value) = rule.part(item) else {
            continue;
        };
        for (_, link) in item.links().filter(|(_, link)| link.rel == rule.rel) {
            parts.insert(
                AggregateKey {
                    target: link.target,
                    kind: rule.target.clone(),
                    name: rule.aggregate.clone(),
                },
                value,
            );
        }
    }
    parts
}

/// The items to derive again: those `changed` names, and the neighbors of those written whose expressions read what
/// changed of them.
fn targets(
    view: &dyn StorageView,
    schema: &Schema,
    changed: &ChangedItems,
) -> Result<BTreeSet<ItemId>> {
    let mut targets = changed.alone.clone();
    for (id, before) in &changed.written {
        targets.insert(*id);
        let change = ItemChange::between(before.as_ref(), read(view, schema, *id)?.as_ref());
        for direction in [Direction::Outgoing, Direction::Incoming] {
            for edge in view.links_of(*id, None, direction)? {
                let other = if edge.from == *id { edge.to } else { edge.from };
                if !targets.contains(&other) && seen_by(view, schema, other, &change)? {
                    targets.insert(other);
                }
            }
        }
    }
    Ok(targets)
}

/// What a write changed of an item, as the items one link away see it.
#[derive(Debug, Default, PartialEq, Eq)]
struct ItemChange {
    /// Whether it's new here, its tombstone changed, or its links did: every neighbor reading neighbors may see it.
    structure: bool,
    /// The fields whose value changed, set or removed.
    fields: BTreeSet<String>,
    /// Whether when it was last written, or by whom, changed.
    stamps: bool,
}

impl ItemChange {
    /// What changed from `before` to `after`; an item not read before, or not read now, changed in structure.
    fn between(before: Option<&Item>, after: Option<&Item>) -> Self {
        let (Some(before), Some(after)) = (before, after) else {
            return Self {
                structure: true,
                ..Self::default()
            };
        };
        let structure = before.is_deleted() != after.is_deleted()
            || !before.links().eq(after.links())
            || before.kind() != after.kind();
        let mut fields = BTreeSet::new();
        for (name, value) in before.fields() {
            if after.field(name) != Some(value) {
                fields.insert(name.to_owned());
            }
        }
        for (name, _) in after.fields() {
            if before.field(name).is_none() {
                fields.insert(name.to_owned());
            }
        }
        let stamps = before.last_updated_at() != after.last_updated_at()
            || before.last_updated_by() != after.last_updated_by();
        Self {
            structure,
            fields,
            stamps,
        }
    }
}

/// Whether the item `id`, one link away from an item that changed by `change`, may derive differently: its kind's
/// expressions read neighbors, and what they read of one changed. Its kind is read from the index, its document never.
fn seen_by(
    view: &dyn StorageView,
    schema: &Schema,
    id: ItemId,
    change: &ItemChange,
) -> Result<bool> {
    let Some(kind) = view.kind_of(id)? else {
        return Ok(false);
    };
    let Some(rules) = schema.rules(&kind).filter(|r| r.reads_neighbors()) else {
        return Ok(false);
    };
    Ok(change.structure || rules.neighbor_reads().sees(&change.fields, change.stamps))
}

/// What deriving an item of a kind reads, beyond the item itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeriveScope {
    /// Nothing: no expression derives anything for the kind.
    Nothing,
    /// The item alone: the kind's expressions don't read `neighbors`.
    Item,
    /// The item and its neighbors: an expression reads them.
    Neighbors,
}

impl DeriveScope {
    fn of(schema: &Schema, kind: &Kind) -> Self {
        let rules = schema.rules(kind);
        if rules.is_some_and(KindRules::reads_neighbors) {
            Self::Neighbors
        } else if rules.is_some_and(|rules| !rules.is_empty()) {
            Self::Item
        } else {
            Self::Nothing
        }
    }
}

/// What the expressions derive for `item`.
fn derive(schema: &Schema, item: &Item, neighbors: &[Neighbor]) -> DerivedData {
    let mut derived = DerivedData::default();
    if let Some(rules) = schema.rules(item.kind()) {
        rules.apply(item, neighbors, &mut derived);
    }
    derived
}

#[cfg(test)]
mod database_tests;
#[cfg(test)]
mod store_tests;
#[cfg(test)]
mod tests;

/// The item, read at `schema`'s version.
fn read(view: &dyn StorageView, schema: &Schema, id: ItemId) -> Result<Option<Item>> {
    documents::load(view, id)?
        .map(|doc| schema.read(id, &doc))
        .transpose()
}

/// The items one link away, in the order of their links: outgoing first, then incoming. A link to an item this replica
/// doesn't have is left out.
fn neighbors(view: &dyn StorageView, schema: &Schema, id: ItemId) -> Result<Vec<Neighbor>> {
    let mut neighbors = Vec::new();
    for direction in [Direction::Outgoing, Direction::Incoming] {
        for edge in view.links_of(id, None, direction)? {
            // The other end; a link of the item to itself is its own neighbor either way
            let other = if edge.from == id { edge.to } else { edge.from };
            if let Some(item) = read(view, schema, other)? {
                neighbors.push(Neighbor { edge, item });
            }
        }
    }
    Ok(neighbors)
}
