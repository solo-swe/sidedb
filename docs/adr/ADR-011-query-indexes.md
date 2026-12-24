# ADR-011: Indexes the schema declares, list elements, and counts by value

- **Status:** accepted, 2026-12-24 (SDB-77, CR-69). Built: the tables and list elements (SDB-78), order
  (SDB-79), counts (SDB-80)
- **Design:** §2.4, §4.3, §6. Extends [ADR-009](ADR-009-pagination.md): a new order, paged as the others are

## Context

atm shows lists of 5,000 tasks a page at a time, and can't have sidedb do it (SDB-IN-14, SDB-IN-15):

- **Order.** `Query::order` knows the ID and the two times. atm orders by its own fields: ready first, then the priority's
  rank, then the number.
- **Lists.** A list isn't indexed, so `labels` can't be filtered on. A search finds words, not whole labels.
- **Counts.** How many tasks have each label takes a query for each label. Events have a count by group; items have none.

SQLite does all three well, given tables it can index. Today's `field_index` isn't one: it has a row for each item *and
field*, and an SQLite index covers the columns of one row. So no index can hold `ready`, `rank` and `number` together.

Two ways to store the same six fields, measured in a file with the SQLite sidedb bundles (3.55), only the IDs, the
median of 21 runs (one shared Linux machine):

| | A row per field, as today | A row per item |
|---|---|---|
| **100,000 items** | | |
| First 50 by three fields, no index for it | 57 ms | 39 ms |
| First 50 by three fields, a declared index | not possible | **0.002 ms** |
| 50 from deep in that order | not possible | **0.003 ms** |
| Two filters, the first 50 by ID | 1.1 ms | 0.04 ms |
| Count of each status | 34 ms | 3.2 ms |
| Building it, and its size | 1.6 s, 62 MiB | 0.83 s, 35 MiB |
| **10,000 items** | | |
| First 50 by three fields, no index for it | 5.0 ms | 2.2 ms |
| Count of each status | 2.7 ms | 0.29 ms |
| **A write that changes all six fields** (at 100,000) | 28 µs | 22 µs; 30 µs with three declared indexes |

The row per item is better at everything measured, declared indexes or not. A whole write through sidedb takes about 135 µs.

## Decision

1. **The schema declares an index over several fields, and SQLite keeps it.**

   ```rust
   KindSchema::new()
       .field("number", FieldType::Scalar)
       .field("rank", FieldType::Scalar)
       .derived("ready", "…")
       .index_by([SortKey::descending("ready"), "rank".into(), "number".into()])
       .index_by(["sprint", "rank", "number"])
   ```

   - A `SortKey` is a field and its direction; a name alone is ascending. A key is a scalar, a counter, a derived field
     or an aggregate. A text or a list is refused.
   - `index(field)` stays: it's what a filter on one field needs, and it orders by that field too.
   - A field named only in `index_by` can be ordered by and filtered on. It doesn't also need `index`.

2. **Each kind has a table with a row per item and a column per indexed field.** It replaces `field_index`:

   ```sql
   CREATE TABLE fields_0 (item TEXT PRIMARY KEY, deleted INTEGER NOT NULL, c0 ANY, c1 ANY, c2 ANY) STRICT, WITHOUT ROWID;
   CREATE INDEX fields_0_c1 ON fields_0 (deleted, c1, item);                      -- index("sprint")
   CREATE INDEX fields_0_i0 ON fields_0 (deleted, (c2 IS NULL), c2 DESC, (c0 IS NULL), c0, item);  -- index_by([…])
   ```

   - **No name from the schema is written into SQL.** Tables and columns are numbered, as a schema arrives by sync.
   - **The index says which column holds which field** (`field_columns`), and every statement looks it up. A handle can't work
     it out from its own schema: another handle on the file, opened at another version (`Database::at_schema`), may have
     rebuilt the index with other numbers (found building SDB-78).
   - A derived field or an aggregate is an update of its column, in the transaction that derives it, as now. So when a
     task is done, the tasks it was blocking move in the index with that same write.
   - A query without a kind reads the tables of the kinds that have the field.
   - The index's format goes up by one, and each index is rebuilt once. A schema change that alters the indexed fields
     rebuilds it too, as today.

