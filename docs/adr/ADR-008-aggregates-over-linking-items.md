# ADR-008: Aggregates over the items linking to an item, kept from each one's part

- **Status:** accepted, 2026-12-18 (SDB-50, from SDB-IN-5: atm's ATM-1108 spike; decided by Hakan in CR-46); built in
  SDB-51. Extends
  [ADR-005](ADR-005-derived-fields-as-expressions-in-the-schema.md)
- **Design:** §2.5, §5, §6, §8 decision 11

## Context

An application shows counts over the items that link to an item, and filters by them: atm shows each sprint's tasks
to do, in progress, done and skipped on every page, and lists the finished sprints (none open). It wants them as
cheap to read as a field, as cheap to keep as a write, and right on every replica.

What sidedb offers today, and where each falls short:
- **A derived field over `neighbors`** (ADR-005): right on every replica, read from the index and queryable. But
  deriving it reads every neighbor's document. Since SDB-43 and SDB-44, a task's write derives its sprint again only
  when the sprint reads what the write changed. A status change is exactly that, so a sprint of 2,000 tasks still
  loads 2,000 documents at each one: 175 ms a write in atm's spike (its section 10).
- **A `Counter` the application moves** in the task's transaction: fast to read, and wrong as soon as two replicas
  change the same task apart: both move the counter, and the increments add up (the spike's section 13; the
  consistency guide's *Counting*). A recount on each replica doubles its correction the same way.
- **An event on each task, counted with `Events::count`:** right, and 1.1 ms for every sprint's counts at once. But an
  event needs a time, its count isn't a field of the sprint, and a `Query` can't filter sprints by it.
- **A derived expression can't read its own earlier value,** so it can't keep a count by itself.

What a count over the linking items needs is that each linking item's part depends on that item alone: then a write
changes only the parts of the item written, and the total follows from the parts, with no other document read.

## Decision

1. **An aggregate is declared on the kind that is linked to** (the sprint), over the items of one kind that link to
   it by one relation (tasks, by `in`), with CEL expressions over the linking item:

   ```rust
   KindSchema::new()
       .aggregate("done", Aggregate::count("task", "in").when("item.fields.status == 'done'"))
       .aggregate("open", Aggregate::count("task", "in").when("!(item.fields.status in ['done', 'skipped'])"))
       .aggregate("points", Aggregate::sum("task", "in", "item.fields.points"))
   ```

   ```json
   {"aggregates": {"done":   {"count": {"kind": "task", "rel": "in", "when": "item.fields.status == 'done'"}},
                   "points": {"sum":   {"kind": "task", "rel": "in", "value": "item.fields.points"}}}}
   ```

   A lens adds one (`add_aggregate`) and drops one (`drop_aggregate`); changing one is dropping and adding it in the
   same lens, as with a derived field. Like a derived field, an aggregate is the target kind's, named in the same
   space as its fields and derived fields.

2. **Its expressions read the linking item alone:** `when` (count and sum, optional) and `value` (sum) read `item`,
   never `neighbors`. `Schema::update` refuses an aggregate whose expression reads `neighbors`, whose kind or relation
   the schema doesn't have, or whose relation can't link that kind to the target kind (`KindSchema::link`), with the
   limits of ADR-005 for each expression. That is what makes it cheap: a linking item's part depends on nothing
   else.

3. **Each linking item's part is kept in the index,** one row per item, target and aggregate, in a new table
   (`aggregate_parts`). A part is written when its item is derived, like its events: the item's rows are replaced
   whole after every write and merge of it, and in every rebuild.
   - A count's part is 1 when `when` is true (or absent), a sum's is `value` when it is a number and `when` holds;
     anything else is no part, as a derived field's null is no value.
   - **One part per linking item and target,** however many links of the relation it has to the target: two replicas
     linking the same task to the same sprint apart leave two links (each has its own `LinkId`), and the task counts
     once.
   - A deleted item has no parts. A link to an item this replica doesn't have yet keeps its part, so the total is right
     when the target arrives.
   - Only the linking item's own links count: an aggregate is over the items that link *to* the target, never over
     those the target links to.

4. **The total is computed from the parts, in SQL, and written as the target's derived field.** After the parts of
   the items a write or a merge derived are replaced, each target whose parts changed (those the items linked to
   before or link to now) has its totals summed again from the parts table's index (`target, aggregate`) and written
   into the index's field table. A target derived for itself has its totals written too, 0 when it has no parts, so a
   sprint with no tasks has `open = 0`.
   - **No document beyond the written item's is read:** a sprint's 2,000 parts are an indexed sum of 2,000 rows, not
     2,000 documents loaded.
   - **Never synced, never an increment:** the parts come from each replica's merged items, so a task two replicas
     changed apart has one part after the merge, and counts once.
   - **The same on every replica, and in every rebuild:** a total is the sum of the same parts, in the index's order.
     A count is an integer; a sum is an integer when every part is one, and a double otherwise.
   - **Rebuilt from scratch** whenever the index is: the schema's version (an aggregate added, dropped or changed is a
     new version) and sidedb's index format are in the index's signature, and a rebuild derives every item again.

5. **Read and queried like a derived field:** `Item::derived_field("open")`, `"derived"` in an item's JSON,
   `Query::eq("open", 0)` for the finished sprints, and the `sidedb` command's item list the same way. A derived field's expression
   doesn't read aggregates (now): an aggregate is a field of its own, and filtering on it needs no expression.

6. **It fits SDB-43's narrower derivation:** a task's write derives the task, which replaces its parts, and updates
   its sprint's totals in SQL; the sprint is derived again only if one of its own derived fields reads what the write
   changed, never for an aggregate. A sprint that holds aggregates and nothing else is never loaded by a task's write.

### How it is built

Today, in `store::derive::refresh`, a task's status change derives the task, then finds the sprint among its neighbors
(the sprint's expressions read `status`), and derives the sprint: it loads each of the sprint's 2,000 neighbors' Loro
documents from SQLite, decodes each, reads it at the schema's version into an `Item`, and runs the CEL filter over the
2,000 of them. The cost is in the documents: decoding and reading one is about 10 µs.

With aggregates, the same write runs this, in its transaction:

1. **The task is derived, as today** (it's the item written). Its kind contributes to aggregates, so its part
   expressions run too, over the `Item` already read: one CEL evaluation each, a few microseconds.
2. **Its parts are replaced:** the targets it had parts for are read from `aggregate_parts` (by item), its rows deleted,
   and its new parts inserted, for the targets its links name now. A handful of rows.
3. **The totals of the targets whose parts changed are summed again,** in SQL, from the table's key,
   `(target, kind, aggregate, item)`, which holds each part's value beside it (`WITHOUT ROWID`):
   `SELECT count(*)` or `sum(value) ... WHERE target = ? AND kind = ? AND aggregate = ?`. SQLite reads the key's
   entries, one per part, without loading a document or building a Rust value per row. The target's kind is in the
   key so that two kinds' aggregates of one name never share parts.
4. **Each total is written into `field_index`,** as a derived field's value, one row per target and aggregate.

The sprint is never read, nor are its other tasks. A rebuild runs step 1 and 2 for every item, then sums each
target's totals once.

The parts table also makes a constant-cost total possible later: the part a write replaces is read from the table, so
the difference applied (`total += new - old`) is exact, unlike a difference computed from a document's earlier state
(*Set aside*). It is left out at first, for the float order and because step 3 is cheap; SDB-51's benchmark decides.

### What it costs

Measured on Linux (`cargo bench --bench index`, a sprint of 2,000 tasks, one shared machine; two runs, before and
after SDB-51 built it):

| A task's status change, in a sprint of 2,000 | Before | After |
|---|---|---|
| The sprint derives nothing | 0.86 ms | 0.92 ms |
| The sprint counts its done tasks over `neighbors` | 21 ms | 28 ms |
| The sprint keeps five counts by status, as aggregates | | **1.17 ms** |

The first line is the floor: the task's own write, its index rows and its own derivation, which aggregates keep. What
five aggregates add to it, steps 1 to 4 (five part expressions, a few row writes, five indexed sums over the sprint's
2,000 parts), is about 0.25 ms. **A status change costs about 24 times less than one count over `neighbors`**, within
the 1.5 ms SDB-51 aimed at; in atm's spike's setup, 175 ms would be a few. The two runs differ by the machine's load,
not by a change: the two runs of today's cases moved together.

How each cost grows:
- **A write, today:** with the number of the target's linking items, in documents loaded (O(n) decodes).
- **A write, with aggregates:** with the number of its targets' parts, in index entries summed (O(n), each far
  cheaper than a decode), and constant with the difference applied, if it's added.
- **A read:** the same as a derived field, one row of `field_index`, in both.
- **Storage:** one row per linking item, target and aggregate: atm's 2,000 tasks with four counts each are 8,000 rows,
  a few hundred KiB.
- **A rebuild:** each item's parts as it's derived, then each target's totals summed once.

### Which aggregates, and adding one

An aggregate has two halves: **a part**, from each linking item, and **a combination** of the parts into the total.

- **The part is the application's, in CEL:** `when` and `value` are any expression over the linking item, so what is
  counted or summed is the application's choice entirely.
- **The combination is sidedb's, one of a fixed list,** each an SQL aggregate over the parts: `count` and `sum` first.
  `min`, `max` and `avg` are the same table with SQLite's `min`, `max` and `avg`: adding one is a variant of the
  `Aggregate` enum, its name in the schema's JSON, and its SQL function, with nothing else changed. A combination is
  added when an application needs it, not before.
- **Why these:** a count and a sum are what the use case asks (a sprint's tasks by status, its points), and they are
  the two from which the others common in dashboards (an average, a share done) are computed.

**Why not a combination written in CEL by the application or a `sidedb` user:**
- CEL has no fold: it can count and filter a list, but not sum one or carry a value through it (the derived data
  guide's *What isn't there*). A combination in CEL would need a function sidedb adds.
- Such a combination would be evaluated over every part at every write: all 2,000 parts read into CEL values and
  run through the expression, within the evaluation budget of 100,000 steps, which caps how many parts it can take.
  That is the cost of today's derived field again, less the decoding.
- An arbitrary combination isn't independent of order, as a sum is: every replica would have to read the parts in
  one fixed order to agree.

Each is solvable (a `fold` function, the parts read in the item IDs' order), so a CEL combination, reading `parts` in
a fixed order, is a possible later addition, at the cost of a derived field over the parts. This ADR doesn't add it:
no use case needs it yet, and the fixed list covers the ones known.

### Set aside

- **Applying each write's difference to a stored total** (the inbox item's wording: the part before and after
  compared, the difference added): the same cost, but the total is then right only if every difference was applied
  exactly once. Two links to one target, a target that arrives after its tasks, an item whose earlier part the store
  can't read (a newer schema's write, a trim) or a bug each leave a total wrong for good, with nothing to correct it
  short of a rebuild; and a sum of doubles applied in each replica's order differs in its last bits between replicas.
  Keeping the parts makes the total a function of the items, as everything derived is.
- **A derived field over `neighbors`, made cheaper** (caching neighbors' values): it still reads what every neighbor
  holds, and the cache is a second copy of the parts with none of their simplicity.
- **Events and `Events::count`:** right, and kept, but not a field: no `Query` filters on them.
- **An increment synced as a `Counter`:** wrong by construction for counts of state (Context).

## Consequences

- atm reads a sprint's counts as fields, filters sprints by them, and a status change under a sprint of 2,000 tasks
  costs the task's own derivation plus an indexed sum (*What it costs*). SDB-51 built it, with that case in the
  benchmark and tests that check every aggregate against a rebuild after random writes and merges, as the merge's
  property tests do.
- `count` and `sum` first; `min`, `max` and `avg` are each a variant and an SQL function away (*Which aggregates*).
- The index gains a table, `aggregate_parts (target, kind, aggregate, item, value)`, and its format goes up: every
  index is rebuilt once. The documents, and so the stored data, don't change.
- A sum's parts come from remote data, and SQLite's integer `sum` fails on an overflow: an integer sum too large for
  64 bits is summed again as a double (`total`), so no write fails for it.
- The schema gains `aggregates` on a kind, in Rust (`KindSchema::aggregate`, `Aggregate`), in its JSON, and in a
  lens (`add_aggregate`, `drop_aggregate`). Like ADR-005's expressions, an aggregate names fields as its version has
  them: a lens that renames a field an aggregate reads changes the aggregate too.
- §5: aggregates' expressions are checked where the schema is set, with ADR-005's limits, and evaluated with its
  iteration budget; the parts table holds at most one row per link the index already holds. No new source of data,
  and no check loosened.
- The derived data guide has a section on aggregates, with a sprint's counts; the consistency guide's *Counting*
  points to it.
