# The sidedb derived data guide

How to define the data sidedb derives from a database's items (a task's open subtasks, a timeline of completions),
and the language its expressions are written in: [CEL](https://cel.dev), with every function sidedb supports and an
example of each. For the reasons behind it, see
[ADR-005](adr/ADR-005-derived-fields-as-expressions-in-the-schema.md); for the rest of the schema, the
[schema guide](SideDBSchemaGuide.md).

- [What derived data is](#what-derived-data-is)
- [Defining it](#defining-it)
- [Reading it](#reading-it)
- [Aggregates](#aggregates)
- [What an expression reads](#what-an-expression-reads)
- [What it gives](#what-it-gives)
- [The language](#the-language)
- [Functions, by type](#functions-by-type)
- [What isn't there](#what-isnt-there)
- [Checks and limits](#checks-and-limits)
- [Recipes](#recipes)
- [Things to know](#things-to-know)

## What derived data is

Two things a schema can derive for each item of a kind:
- **A derived field:** a value computed from the item and the items linked to it, such as how many of a task's
  subtasks are open. It goes into the index: a `Query` filters on it, and every item carries it
  (`Item::derived_field`, and `"derived"` in its JSON).
- **An event:** a fact with a time, such as a task completed at the time it was. Events go into the index's event
  table, which timelines and statistics are built from (`Events::list`, `Events::count`).

Neither is stored in the items. sidedb computes them again after every write and every merge, for each item that
changed and every item one link away from it, before or after: a link removed derives its former target again too.
Every replica, and every rebuild of the index, derives the same from the same items.

What that costs follows what you derive. An item of a kind that derives nothing is never derived again, however many
items link to it. One whose expressions never name `neighbors` is derived from itself alone, and only when it's
written. A kind that reads `neighbors` is derived again when what it reads of a neighbor changes: a link added or
removed, a neighbor deleted or restored, or a field it reads by name (`n.item.fields.status`, through `filter`, `map`
and the like). A sprint that counts its tasks done isn't derived again when a task's title changes. An expression that
reads when a neighbor was last written (`last_updated_at`, `last_updated_by`) sees every write to one, and one that
uses a neighbor whole (compares it, iterates its fields, picks one by a computed name) sees any change. When a sprint
is derived again it reads every task in it, so keep such fields on kinds with a modest number of links, and count or
sum many linking items with an [aggregate](#aggregates) instead, which reads only the item written.

Each is an expression in the schema, so it syncs with the database and every program that opens the database at that
version derives it, not only the application that wrote the rule.

## Defining it

**In an application's schema** (the first version), with `KindSchema::derived` for a field and `KindSchema::event`
for an event:

```rust
use sidedb::{EventRule, FieldType, KindSchema, SchemaChange};

let schema = SchemaChange::first().kind(
    "task",
    KindSchema::new()
        .field("title", FieldType::Scalar)
        .field("done", FieldType::Scalar)
        .field("completed_at", FieldType::Scalar)
        .field("owner", FieldType::Scalar)
        .link("subtask_of", ["task"])
        .derived(
            "open_subtasks",
            "size(neighbors.filter(n, n.edge.rel == 'subtask_of' && n.edge.to == item.id \
             && !n.item.deleted && !(has(n.item.fields.done) && n.item.fields.done)))",
        )
        .derived(
            "subtasks",
            "size(neighbors.filter(n, n.edge.rel == 'subtask_of' && n.edge.to == item.id && !n.item.deleted))",
        )
        .event(
            "completed",
            EventRule::new("has(item.fields.done) && item.fields.done && has(item.fields.completed_at)",
                           "item.fields.completed_at")
                .subject("item.fields.title")
                .actor("has(item.fields.owner) ? item.fields.owner : 'nobody'"),
        ),
);
```

An event has up to five expressions:

| Part | Required | What it gives |
|---|---|---|
| `when` | yes | `true` when the item has the event |
| `time` | yes | the event's time, an integer: milliseconds since the epoch, by convention |
| `subject` | no | its text, as a timeline shows it (the item's title), a string |
| `group` | no | what it is counted and filtered by (a sprint, a project), a string; indexed |
| `actor` | no | who did it, a string |

A kind has as many derived fields and events as it likes: call `derived` and `event` once for each.

**The same in JSON,** for `sidedb db create --schema` or `sidedb schema update` on a database with no schema yet: a kind's `derive` maps each derived
field to its expression, and its `events` map each event to its parts. Each field has one expression, which gives one
value: a boolean, a number or a string (a list gives no value, [What it gives](#what-it-gives)).

```json
{"kinds": {"task": {
  "fields": {"title": "scalar", "done": "scalar", "completed_at": "scalar", "owner": "scalar"},
  "links": {"subtask_of": ["task"]},
  "derive": {
    "open_subtasks": "size(neighbors.filter(n, n.edge.rel == 'subtask_of' && n.edge.to == item.id && !n.item.deleted && !(has(n.item.fields.done) && n.item.fields.done)))",
    "subtasks": "size(neighbors.filter(n, n.edge.rel == 'subtask_of' && n.edge.to == item.id && !n.item.deleted))"},
  "events": {"completed": {
    "when": "has(item.fields.done) && item.fields.done && has(item.fields.completed_at)",
    "time": "item.fields.completed_at",
    "subject": "item.fields.title",
    "actor": "has(item.fields.owner) ? item.fields.owner : 'nobody'"}}
}}}
```

**In a lens,** for a database that has a schema: `derive` with an `expression` adds a field, `add_event` an event;
`underive` and `drop_event` take them away. Each op is about one field or event; a lens holds as many ops as it needs.

```json
{"lens": [
  {"op": "derive", "kind": "task", "field": "unowned", "expression": "!has(item.fields.owner)"},
  {"op": "add_event", "kind": "task", "event": "estimated", "when": "has(item.fields.estimate)",
   "time": "0", "subject": "string(item.fields.estimate)", "group": "item.fields.sprint"}
]}
```

```rust
let lens = Lens::new()
    .derive("task", "unowned", "!has(item.fields.owner)")
    .add_event(
        "task",
        "estimated",
        EventRule::new("has(item.fields.estimate)", "0")
            .subject("string(item.fields.estimate)")
            .group("item.fields.sprint"),
    );
```

**To change one,** take it away and add it again in the same lens:

```json
{"lens": [
  {"op": "underive", "kind": "task", "field": "unowned"},
  {"op": "derive", "kind": "task", "field": "unowned", "expression": "!has(item.fields.owner) || item.fields.owner == ''"},
  {"op": "drop_event", "kind": "task", "event": "estimated"},
  {"op": "add_event", "kind": "task", "event": "estimated", "when": "has(item.fields.estimate)", "time": "0"}
]}
```

`sidedb schema update --db tasks change.json` adds such a version, and `db.schema().update(&SchemaChange::new(lens))`
does the same in a program. An application gets a new version by keeping the lens in its code, after its parent:
`SchemaChange::new(lens).parent(version)`, given to `Schema::update`, and opens the database at the version it returns
(`Database::at_schema`). The [schema guide](SideDBSchemaGuide.md#changing-the-schema) has the whole chain.

## Reading it

```rust
use std::num::NonZeroU64;
use sidedb::{Database, EventQuery, Events, Items, Query, Width};

let item = db.items().show(&[task])?.next().expect("asked for one")?;
let open = item.derived_field("open_subtasks");                    // Some(Int(1))
let ready = db.items().list(&Query::kind("task").eq("open_subtasks", 0))?;
let done = db.events().list(&EventQuery::new().kind("completed").from(start).until(end))?;
let day = Width::from_millis(NonZeroU64::new(86_400_000).unwrap());
let buckets = db.events().count(&EventQuery::new().kind("completed"), day)?;
let sprint = db.events().count(&EventQuery::new().kind("completed").group("Sprint 4"), day)?;
let sprints = db.events().count(&EventQuery::new().kind("completed").by_group(), day)?; // by group, then bucket
```

- `Item::derived_field(name)` and `Item::derived_fields()` give the item's derived fields, as the index holds them: a
  boolean as `0` or `1`. A field the expression gave no value for isn't there.
- A `Query` filters on a derived field as on an indexed one.
- `Events::list` gives a `Page` of `(item, Event)` pairs; an `EventQuery` narrows them by kind, item, actor, group and time.
- `Events::count` counts them in fixed-width time buckets, each an `EventCount`; with `EventQuery::by_group` it counts
  every group's at once, by group, then time, and leaves out events with no group. A group is indexed, so a sprint's
  counts are one query, whatever the project's size.

From the command line, an item's derived fields are in its JSON, under `"derived"`, booleans as 1 or 0:

```sh
sidedb item show --json 0190f0e0-…          # {"id":"0190f0e0-…","kind":"task",…,"derived":{"open_subtasks":1,"subtasks":2}}
sidedb item list --kind task --eq open_subtasks=0 --json
sidedb event list --kind completed --from 2026-12-01 --until 2026-12-08
sidedb event count --kind completed --width 1d --by-group
```

## Aggregates

A count or a sum over the items that link to an item, kept as a field of it: a sprint's tasks done and open, its
points ([ADR-008](adr/ADR-008-aggregates-over-linking-items.md)). A derived field over `neighbors` can count them too,
but it reads every task each time one changes; an aggregate reads only the task written.

**Its parts.** Each linking item gives a part, read from it alone: a count's part is 1 when `when` is true (or with
no `when`), a sum's is `value` when that is a number and `when` holds. sidedb keeps every item's parts in the index,
replaced at each write and merge of it, and sums the parts of the items linking to the sprint into its total. So a
task's write reads no other task, and a change two replicas made apart counts once: each replica sums its own merged
items, and nothing is synced as an increment.

```rust
use sidedb::{Aggregate, FieldType, KindSchema, SchemaChange};

let done = "has(item.fields.status) && item.fields.status == 'done'";
let schema = SchemaChange::first()
    .kind(
        "task",
        KindSchema::new()
            .field("status", FieldType::Scalar)
            .field("points", FieldType::Scalar)
            .link("in", ["sprint"]),
    )
    .kind(
        "sprint",
        KindSchema::new()
            .field("name", FieldType::Scalar)
            .aggregate("tasks", Aggregate::count("task", "in"))
            .aggregate("done", Aggregate::count("task", "in").when(done))
            .aggregate("open", Aggregate::count("task", "in").when(format!("!({done})")))
            .aggregate("points", Aggregate::sum("task", "in", "item.fields.points")),
    );
```

The same in JSON, a kind's `aggregates` by name, each a `count` or a `sum`:

```json
{"kinds": {
  "task": {"fields": {"status": "scalar", "points": "scalar"}, "links": {"in": ["sprint"]}},
  "sprint": {"fields": {"name": "scalar"}, "aggregates": {
    "tasks": {"count": {"kind": "task", "rel": "in"}},
    "done": {"count": {"kind": "task", "rel": "in", "when": "has(item.fields.status) && item.fields.status == 'done'"}},
    "open": {"count": {"kind": "task", "rel": "in", "when": "!(has(item.fields.status) && item.fields.status == 'done')"}},
    "points": {"sum": {"kind": "task", "rel": "in", "value": "item.fields.points"}}}}
}}
```

In a lens, `add_aggregate` adds one, with its `count` or `sum` as above, and `drop_aggregate` takes it away; to change
one, drop it and add it again in the same lens (`Lens::add_aggregate`, `Lens::drop_aggregate`):

```text
{"op": "add_aggregate", "kind": "sprint", "aggregate": "big", "count": {"kind": "task", "rel": "in", "when": "item.fields.points > 3"}}
{"op": "drop_aggregate", "kind": "sprint", "aggregate": "big"}
```

**Reading it** is reading a derived field: `item.derived_field("open")`, `"derived"` in the item's JSON, and
`Query::kind("sprint").eq("open", 0)` for the finished sprints (`sidedb item list --kind sprint --eq open=0`).

- **A count** is an integer. **A sum** is an integer when every part is one, a double otherwise (an integer sum too
  large for 64 bits is a double too). A sprint with no tasks has 0.
- **What counts:** items of the aggregate's kind that link to the item by its relation, not deleted. A task linked to
  one sprint twice (two replicas linking it apart leave two links) counts once. Links the sprint makes don't count.
- **A sprint arriving after its tasks** (a sync brought the tasks first) has their totals as soon as it's here.
- **Its expressions read `item`, the linking item, alone:** an aggregate whose `when` or `value` names `neighbors`
  is refused, as is one whose kind or relation the schema doesn't have, whose relation can't link to the item's kind,
  or whose name is a field's or a derived field's of the kind. A lens that drops the kind or the relation an
  aggregate counts is refused too: drop the aggregate in it first.
- **A kind renamed** carries its aggregates' kind with it; **a field renamed** doesn't rewrite an aggregate's
  expressions, as with a derived field.
- `count` and `sum` are all there is. An average is a sum and a count; a share done, two counts.
- A derived field can't read an aggregate.

## What an expression reads

Two names, and nothing else:

| Name | What it is |
|---|---|
| `item.id` | the item's ID, a string |
| `item.kind` | its kind's name, a string |
| `item.deleted` | whether it is deleted (it carries the tombstone) |
| `item.fields` | its fields, a map by the names the version has; `item.fields.title` reads one |
| `item.created_by`, `item.last_updated_by` | who wrote it first and last: `{name, email}`, `email` only when the author gave one. Not there when the item records no one: `has(item.last_updated_by) ? item.last_updated_by.name : 'nobody'` |
| `item.created_at`, `item.last_updated_at` | when, an integer of UTC milliseconds; not there when the item records none |
| `neighbors` | the items one link away, either way: a list of `{edge, item}` |
| `n.edge.rel` | a neighbor's link relation |
| `n.edge.from`, `n.edge.to` | the IDs the link goes from and to: `n.edge.from == item.id` for a link the item makes, `n.edge.to == item.id` for one made to it |
| `n.item` | the neighbor, read as `item` is |

A field reads by its type:

| Field type | Reads as |
|---|---|
| scalar | itself: a string, an integer, a double, a boolean, null, a list or a map |
| text | a string |
| list | a list |
| counter | a double |

A field the item doesn't have isn't there: reading it is an error, so test it with `has(item.fields.name)` first.

**The sample.** Every example below is shown with what it gives for this item, a task, and its two subtasks, which
link to it with `subtask_of`. A unit test (`src/expression/tests.rs`) runs every example in this guide against it.

| | `title` | `notes` (text) | `tags` (list) | `estimate` | `spent` (counter) | `done` | `priority` |
|---|---|---|---|---|---|---|---|
| `item` | `'Plan the trip'` | `'Book trains, then hotels'` | `['travel', 'home']` | `3` | `1.5` | `false` | `2` |
| a neighbor | `'Book the train'` | | | `1` | | `true` | |
| a neighbor | `'Pack'` | | | `2` | | `false` | |

## What it gives

| Result | A derived field | An event's `when` | `time` | `subject`, `group`, `actor` |
|---|---|---|---|---|
| a boolean | kept (read back as `0` or `1`) | `true` derives the event | no event | not set |
| an integer | kept | no event | the time | not set |
| an unsigned integer | kept, when it fits an integer | no event | no event | not set |
| a double | kept | no event | no event | not set |
| a string | kept | no event | no event | set |
| null, a list, a map, bytes, a type | **no value** | no event | no event | not set |
| an error | **no value** | no event | no event | not set |

An error is anything that stops an expression: a field the item lacks, read without `has()`; a division by zero; an
index past a list's end; a conversion that fails (`int('x')`); a function given the wrong types. It never stops a
write or a sync: that item just has no value for the field, or not that event.

In the tables below, *no value* means the result isn't kept: it's an error, or of a type a field can't hold.

## The language

CEL reads like an expression in most languages. Strings are in single or double quotes; `&&`, `||` and `!` are
logic; `a ? b : c` chooses. There are no statements, no variables and no loops: the list macros (`filter`, `map`,
`exists`, `all`) are how an expression goes through a list.

**Literals and fields:**

| Expression | Gives |
|---|---|
| `item.fields.title` | `'Plan the trip'` |
| `item.kind` | `'task'` |
| `item.deleted` | `false` |
| `size(item.id)` | `36` |
| `item.fields.estimate` | `3` |
| `item.fields.spent` | `1.5` |
| `item.fields.notes` | `'Book trains, then hotels'` |
| `item.fields.tags[0]` | `'travel'` |
| `item.fields['priority']` | `2` |
| `has(item.fields.due)` | `false` |
| `item.fields.due` | no value |
| `'estimate' in item.fields` | `true` |
| `size(item.fields)` | `7` |
| `"double" + 'single'` | `'doublesingle'` |
| `5u` | `5` |
| `null` | no value |
| `item.fields.tags` | no value |

**Arithmetic.** Integers and doubles don't mix: convert one first.

| Expression | Gives |
|---|---|
| `1 + 2 * 3` | `7` |
| `(1 + 2) * 3` | `9` |
| `7 / 2` | `3` |
| `7 % 2` | `1` |
| `7.0 / 2.0` | `3.5` |
| `-item.fields.estimate` | `-3` |
| `item.fields.estimate * 2` | `6` |
| `double(item.fields.estimate) + item.fields.spent` | `4.5` |
| `item.fields.estimate + item.fields.spent` | no value |
| `1 / 0` | no value |
| `9223372036854775807 + 1` | no value |

**Comparison and logic:**

| Expression | Gives |
|---|---|
| `item.fields.priority <= 2` | `true` |
| `item.fields.priority != 2` | `false` |
| `'apple' < 'banana'` | `true` |
| `item.fields.priority <= 2 && !item.fields.done` | `true` |
| `item.fields.done \|\| item.fields.priority == 1` | `false` |
| `has(item.fields.due) && item.fields.due < '2027-01-01'` | `false` |
| `[1, 2] == [1, 2]` | `true` |
| `item.fields.title != null` | `true` |

`&&` and `||` don't read their right side when the left decides, so `has(...) && ...` is safe.

**Choosing:**

| Expression | Gives |
|---|---|
| `item.fields.done ? 'done' : 'open'` | `'open'` |
| `item.fields.priority == 1 ? 'urgent' : item.fields.priority == 2 ? 'soon' : 'later'` | `'soon'` |
| `has(item.fields.due) ? item.fields.due : 'none'` | `'none'` |

**Lists and maps:**

| Expression | Gives |
|---|---|
| `'travel' in item.fields.tags` | `true` |
| `size(item.fields.tags + ['later'])` | `3` |
| `[10, 20, 30][1]` | `20` |
| `item.fields.tags[5]` | no value |
| `{'low': 3, 'high': 1}['high']` | `1` |
| `'low' in {'low': 3}` | `true` |

## Functions, by type

**Presence.** `has()` is a macro: it doesn't read the field, it tests whether it's there.

| Expression | Gives |
|---|---|
| `has(item.fields.title)` | `true` |
| `has(item.fields.due)` | `false` |
| `neighbors.exists(n, has(n.item.fields.estimate))` | `true` |

**Size,** of a string (in characters), a list, a map or bytes; as a function or a method:

| Expression | Gives |
|---|---|
| `size(item.fields.title)` | `13` |
| `item.fields.title.size()` | `13` |
| `size('héllo')` | `5` |
| `size(item.fields.tags)` | `2` |
| `size(neighbors)` | `2` |
| `size({'a': 1})` | `1` |
| `size(b'abc')` | `3` |

**Strings:**

| Expression | Gives |
|---|---|
| `item.fields.title.contains('trip')` | `true` |
| `item.fields.title.startsWith('Plan')` | `true` |
| `item.fields.title.endsWith('trip')` | `true` |
| `item.fields.notes.contains('ferry')` | `false` |
| `item.fields.title + ' (' + string(item.fields.estimate) + 'h)'` | `'Plan the trip (3h)'` |

**List macros.** Each takes a name for the entry and an expression over it:

| Macro | What it does |
|---|---|
| `list.exists(x, p)` | whether `p` is true for some entry |
| `list.all(x, p)` | whether `p` is true for every entry (`true` for an empty list) |
| `list.exists_one(x, p)` | whether `p` is true for exactly one entry; `existsOne` is the same |
| `list.filter(x, p)` | the entries for which `p` is true |
| `list.map(x, e)` | `e` for each entry |
| `list.map(x, p, e)` | `e` for each entry for which `p` is true |

| Expression | Gives |
|---|---|
| `item.fields.tags.exists(t, t == 'home')` | `true` |
| `item.fields.tags.all(t, size(t) >= 4)` | `true` |
| `item.fields.tags.exists_one(t, t.startsWith('t'))` | `true` |
| `item.fields.tags.existsOne(t, t.startsWith('x'))` | `false` |
| `size(item.fields.tags.filter(t, t != 'home'))` | `1` |
| `item.fields.tags.map(t, size(t))[0]` | `6` |
| `item.fields.tags.map(t, t.startsWith('h'), t + '!')[0]` | `'home!'` |
| `[1, 2, 3].map(x, x * 2)[2]` | `6` |
| `[].all(x, x > 0)` | `true` |
| `neighbors.exists(n, n.item.fields.done)` | `true` |
| `neighbors.all(n, n.edge.to == item.id)` | `true` |
| `size(neighbors.filter(n, !n.item.fields.done))` | `1` |
| `neighbors.map(n, n.item.fields.estimate).exists(e, e > 1)` | `true` |

On a map, the macros go through its keys: `item.fields.exists(k, k.startsWith('t'))` is `true`.

**Conversions:**

| Expression | Gives |
|---|---|
| `int('42')` | `42` |
| `int(3.9)` | `3` |
| `int(item.fields.spent)` | `1` |
| `int('x')` | no value |
| `double(item.fields.estimate) / 2.0` | `1.5` |
| `double('2.5')` | `2.5` |
| `uint(3)` | `3` |
| `string(item.fields.estimate)` | `'3'` |
| `string(1.5)` | `'1.5'` |
| `string(true)` | `'true'` |
| `string(b'abc')` | `'abc'` |
| `bool('true')` | `true` |
| `bytes('abc') == b'abc'` | `true` |

**Types.** `type()` gives a value's type, to compare with `int`, `uint`, `double`, `string`, `bool`, `bytes`,
`list`, `map` or `null_type`; `dyn()` leaves a value as it is.

| Expression | Gives |
|---|---|
| `type(item.fields.estimate) == int` | `true` |
| `type(item.fields.spent) == double` | `true` |
| `type(item.fields.tags) == list` | `true` |
| `type(item.fields) == map` | `true` |
| `dyn(1) == 1` | `true` |

**Optional values.** `.?` reads a field that may be missing as an optional, and `orValue` gives a default for one
that is:

| Expression | Gives |
|---|---|
| `item.fields.?due.orValue('none')` | `'none'` |
| `item.fields.?title.orValue('none')` | `'Plan the trip'` |
| `item.fields.?due.hasValue()` | `false` |
| `{'a': 1}[?'b'].orValue(0)` | `0` |
| `optional.of(1).value()` | `1` |
| `optional.none().or(optional.of(2)).value()` | `2` |

## What isn't there

sidedb has CEL's standard library and nothing more. An expression calling anything else is refused where the schema
is set:

| Expression | |
|---|---|
| `now()` | refused: no clock, so every replica derives the same whenever it runs |
| `timestamp('2026-12-17T00:00:00Z')` | refused: no timestamps; keep times as integers (milliseconds) |
| `duration('1h')` | refused: no durations; `3600000` is an hour in milliseconds |
| `item.fields.title.matches('^Plan')` | refused: no regular expressions; use `startsWith`, `endsWith`, `contains` |
| `item.fields.title.lowerAscii()` | refused: none of CEL's string extensions (`lowerAscii`, `upperAscii`, `split`, `join`, `replace`, `substring`, `trim`, `indexOf`, `format`) |
| `math.greatest(1, 2)` | refused: none of its math extensions |
| `sets.contains([1, 2], [1])` | refused: none of its set extensions |
| `cel.bind(x, 1, x + 1)` | refused: no bindings; repeat the sub-expression instead |
| `itme.id` | refused: only `item` and `neighbors` are known |

Some things have no function at all:
- **No sum, minimum or maximum over a list,** and no sort: `neighbors` can be counted, filtered and tested, not added
  up. A count over linked items is `size(neighbors.filter(...))`, which reads every neighbor when it's derived again.
  A sum over the items linking to an item, or a count kept without reading them, is an
  [aggregate](#aggregates). Not a counter the application moves in its writes: two replicas changing one item apart
  both move it, and it counts the change twice (the [consistency guide](SideDBConsistencyGuide.md#counting)).
- **No reading past one link.** A neighbor's neighbors aren't there. To use them, derive a field on the neighbor; but
  an expression reads its neighbors' fields, not their derived fields.

## Checks and limits

**Checked where it's set.** `Schema::update`, `Repository::create` and `sidedb schema update` (and `sidedb db create
--schema`) check every expression they set, and refuse the whole version, saying which expression and why, when one:
- doesn't compile;
- calls a function CEL's standard library doesn't have, anywhere in it (`now()`, `title.lowerAscii()`);
- reads a name that is neither `item`, `neighbors` nor CEL's own (`itme.id`). This is found by running the expression
  once for an item with no fields: a misspelt name in a branch that run doesn't take (`item.deleted ? itme.id : 0`)
  isn't caught, and gives no value when it's reached;
- is over **4,096 bytes**;
- nests brackets (`(`, `[`, `{`) more than **8** deep;
- chains operators or member reads more than **32** deep.

The refusal is `Error::ExpressionRefused` for a kind of the first version, naming the kind and the field or event,
and `Error::LensRefused` in a lens, by the operation's position:

```text
Error: schema version 045f1b1d…: the lens's operation 0 is refused: subtasks: subtasks isn't known: an expression reads item and neighbors, with CEL's standard functions
Error: schema version f2623a32…: the lens's operation 0 is refused: label: lowerAscii() isn't a function: an expression has CEL's standard functions
```

A version that has been set isn't checked again where it's read.

**Held while it runs.** Each evaluation goes at most **100,000** steps through the list macros together, and the values
it reads nest at most **16** deep. Past either, the field has no value for that item.

## Recipes

Each gives the result shown for the sample.

**Open subtasks:** the subtasks linking here that are neither done nor deleted.

```cel
size(neighbors.filter(n, n.edge.rel == 'subtask_of' && n.edge.to == item.id && !n.item.deleted && !(has(n.item.fields.done) && n.item.fields.done)))
```

On the sample: `1`.

**Progress,** as a percentage of done subtasks; `0` without subtasks, not a division by zero.

```cel
size(neighbors.filter(n, n.edge.to == item.id)) == 0 ? 0 : size(neighbors.filter(n, n.edge.to == item.id && has(n.item.fields.done) && n.item.fields.done)) * 100 / size(neighbors.filter(n, n.edge.to == item.id))
```

On the sample: `50`.

**Blocked:** a task it depends on (a `depends_on` link it makes) isn't done.

```cel
neighbors.exists(n, n.edge.rel == 'depends_on' && n.edge.from == item.id && !n.item.deleted && !(has(n.item.fields.done) && n.item.fields.done))
```

On the sample: `false`.

**A status from several fields,** for a list that groups by it:

```cel
item.fields.done ? 'done' : has(item.fields.owner) ? 'assigned' : item.fields.priority <= 2 ? 'to assign' : 'backlog'
```

On the sample: `'to assign'`.

**A label as a flag,** to filter on:

```cel
has(item.fields.tags) && 'travel' in item.fields.tags
```

On the sample: `true`.

**The largest subtask estimate under a limit:** with no `max`, test against the bound instead.

```cel
neighbors.exists(n, n.edge.to == item.id && has(n.item.fields.estimate) && n.item.fields.estimate >= 2)
```

On the sample: `true`.

**A summary line:**

```cel
item.fields.title + ': ' + string(size(neighbors.filter(n, n.edge.to == item.id && !n.item.fields.done))) + ' open'
```

On the sample: `'Plan the trip: 1 open'`.

**Events.** A completion, by whoever owns the task, in its sprint, and a task started, at the time a field records:

```json
{"lens": [
  {"op": "add_event", "kind": "task", "event": "done", "when": "has(item.fields.done) && item.fields.done && has(item.fields.completed_at)",
   "time": "item.fields.completed_at", "subject": "item.fields.title", "group": "item.fields.sprint",
   "actor": "has(item.fields.owner) ? item.fields.owner : 'nobody'"},
  {"op": "add_event", "kind": "task", "event": "started", "when": "has(item.fields.started_at)",
   "time": "item.fields.started_at"}
]}
```

A task with no sprint gets a `done` event with no group (`item.fields.sprint` gives no string): `Events::list` still
gives it, and `Events::count` by group (`EventQuery::by_group`) leaves it out.

An event follows the item: when `when` stops being true (the task reopened), the event leaves the index at the next
write. To keep a history of every time a task was done, keep the times in a list field, and derive from the item what
the timeline needs.

## Things to know

- **A rename doesn't rewrite an expression.** An expression names fields as its version has them. When a lens renames
  a field an expression reads, `underive` and `derive` it again in the same lens, with the new name.
- **A map's keys come in no fixed order.** `item.fields.exists(k, ...)` and `size(...)` don't depend on it; a list
  built from a map with `map` may be in another order on another machine. Don't let a result depend on it, such as by
  taking its first entry.
- **`neighbors` come in no promised order** either: count, filter and test them; don't index them.
- **Events are replaced whole** each time an item is derived: an expression gives what is true of the item now.
- **A schema with expressions** puts the CEL engine's version in the index's signature: a sidedb that upgrades it
  rebuilds the index once.