3. **A query orders by fields, not by an index's name.**

   ```rust
   let ready = Query::kind("task").order(Order::by([SortKey::descending("ready"), "rank".into(), "number".into()]));
   let page = db.items().list(&ready.limit(50))?;
   ```

   - **Ties go by ID,** ascending.
   - **An item with no value for a key comes after those with one,** in either direction, as for the times. Null is no
     value. That is what the `IS NULL` columns above are for: SQLite alone puts them first or last by direction.
   - **Values of several types** go as SQLite orders them: numbers, then strings (by their bytes), then the lists
     and maps a scalar holds, one like another. `true` is 1.
   - **Without an index that fits, the query still runs, and sorts:** 2 ms at 10,000 items, 39 ms at 100,000. That is what
     SQLite does, and a small database never needs the index. An index fits when its keys are the order's, after any
     fields the query filters to one value.
   - **Refused** (`Error::InvalidArgument`): an order by a field with no column, as there is nothing to read; one without a
     kind; no keys, or one named twice.

4. **A page starts after the last item's keys and ID** (ADR-009, decision 2).
   - Keys in different directions can't be one row-value comparison, and written with `OR` it reads the rows before it. So
     the rest of the list is read in steps, the nearest first: the same `ready` and `rank` with a higher number, then
     the same `ready` with a higher rank, then the next `ready`, each a seek, until the page is full. Three keys take at
     most seven short statements, as items with no value are steps of their own.
   - The position's text holds the order and the last item's values, so it is as long as they are. Used with another
     order, it's refused.
   - An item whose keys change between two pages is read again or missed, as by update time (ADR-009, decision 4).

5. **Filters and an order work together three ways.** At 100,000 items, the first 50 by the three keys:

   | The query filters on | Read from | Time |
   |---|---|---|
   | A field the index begins with (`sprint`) | The index alone | 0.002 ms |
   | Anything many items match (a label 5% have) | The order's index, leaving out the others | 1.1 ms |
   | Anything few items match (a label 5 have) | The matches, then sorted | 0.003 ms |

   SQLite doesn't know which of the last two it is, and chose the second for the 5 items: 3 ms. So sidedb looks first
   whether a filter matches more than 1,000 items, which takes 0.03 ms at most, and says where to start.

6. **`index` on a list indexes its elements,** a row for each different one, in a table of their own:

   ```sql
   CREATE TABLE element_index (kind INTEGER, field INTEGER, deleted INTEGER, value ANY, item TEXT,
     PRIMARY KEY (kind, field, deleted, value, item)) STRICT, WITHOUT ROWID;
   ```

   - It's for a `FieldType::List`, and for a scalar whose value is a list: atm's labels may be either.
   - `eq("labels", "ui")` is the items with that element, whole; `is_in` those with any of several. Two `eq` on one list ask
     for both elements.
   - Elements that are strings, numbers or booleans are indexed. A map, a list or a null in the list isn't.
   - **`Query::empty(field)`** is the items with nothing there: no value, null, or an empty list. The item's row has a mark
     for a list with entries, so one holding only maps isn't empty. It works for every indexed field.
   - **`eq(field, Scalar::Null)` becomes the same question** for a scalar. Today it finds a null that was written, and not a
     field never set; with a column per field the two are one, as a derived field's already are (ADR-005).

