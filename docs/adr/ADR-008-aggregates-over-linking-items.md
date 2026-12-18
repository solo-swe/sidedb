# ADR-008: Aggregates over the items linking to an item, kept from each one's part

- **Status:** proposed, 2026-12-18 (SDB-50, from SDB-IN-5: atm's ATM-1108 spike). Extends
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
  costs the task's own derivation plus a few indexed sums. SDB-51 builds it, with a benchmark of that write (target:
  under 1 ms, from 175) and tests that check every aggregate against a rebuild after random writes and merges, as the
  merge's property tests do.
- `count` and `sum` only. `min` and `max` are the same parts with SQL's `min` and `max`, a later addition with no
  change to this design; an average is a sum and a count.
- The index gains a table, `aggregate_parts (target, aggregate, item, value)`, and its format goes up: every index is
  rebuilt once. The documents, and so the stored data, don't change.
- The schema gains `aggregates` on a kind, in Rust (`KindSchema::aggregate`, `Aggregate`), in its JSON, and in a
  lens (`add_aggregate`, `drop_aggregate`). Like ADR-005's expressions, an aggregate names fields as its version has
  them: a lens that renames a field an aggregate reads changes the aggregate too.
- §5: aggregates' expressions are checked where the schema is set, with ADR-005's limits, and evaluated with its
  iteration budget; the parts table holds at most one row per link the index already holds. No new source of data,
  and no check loosened.
- The derived data guide gains a section on aggregates, with a recipe for a sprint's counts; the consistency guide's
  *Counting* points to it instead of to SDB-50.
