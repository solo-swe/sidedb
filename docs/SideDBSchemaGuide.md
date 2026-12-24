# The sidedb schema guide

How to define a sidedb database's schema, and how to change it later without breaking the people still on an older
version. For the reasons behind the model, see
[ADR-004](adr/ADR-004-the-schema-lives-in-the-database.md).

- [The model in one page](#the-model-in-one-page)
- [Defining the first version](#defining-the-first-version)
- [Changing the schema](#changing-the-schema)
- [Every operation](#every-operation)
- [Converting a field](#converting-a-field)
- [Derived fields and events](#derived-fields-and-events)
- [Settling concurrent writes](#settling-concurrent-writes)
- [The schema file](#the-schema-file)
- [What each reader sees](#what-each-reader-sees)
- [Errors](#errors)
- [Recommendations](#recommendations)
- [Worked examples](#worked-examples)

## The model in one page

- **A schema is a set of kinds.** A kind (`task`, `project`) has:
  - fields, each of one of four types;
  - link relations to other items;
  - the fields the index answers queries and searches on;
  - derived fields and events, which sidedb computes from the items by expressions the schema holds;
  - rules that settle two replicas' concurrent writes of a field.
- **The schema lives in the database** and syncs with it, like the items. Every clone of the database has the same
  schema.
- **The schema is a chain of versions.**
  - The first version is a set of kinds.
  - Each later version is a **lens**: a list of operations applied to the version before it (rename a field, add one,
    convert one to a list, ...).
- **Nothing is ever rewritten for a new version.** An item stays as it was written. When an application reads an
  item, sidedb translates it through the lenses into the application's version. When the application writes the item,
  sidedb writes it so that every other version still reads it.
- **Each application reads and writes at its own version.**
  - Someone still running last month's build reads the items at last month's version, including the items a newer
    build wrote, and goes on writing them.
  - The newer build reads those writes at its version.
  - Nobody has to upgrade at the same time, and no write is lost.
- **Lenses are not additive-only.** A lens may drop, rename and convert, not only add. Since nothing is rewritten, an
  older version still reads the data as it always did.

### Field types

| Type | JSON | Holds | When two replicas change it at once |
|---|---|---|---|
| `FieldType::Scalar` | `"scalar"` | one value: a string, a number, a boolean, null, or a list or map taken whole | the last writer wins, and the application is told of the concurrent write |
| `FieldType::Text` | `"text"` | text | merged character by character |
| `FieldType::List` | `"list"` | an ordered list of values | both sides' inserts are kept |
| `FieldType::Counter` | `"counter"` | a number | both sides' increments count |

Choose a type for how the field should merge, not only for what it holds:
- A title two people may edit at once is `text`.
- A status is a `scalar`: one value wins, and the conflict is reported.
- Labels two people may add at once are a `list`.

## Defining the first version

In an application, the first version is the kinds the code declares, a `SchemaChange::first()`:

```rust
use sidedb::{Database, FieldType, KindSchema, Repository, Schema, SchemaChange};

fn schema() -> SchemaChange {
    SchemaChange::first()
        .kind(
            "task",
            KindSchema::new()
                .field("title", FieldType::Text)
                .field("status", FieldType::Scalar)
                .field("labels", FieldType::List)
                .index("status")    // a Query can filter on it: a scalar, a counter or a list
                .index("labels")
                .search("title")    // Items::search finds words in it: a text, a string, or a list's strings
                .link("project", ["project"]), // a relation; its targets' kinds (none: any kind)
        )
        .kind("project", KindSchema::new().field("name", FieldType::Scalar).index("name"))
}

let db = repo.database("tasks")?;
let version = db.schema().update(&schema())?; // nothing added when the database has it already
let db = db.at_schema(&version)?;
```

- **An indexed list is found by each of its elements,** whole: `Query::kind("task").eq("labels", "ui")` is the tasks
  labeled `ui`, and not those labeled `ui-kit`. Two `eq` ask for both labels, `is_in` for any of several, and
  `empty("labels")` for the tasks with none. Its strings, numbers and booleans are elements; a map or a list in it isn't.
  A scalar field whose value is a list is indexed the same way. Use one when entries are taken out, as a `list` field
  only grows.
- **`empty("status")`** is, for any indexed field, the items with no value, null or an empty list.
- **Counts by value:** `Items::count_by(&CountQuery::new(Query::kind("task"), "labels"))` gives how many tasks have each
  label, and how many have none, with any filters the query has. It takes any indexed or derived field. In the command,
  `sidedb item count --kind task --by labels`.
- **A list in the order of your own fields:** `Query::kind("task").order(Order::by([SortKey::descending("ready"),
  "rank".into(), "number".into()]))` lists the ready tasks first, then by rank, then by number. The fields are indexed or
  derived ones: scalars, counters, derived fields and aggregates, and not lists. An item without a value for one comes
  after those with one, in either direction.
- **`.index_by([SortKey::descending("ready"), "rank".into(), "number".into()])`** declares an index for that order, so a
  page of it is read at once, wherever it starts. Without one the list is the same, and each page sorts every item: 2 ms
  or so for 10,000.
  - Put a field the list is filtered on before the others: `.index_by(["sprint", "rank"])` is for
    `.eq("sprint", "S3").order(Order::by(["rank"]))`.
  - Its fields can be filtered on too, with no `index` of their own.
- **Limits:** a kind has at most 500 indexed and derived fields and 32 of these indexes, and an index 8 fields.
- **`.search_entries("comments", "text")`** searches a list whose entries are maps, such as
  `{"text": "looks good", "author": "ada"}`: it finds words in each entry's `text`, and in none of its other values.
  `.search` on such a list finds only the entries that are strings themselves.
- **A list is searched as one text:** `bug urgent` finds an item with one label `bug` and another `urgent`. A phrase in
  quotes has to be within one entry.
- **`.derived("field", "expression")`** is a field sidedb derives from the item and its neighbors, by an expression
  in CEL, wherever the database is opened; **`.event("kind", EventRule::new(when, time))`** is an event it derives.
  See [Derived fields and events](#derived-fields-and-events).
- A derived field is kept in the index, where a `Query` filters on it, and read with `Item::derived_field`. A change
  can't write it.
- **`.resolve("field", "expression")`** settles two replicas' concurrent writes of a scalar field: the expression
  reads `item` and `values`, the values written, and gives the one to keep, or `null` to leave the clash to a
  person. See [Settling concurrent writes](#settling-concurrent-writes).
- **`Schema::update`** adds the version to the database, or nothing when the database has it already, so an
  application ensures its schema at each start. The database's next sync shares it with every clone.
- **`Database::at_schema`** opens the database at the application's version, whatever versions others add later.
- **A new database** takes its first version when it is made: `repo.create_with("tasks").schema(&schema()).build()`.

Without an application, `sidedb db create tasks --schema first.json` makes a database with its first version, and
`sidedb schema update --db tasks first.json` sets the first version of a database that has none. The file holds the
same kinds in JSON:

```json
{"kinds": {
  "task": {
    "fields": {"title": "text", "status": "scalar", "labels": "list"},
    "index": ["status", "labels"],
    "search": ["title"],
    "links": {"project": ["project"]}
  },
  "project": {"fields": {"name": "scalar"}, "index": ["name"]}
}}
```

```sh
sidedb schema update --db tasks first.json
```

A kind's JSON may have `fields`, `links`, `index`, `index_by` (each index over several fields as a list of their names,
`[["ready:desc", "rank"]]`), `search`, `search_entries` (searched lists by the key of an entry's
text, `{"comments": "text"}`), `derive` (derived fields by their expressions), `events`, `aggregates` and `resolve` (the
rules that settle concurrent writes, by field). Every one is optional, and any other key is refused.

## Changing the schema

A change is a lens. There are two ways to make one, and both give the same version.

**In the application's code:** add the lens after the kinds, and keep every earlier lens. Each is a
`SchemaChange::new(lens)` from its parent, the version the one before returned. The code holds the whole chain, from
the first version to its own, and opens the database at its own.

```rust
use sidedb::{Database, FieldType, Lens, LoroSqliteDatabase, Scalar, Schema, SchemaChange};

fn at_own_version(db: &LoroSqliteDatabase) -> sidedb::Result<LoroSqliteDatabase> {
    let v1 = db.schema().update(&schema())?;
    // Version 2
    let rename = Lens::new().rename_field("task", "status", "state");
    let v2 = db.schema().update(&SchemaChange::new(rename).parent(v1))?;
    // Version 3
    let priority = Lens::new().add_field("task", "priority", FieldType::Scalar, Some(Scalar::Int(4)));
    let v3 = db.schema().update(&SchemaChange::new(priority).parent(v2))?;
    db.at_schema(&v3)
}
```

- The build that has the new lens adds the version to the database, unless another has already, and opens the
  database at it.
- The database's next sync shares the version.
- Builds without the lens stay at their own version, and keep working.

**From the command line,** with no application: put the lens in a file, and name the database.

```json
{"lens": [{"op": "rename_field", "kind": "task", "from": "status", "to": "state"}]}
```

```sh
sidedb schema update --db tasks rename.json   # prints the new version's id; the next sync shares it
```

- The `sidedb` command reads the database at its latest version, so `sidedb item list` shows the change at once.
- An application doesn't change version this way. Its version is set in its code. A build whose code has the same lens
  from the same version gets exactly the version `schema update` added, so the two agree.
- In a program, `db.schema().update(&SchemaChange::new(lens))` does the same: a lens without a parent applies to the
  latest version.

**A version is named by its content:** 32 hex digits, a hash of the lens and the version before it. The same lens on
the same version is the same version, however it was made. Adding it twice adds nothing.

**Once added, a version can't be removed.** Versions only accumulate. To undo a change, add another lens that changes
it back: for example, rename the field back. No data was rewritten, so nothing is lost either way.

## Every operation

A lens is a list of operations, applied in order. Each one names a kind by its name in the version before it, or as an
earlier operation of the same lens left it.

| Operation | Rust | JSON |
|---|---|---|
| Add a kind | `add_kind("note")` | `{"op": "add_kind", "kind": "note"}` |
| Drop a kind | `drop_kind("note")` | `{"op": "drop_kind", "kind": "note"}` |
| Rename a kind | `rename_kind("task", "todo")` | `{"op": "rename_kind", "from": "task", "to": "todo"}` |
| Add a field | `add_field("task", "due", FieldType::Scalar, None)` | `{"op": "add_field", "kind": "task", "field": "due", "type": "scalar"}` |
| ... with a default | `add_field("task", "priority", FieldType::Scalar, Some(Scalar::Int(4)))` | `{"op": "add_field", "kind": "task", "field": "priority", "type": "scalar", "default": 4}` |
| Drop a field | `drop_field("task", "estimate", None)` | `{"op": "drop_field", "kind": "task", "field": "estimate"}` |
| ... with a backwards default | `drop_field("task", "estimate", Some(Scalar::Int(0)))` | `{"op": "drop_field", "kind": "task", "field": "estimate", "backwards_default": 0}` |
| Rename a field | `rename_field("task", "owner", "assignee")` | `{"op": "rename_field", "kind": "task", "from": "owner", "to": "assignee"}` |
| Convert a field | `convert_field("task", "owner", FieldType::List, Mapping::Wrap, Mapping::Head)` | `{"op": "convert_field", "kind": "task", "field": "owner", "type": "list", "forward": "wrap", "backward": "head"}` |
| Add a link relation | `add_link("task", "blocks", &["task"])` | `{"op": "add_link", "kind": "task", "rel": "blocks", "targets": ["task"]}` |
| Drop a link relation | `drop_link("task", "blocks")` | `{"op": "drop_link", "kind": "task", "rel": "blocks"}` |
| Index a field | `index("task", "due")` | `{"op": "index", "kind": "task", "field": "due"}` |
| Stop indexing it | `unindex("task", "due")` | `{"op": "unindex", "kind": "task", "field": "due"}` |
| Index several fields together | `index_by("task", [SortKey::descending("ready"), "rank".into()])` | `{"op": "index_by", "kind": "task", "keys": ["ready:desc", "rank"]}` |
| Stop indexing them so | `unindex_by("task", [SortKey::descending("ready"), "rank".into()])` | `{"op": "unindex_by", "kind": "task", "keys": ["ready:desc", "rank"]}` |
| Search a field | `search("task", "notes")` | `{"op": "search", "kind": "task", "field": "notes"}` |
| Search a list's entries by one of their values | `search_entries("task", "comments", "text")` | `{"op": "search_entries", "kind": "task", "field": "comments", "key": "text"}` |
| Stop searching it | `unsearch("task", "notes")` | `{"op": "unsearch", "kind": "task", "field": "notes"}` |
| Derive a field | `derive("task", "late", "item.fields.status == 'late'")` | `{"op": "derive", "kind": "task", "field": "late", "expression": "item.fields.status == 'late'"}` |
| Stop deriving it | `underive("task", "late")` | `{"op": "underive", "kind": "task", "field": "late"}` |
| Settle concurrent writes of a field | `resolve("task", "status", "values[0]")` | `{"op": "resolve", "kind": "task", "field": "status", "expression": "values[0]"}` |
| Stop settling them | `unresolve("task", "status")` | `{"op": "unresolve", "kind": "task", "field": "status"}` |
| Derive an event | `add_event("task", "estimated", EventRule::new("has(item.fields.estimate)", "0").subject("item.fields.title").group("item.fields.sprint"))` | `{"op": "add_event", "kind": "task", "event": "estimated", "when": "has(item.fields.estimate)", "time": "0", "subject": "item.fields.title", "group": "item.fields.sprint"}` |
| Stop deriving it | `drop_event("task", "estimated")` | `{"op": "drop_event", "kind": "task", "event": "estimated"}` |

What each one does, and when it is refused:

- **`add_kind`** adds a kind with no fields. Add its fields with `add_field` in the same lens.
  - Refused when the kind exists.
  - Versions before it don't have the kind: they can't query or write its items.
- **`drop_kind`:** the kind's items are no longer seen at this version. Their data stays, and versions before it still
  read them.
  - Refused when there is no such kind.
- **`rename_kind`:** the same items, under the new name. Links whose targets name the kind follow the rename.
  - Refused when there is no such kind, or the new name is taken.
- **`add_field`** adds a field.
  - **`default`** (scalars only): what an item without the field reads, at this version and every later one.
  - Refused when the field exists, or when a default is given for a field that isn't a scalar.
- **`drop_field`:** the field is no longer seen at this version, and it leaves the index and the search. Its data stays.
  - Versions before it still read the field as it last was.
  - **`backwards_default`** (scalars only): what those versions read for an item that was never given the field (an
    item created at this version or a later one).
  - Refused when there is no such field, or when a backwards default is given for a field that isn't a scalar.
- **`index_by`** and **`unindex_by`** change only what the index keeps, as `index` does. An index is named by its keys, in
  their order and directions.
  - Refused when the kind has that index already, or (for `unindex_by`) hasn't.
  - The change is refused when a key of an index isn't a scalar, a counter, a derived field or an aggregate once the
    whole lens is applied. So to stop deriving a field, or make it a list, `unindex_by` its indexes in the same lens.
    `drop_field` takes them with it.
  - A sidedb before 0.6 can't read a version with `index_by`: it reads the database, and doesn't write to it.
- **`rename_field`:** the same data, under the new name. Being indexed or searched follows the rename.
  - Refused when there is no such field, or the new name is taken.
- **`convert_field`** changes the field's type, with a mapping each way. See [Converting a field](#converting-a-field).
- **`add_link`:** a new link relation. `targets` are the kinds a target may be; none means any kind.
  - Refused when the relation exists.
- **`drop_link`:** the relation can't be written any more. Links already made stay, and read as before.
  - Refused when there is no such relation.
- **`index`, `search`, `search_entries`, `derive`** and their reverses change only what the index keeps. No translation
  is involved. A database opened at the new version rebuilds its index.
  - `index`, `search` and `search_entries` are refused for a field the kind doesn't have; `derive` names a derived
    field, which isn't one of the kind's fields. `search_entries` is refused for a text or a counter too, which has no
    entries.
  - Refused when the field is already so, or (for a reverse) isn't. A field is searched one way: to change the key, or
    go from `search` to `search_entries`, `unsearch` it first in the same lens.
  - A sidedb before 0.5 can't read a version with `search_entries`: it reads the database, and doesn't write to it.
  - `derive` with an `expression` is refused when the expression is (see
    [Derived fields and events](#derived-fields-and-events)). To change an expression, `underive` the field and
    `derive` it again in the same lens.
- **`add_event`** derives an event: `when`, `time`, and optionally `subject`, `group` and `actor`, each an
  expression.
  - Refused when the kind has an event of that name, or one of its expressions is refused. To change one, `drop_event`
    it and add it again in the same lens.
- **`drop_event`:** sidedb no longer derives the event, and the events of it already derived leave the index.
  - Refused when the kind has no such event.

**A name used before gets new storage.** Dropping a field or a kind and adding it back under the same name gives a
new, empty field or kind: the old data doesn't come back. The new one is kept apart, under the name and the version
(`estimate~15cc4074`), so the two never mix. To keep data under a new name, rename it instead of dropping it.

## Converting a field

`convert_field` changes a field's type. It takes two mappings:
- **`forward`** turns a value of the old type into the new type;
- **`backward`** turns a value of the new type back.

Readers on either side of the version then read each other's writes.

| From | To | `forward` | `backward` | What each side reads |
|---|---|---|---|---|
| scalar | list | `wrap` | `head` | an older value reads as a list of one; a newer list reads as its first entry (none for an empty list) |
| list | scalar | `head` | `wrap` | the other way round |
| scalar | scalar | a table | a table | each value as the table pairs it; a value the table doesn't list stays as it is |

A table is a list of `[from, to]` pairs:

```json
{"lens": [{"op": "convert_field", "kind": "task", "field": "status", "type": "scalar",
           "forward": {"table": [["todo", "open"], ["done", "closed"]]},
           "backward": {"table": [["open", "todo"], ["closed", "done"]]}}]}
```

```rust
let lens = Lens::new().convert_field(
    "task",
    "status",
    FieldType::Scalar,
    Mapping::Table(vec![(Scalar::from("todo"), Scalar::from("open")), (Scalar::from("done"), Scalar::from("closed"))]),
    Mapping::Table(vec![(Scalar::from("open"), Scalar::from("todo")), (Scalar::from("closed"), Scalar::from("done"))]),
);
```

**Text and counter fields can't be converted.** No mapping keeps how they merge: a text merged character by character,
or increments counted from both sides. To change one, add a new field and drop the old one, or move the data in the
application.

**Which write wins.** When an older and a newer version both write a converted field, the last write wins, as for any
scalar:
- An older build sets the owner to `"cy"`. The newer build then reads `["cy"]`.
- The newer build then adds `"dee"`. The older build reads `"cy"`, the list's first entry.

A field may be converted more than once, and every version on the way still reads it.

## Derived fields and events

A derived field is a value sidedb computes from an item and the items linked to it: how many of a task's subtasks
are open, whether it is overdue. An event is a fact a timeline is built from: a task completed, at the time it was.
Both are kept in the index, never in the items, and computed again whenever the item or an item linked to it
changes. For the reasons, see [ADR-005](adr/ADR-005-derived-fields-as-expressions-in-the-schema.md).

The schema holds them as expressions in [CEL](https://cel.dev), so sidedb computes them itself, wherever the database
is opened: in every application, and in the `sidedb` command.

```rust
use sidedb::{EventRule, FieldType, KindSchema, SchemaChange};

let open_subtasks = "size(neighbors.filter(n, n.edge.rel == 'subtask_of' && n.edge.to == item.id \
    && !n.item.deleted && !(has(n.item.fields.done) && n.item.fields.done)))";
let schema = SchemaChange::first().kind(
    "task",
    KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("done", FieldType::Scalar)
        .field("completed_at", FieldType::Scalar)
        .link("subtask_of", ["task"])
        .derived("open_subtasks", open_subtasks)
        .event(
            "completed",
            EventRule::new("!item.deleted && has(item.fields.done) && item.fields.done && has(item.fields.completed_at)",
                           "item.fields.completed_at")
                .subject("item.fields.title"),
        ),
);
```

```json
{"kinds": {"task": {
  "fields": {"title": "scalar", "done": "scalar", "completed_at": "scalar"},
  "links": {"subtask_of": ["task"]},
  "derive": {"open_subtasks": "size(neighbors.filter(n, n.edge.rel == 'subtask_of' && n.edge.to == item.id && !n.item.deleted && !(has(n.item.fields.done) && n.item.fields.done)))"},
  "events": {"completed": {
    "when": "!item.deleted && has(item.fields.done) && item.fields.done && has(item.fields.completed_at)",
    "time": "item.fields.completed_at",
    "subject": "item.fields.title"}}
}}}
```

To add one to a schema that has a version already, use a lens:

```json
{"lens": [{"op": "derive", "kind": "task", "field": "unowned", "expression": "!has(item.fields.owner)"},
          {"op": "add_event", "kind": "task", "event": "estimated", "when": "has(item.fields.estimate)",
           "time": "0", "actor": "has(item.fields.owner) ? item.fields.owner : 'nobody'"}]}
```

An expression reads `item` (its `id`, `kind`, `deleted` and `fields`, by the names the version has) and `neighbors`,
the items one link away with their links. A derived field keeps a boolean, a number or a string; an event is derived
when `when` is true, at `time`, an integer. `Schema::update` and `sidedb schema update` check every expression they
set, and refuse the version with `ExpressionRefused` or `LensRefused`, saying which expression and why. An item's
derived fields are in its JSON, under `"derived"` (`sidedb item show --json`).

**[The derived data guide](SideDBDerivedDataGuide.md)** has the rest: what an expression reads and gives, the
language and every function sidedb supports, each with an example, what isn't there, the checks and limits, and
recipes.

**A rename doesn't rewrite an expression.** An expression names fields as its version has them. When a lens renames a
field an expression reads, `underive` and `derive` the field again in the same lens, with the new name.

## Settling concurrent writes

Two replicas that write the same scalar field before they sync clash: the merge keeps one of the values, the same on
every replica, and every replica lists the clash (`Database::clashes`, `sidedb clash list`) with each value and who wrote
it, until someone settles it. A rule in the schema can settle it instead, by the application's own logic, wherever the
database is opened:

```rust
let task = KindSchema::new()
    .field("status", FieldType::Scalar)
    // The status further along wins; any other clash is left to a person
    .resolve("status", "'done' in values ? 'done' : null");
```

```json
{"kinds": {"task": {"fields": {"status": "scalar"},
                    "resolve": {"status": "'done' in values ? 'done' : null"}}}}
```

- The rule reads `item`, as a derived field's expression does, and `values`: the values the sides wrote, two or more, set
  ones only, each once, in one order on every replica (by type, then a number by its value and a string by its bytes).
  With one side unset, or two that agree against an unset one, `values` has one entry.
- **It chooses** by giving one of `values`; the replica that finds the clash writes that value as its own change, in
  the sync that found it, and the sync pushes it. It's written also when the merge kept that value already: only a
  write settles the clash for every replica.
- **It declines** by giving `null`, or anything that isn't one of `values`: the clash is left listed.
- **A rule added later** settles an older clash the next time a sync pulls its item.
- A clash between two such settling writes (two replicas whose rules disagree) is never settled by a rule: it is
  listed for a person, so replicas never settle each other's choices back and forth.
- `resolve` is refused for a field the kind doesn't have, or one that isn't a scalar. A lens adds one with `resolve`
  and removes it with `unresolve`. A rename takes the rule with the field (its expression isn't rewritten); dropping
  the field, or converting it to another type than a scalar, drops its rule.

## The schema file

`sidedb schema update <file>` takes one JSON object, at most 64 KiB, in one of two forms; `sidedb db create <name>
--schema <file>` takes the first. In a program, `SchemaChange::from_json` reads the same file.

**The first version,** for a database with no schema yet:

```json
{"kinds": {"task": {"fields": {"title": "text"}}}}
```

**A lens:**

```json
{"lens": [{"op": "add_field", "kind": "task", "field": "due", "type": "scalar"}]}
```

A lens may also carry:

- **`kinds`:** the kinds the lens must lead to. The change is refused if the lens leads elsewhere, so you can check a
  long lens against the schema you meant.

  ```json
  {"lens": [{"op": "rename_field", "kind": "task", "from": "title", "to": "name"}],
   "kinds": {"task": {"fields": {"name": "text"}}}}
  ```

- **`parent`:** the version the lens starts from. It is needed only when the database has several latest versions
  (see [Errors](#errors)).

  ```json
  {"parent": "15cc40745cd86cf0c393595694262d50",
   "lens": [{"op": "add_field", "kind": "task", "field": "due", "type": "scalar"}]}
  ```

Any other key is refused, and so is a file that is neither form.

## What each reader sees

- **An application** reads and writes at the version it opens the database at (`Database::at_schema`), whatever
  version wrote an item.
  - An item written at a newer version reads at the application's version: its fields renamed back, converted back,
    defaulted.
  - A field the application doesn't know is left as it is when the application writes the item.
  - `Database::show` gives the version the database reads and writes at (`DatabaseInfo::schema_version`).
  - `Item::schema_version()` is the version an item was last written at.
- **A newer version's items.** `Schema::list` gives every version the database keeps, the latest ones marked `head`.
  A version the application's code doesn't declare is a newer build's, and an item whose `schema_version()` is one was
  written by it. The application can say so ("2 items were changed by a newer version of this application: update it
  to see all of them"), so a person on an old build knows to upgrade.
- **The `sidedb` command** reads at the database's latest version, or at an older one with `--schema-version <V>`.
  `sidedb schema show` and `Schema::show` give a version's kinds in full, the latest by default.

## Errors

| Error | When | What to do |
|---|---|---|
| `LensRefused { version, op, reason }` | a lens doesn't apply to the version before it (`op` is the operation's position, from 0) | fix the operation named |
| `ExpressionRefused { kind, name, reason }` | an expression of a first version's kinds is refused (a lens's is a `LensRefused`) | fix the expression named |
| `SchemaMismatch` | a lens given with `kinds` leads elsewhere | fix the lens or the kinds |
| `SchemaChangeRefused` | a first version for a database that has another one; or a lens for one that has none | start from the database's first version and change it with lenses; or give the kinds first |
| `SeveralSchemaHeads` | two clones each added a version concurrently, so the database has several latest versions, and the change names no `parent` | give `parent`: the error lists the latest versions |
| `UnknownSchemaVersion` | the `parent` isn't in the database | check the version |
| `MalformedSchema` | the file isn't a schema change, or is over 64 KiB | fix the file |
| `UnreadableSchema(n)` | the database holds `n` versions this sidedb can't read (a later sidedb's operation, a version written before a format change this sidedb doesn't read, or a damaged one) | upgrade sidedb; for a database written before a format change (before 1.0), create it again; until then it reads and never writes |

## Recommendations

- **Change by small lenses, one release each.** A lens per release keeps each version easy to read, and easy to undo
  with another.
- **Rename rather than drop and re-add.** A rename keeps the data. A field dropped and added back under the same name
  starts empty.
- **Give an added scalar a default when items need a value.** Every item written before the field existed then reads
  it. Without one, an item without the field has none.
- **Give a dropped scalar a backwards default when older builds need a value.** Items created after the drop never
  have the field, and older builds read the default for them.
- **Settle a clash by a rule only where one value is plainly right** (a status further along, a later date). Leave
  the rest listed, and show them to the people who can decide.
- **Choose a field's type for how it merges.** It is hard to change later: text and counters can't be converted.
- **Keep every lens in the application's code**, in order, from the first version. Never edit a lens that has shipped:
  that is another version, and the old one stays in the database.
- **Make the change in code or with `schema update`, the same lens.** Either gives the same version. Use `schema
  update` for a database you share with applications you don't build, or with none.
- **Check a long lens with `kinds`** in the schema file.
- **Keep a copy before a big change:** `sidedb item list --json > before.json`. Nothing is rewritten, but a readable
  copy of what was there costs little.
- **Tell people on old builds.** When `Schema::list` holds a version the code doesn't declare, say so, so they upgrade.

## Worked examples

### One owner becomes several, and a priority

Version 1 gives a task one owner. Version 2 lets it have several, and adds a priority. Some people upgrade today, some
next week.

```rust
// version_1: the VersionId Schema::update returned for the first version
let version_2 = SchemaChange::new(
    Lens::new()
        // One owner becomes a list of them: an owner reads as a list of one, a list as its first owner
        .convert_field("task", "owner", FieldType::List, Mapping::Wrap, Mapping::Head)
        .rename_field("task", "owner", "owners")
        .add_field("task", "priority", FieldType::Scalar, Some(Scalar::Int(4))),
)
.parent(version_1);
let db = db.at_schema(&db.schema().update(&version_2)?)?;
```

```json
{"lens": [
  {"op": "convert_field", "kind": "task", "field": "owner", "type": "list", "forward": "wrap", "backward": "head"},
  {"op": "rename_field", "kind": "task", "from": "owner", "to": "owners"},
  {"op": "add_field", "kind": "task", "field": "priority", "type": "scalar", "default": 4}
]}
```

What happens, machine by machine:
- **Alice upgrades her laptop.**
  - Opening the database at version 2 rewrites nothing. Every task reads at version 2 as it is, and the index
    answers by version 2's names.
  - Her build adds version 2 to the database when it starts, and the next sync shares it.
- **Her desktop still runs version 1.** It reads every task at version 1, those the laptop wrote too, and goes on
  writing them. It sets the owner, the only shape it knows, and the laptop reads that owner as a list of one.
- **The laptop adds a second owner,** and the desktop reads the first. No write of either is lost, and both machines
  converge.
- **Tasks written before version 2** read a priority of 4 on the laptop.

### Renaming a status's values

Version 3 calls `todo` and `done` `open` and `closed`. Older builds keep their words:

```json
{"lens": [{"op": "convert_field", "kind": "task", "field": "status", "type": "scalar",
           "forward": {"table": [["todo", "open"], ["done", "closed"]]},
           "backward": {"table": [["open", "todo"], ["closed", "done"]]}}]}
```

A value only one side knows, such as a newer build's `"blocked"`, stays as it is in both directions.

### Retiring a field

Version 4 stops tracking estimates. Older builds expect a number, so tasks created from now on read 0 there:

```json
{"lens": [{"op": "drop_field", "kind": "task", "field": "estimate", "backwards_default": 0}]}
```

Estimates already written stay in the data, and older builds still read them.

### A new kind, linked from the old one

```json
{"lens": [
  {"op": "add_kind", "kind": "milestone"},
  {"op": "add_field", "kind": "milestone", "field": "name", "type": "scalar"},
  {"op": "add_field", "kind": "milestone", "field": "due", "type": "scalar"},
  {"op": "index", "kind": "milestone", "field": "due"},
  {"op": "add_link", "kind": "task", "rel": "milestone", "targets": ["milestone"]}
]}
```

Older builds don't have the milestone kind or the new relation, so they can't create a milestone or write the link.