7. **`Items::count_by` counts a query's items by a field's values,** in one statement:

   ```rust
   let query = Query::kind("task").eq("sprint", "S3");
   let labels = db.items().count_by(&CountQuery::new(query, "labels"))?;     // Page<ValueCount>
   // ValueCount { value: Some("bug"), count: 12 }, …, ValueCount { value: None, count: 40 }
   ```

   - The field is any indexed or derived one. An item counts once for each of its list's different elements, so a list's
     counts can add up to more than the items.
   - `None` is the items `empty` finds, and is last. The others are in the values' order (decision 3). A value no item has
     isn't there. An item whose value is a map, or a list of nothing but maps and lists, counts nowhere.
   - It returns a `Page`, and `CountQuery` has `limit` and `after`: a field may have a value for every item.
   - The query's filters all apply. Its order does nothing. A limit or a position in the query itself is refused, as is a
     query without a kind.
   - At 100,000 items: each status 3 ms, each label (160,000 elements) 6 ms, each label of one sprint 24 ms. At 10,000: 0.3,
     0.5 and 1.7 ms.

8. **Lenses:** `Lens::index_by(kind, keys)` and `unindex_by(kind, keys)`. A renamed field is renamed in the indexes that name
   it. Dropping a field drops them, as it drops the field's own index. A derived field or an aggregate doesn't take its indexes
   along, as a lens changes an expression by dropping and adding it: a change that leaves an index without a key is
   refused.

9. **The command mirrors it** (ADR-006):

   ```sh
   sidedb item list --kind task --order ready:desc,rank,number --limit 50
   sidedb item list --kind task --eq labels=ui --empty sprint
   sidedb item count --kind task --by labels
   ```

   `id`, `created` and `last-updated` go on naming today's orders. A field with one of those names is written `field:created`.

10. **Limits, checked where a schema is set:** 8 keys an index, 32 declared indexes a kind, and 500 indexed and derived
    fields a kind (an SQLite table has at most 2,000 columns).

### Set aside

- **Keeping `field_index`, with a table beside it for each declared index:** changes less, and stores each value twice. Filters
  and counts would stay as slow as they are.
- **One column holding all of an index's keys, encoded so that bytes sort right:** a page is then a single seek in any mix of
  directions. SQLite could no longer filter on the parts or count by them, and it saves microseconds.
- **Refusing an order no index fits:** the cost would never surprise, but a database of 200 items would need its indexes
  declared, and each new combination a new schema version.
- **Naming the index in the query:** ties every caller to the schema's indexes. As in SQL, an index can be added or dropped, and
  only the speed changes.
- **Counts ordered by how many:** a position in them moves with every write. A caller with all the counts can sort them.
- **The creation and update times as keys:** nobody asked for it yet, and `SortKey` can gain them.

## Consequences

- **For 0.6.0, what breaks:**
  - `Order` gains a case that holds keys, so it's no longer `Copy`.
  - `eq` with null also finds the items without the field (decision 6).
  - A scalar's list value, in an indexed field, now matches by its elements. It matched nothing.
  - An application's own implementation of `Items` gains `count_by`.
- **Documents and stored data don't change.** A schema version with a declared index has a lens operation 0.5 doesn't know, so
  replicas upgrade before one is set.
- **For atm:** the priority's rank is a field it writes, and its times are integers. Its other orders are declared indexes.
- **SDB-81** may keep each item's current values in the index too, so a list reads no document. That would be one more column of
  the same row, and doesn't change this design.
- **§5:** field names and values never become SQL text. A position can hold a field's value, so one put in a link shows it.
- **Tests:**
  - Order: each direction and mix; ties; no value in each key; types mixed; every page size giving the whole list; a position
    in each step; a derived key changed by another item, also between two pages; the refusals.
  - Elements: empty, one, many, repeated; maps and nulls inside; the field changed, dropped, renamed; a deleted item.
  - Counts: equal to counting the listed items by hand, for each type of field, with each filter.
  - Query plans: a fitting index is used and nothing sorted; few matches are read from the filter.
  - The benchmark gains an ordered page, a label filter and a count by label, and its writes are compared with 0.5.0's.
