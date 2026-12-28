# The sidedb consistency guide: what you get from a local-first database

You know MySQL, RDS or DynamoDB: one database that every client reaches over the network, which decides what is true.
sidedb is different. Every device holds its own copy of the database, reads and writes it with no network, and syncs
with the others when it can. This page says what that buys you, what it costs, and how to design for it.

- [The short version](#the-short-version)
- [Writes merge, and every copy ends the same](#writes-merge-and-every-copy-ends-the-same)
- [Transactions are local](#transactions-are-local)
- [Claiming something, without a lock](#claiming-something-without-a-lock)
- [No uniqueness across devices](#no-uniqueness-across-devices)
- [Counting](#counting)
- [Reads are local and eventually consistent](#reads-are-local-and-eventually-consistent)
- [Concepts side by side](#concepts-side-by-side)

## The short version

| sidedb promises | sidedb can't promise |
|---|---|
| A read or a write never waits for the network, and works offline | That another device sees a write by any deadline |
| Every write is kept: two devices' changes merge, none is lost | That an invariant over two fields, or two items, holds after a merge |
| Every copy that has seen the same changes holds the same data, whatever order they arrived in | A unique value across devices |
| A write is atomic on its device: all of a transaction, or none | A transaction across devices, or a lock |
| What each copy derives (derived fields, events) is the same on every copy | A counter of state that two devices both counted, counted once |

## Writes merge, and every copy ends the same

Each item is a CRDT document ([Loro](https://loro.dev)). A sync never asks "who was first?" and never rejects a
write: it merges both sides' changes, and the merge is the same whatever order the changes arrive in, however often
they arrive. Two copies that have seen the same changes hold the same items. This is **convergence**, and it's
sidedb's main promise.

How a field merges depends on its type (`FieldType`, set in the schema). Say two devices, A and B, edit the same task
offline, then sync:

| Field type | A writes | B writes | After the sync, on both |
|---|---|---|---|
| Scalar (`title`) | `"Sign-in page"` | `"Login page"` | One of the two, the same on both: Loro's choice, the later Lamport time then the higher peer. Every copy lists the clash (`Database::clashes`) until a rule in the schema or a person settles it (below) |
| Text (`description`) | adds "Uses OAuth." at the end | fixes a typo at the start | Both edits: merged character by character |
| List (`comments`) | pushes "LGTM" | pushes "Needs a test" | Both entries, in one order, the same on both |
| Link (`blocks`) | links to item X | links to item Y | Both links: each has its own `LinkId` |
| Counter (`views`) | increments by 1 | increments by 2 | 3 more than before: increments add up |
| The item itself | deletes it | edits its title | Deleted, with B's title: a deletion is a tombstone, and merges like any field. `Items::restore` brings it back with every edit |

**A scalar clash is resolved for you, arbitrarily, unless you say how.** A rule in the schema settles a field's clash
(`KindSchema::resolve`, a CEL expression): `"'done' in values ? 'done' : null"` keeps `done` when either side wrote
it, and leaves any other clash to a person. The device that finds the clash writes the choice as its
own change, which syncs like any other. See the [schema guide](SideDBSchemaGuide.md#settling-concurrent-writes).

**A clash no rule settles stays listed, on every device, until someone writes the field again.** `Database::clashes`
lists each with both values and who wrote them, and the changes feed says when an item's change (`Update::Clashes`).
Show them to someone who can decide, and write what they choose with `Clashes::settle`, which refuses a choice made
before a third value arrived. Any other later write of the field settles it too, on a device that held both values.
Saving a form that leaves the field as it was read writes nothing, so it settles nothing, and undoes nobody's change.

**A scalar is kept whole.** A JSON object or array stored in a scalar field merges as one value: one side's whole
object wins. Fields that both sides change apart should be fields of their own, or a list or text.

**Fields merge one by one, not as a row.** If A sets `status = "done"` and `done_at = …`, and B sets
`status = "blocked"`, the merge may keep B's `status` beside A's `done_at`. An invariant that spans fields ("`done_at`
is set exactly when `status` is `done`") can break after a merge. Either derive the dependent field
(`KindSchema::derived`: computed from the merged item on every copy, so it always agrees), or settle the field with a
rule, or check it where you read it.

## Transactions are local

A write is atomic **on the device that makes it**. `Items::create` and `Items::update` write one item's change, all
of its operations or none. `Items::import` writes many changes in one transaction: all of them or none. Deleting
several items is one transaction. A write is kept once the call returns, with or without a network. (On a power
loss, the device may lose its last moments of writes: SQLite runs with `synchronous = NORMAL` in WAL mode. The file is
never left half written.)

**An update names the version of the item it was made from** (`Item::version`, `Items::update`), so on one device nobody
overwrites what they didn't see. If the item changed since, sidedb merges the two as it would two devices' changes, and
refuses the update (`Error::Conflict`) only when they disagree: one field given two values. Read the item again, and
decide.

Nothing is atomic **across devices**. There is no distributed transaction, no lock, and no compare-and-set against
another device's copy. Two devices can each make a change the other would have refused, and both are kept.

Design for it the way you would design for a DynamoDB table with no conditional writes across regions:
- Make each write make sense on its own, whatever other devices write meanwhile. "Increment the votes" merges well;
  "set the votes to what I read plus one" doesn't (two devices both write `n + 1`, and one vote is lost).
- Put what must change together in one item. Two items changed in one local transaction usually reach another
  device in one sync, but not always: a large pull is split over several syncs, and a document the other device
  refuses stays behind. A device can see one change before the other.
- When a rule must hold across items, check it where it matters (when you read, or in a derived field), not only when
  you write.

## Claiming something, without a lock

One of several agents is to take a task. Each writes who it is into a field of the task, say `owner`. A status alone
won't do: two that both write `"started"` agree, and both go on.

- **On one device,** the second one's update is refused.
- **Between devices,** sync at once after the claim, with `SyncOptions::now`. The remote takes one push at a time: the
  other's sync pulls first, and reports the clash. **The task is yours when that sync succeeded, pushed the task
  (`SyncReport::pushed`) and reported no clash of the field (`SyncReport::clashes`).**
- **Otherwise back off:** settle the clash with the other's value (`Clashes::settle`), and sync.

Don't start before that. Until the second one has backed off, the field can read as either, and if it is stopped before
that the clash stays listed. Put no rule on this field (`KindSchema::resolve`): a rule can't know who came first. An
agent that is offline can't claim anything.

`tests/claim.rs` in the repository is this in full.

## No uniqueness across devices

sidedb has no unique constraint, and can't: two devices offline can both create a user with `username = "ada"`, and
neither can know of the other until they sync. Both items are kept.

What to do instead:
- **Use the IDs sidedb makes.** An `ItemId` is a UUID v7, made on the device, with no coordination: two devices never
  make the same one. Link items by ID, never by a name a person typed.
- **Check after a sync.** List the items that share the value (`Items::list` with a `Query` on an indexed field), and
  let a person, or a rule of yours, merge or rename them. The changes feed tells you when new items arrived
  (`Database::changes`).
- **Make the value part of who writes it.** A value that only one device ever creates (a device's own settings, a
  user's own profile item) can't clash.
- **Keep names out of identity.** A display name is a field; two items with the same display name are two items.

## Counting

A `Counter` field adds every device's increments, which is right for **facts each device adds on its own**: views,
votes, points spent, retries. Each increment happens once, on one device, and is counted once everywhere.

It is wrong for **counts of items' state**. Say a sprint item keeps `n_todo` and `n_done` counters, and each device
moves them in the same transaction as the task ("this task left to do and became done": `increment("n_todo", -1.0)`,
`increment("n_done", 1.0)`). Two devices change the same task apart: A sets it done, B sets it in progress. Both read
it as to do, so both move the counters. After the sync, the task has one status, but the counters hold both moves:
`n_todo` is one too low. A recount on each device before they sync doubles its correction the same way.

Counts of state should be **derived from the merged items**, which every device computes the same:
- **A derived field** on the item that counts (`KindSchema::derived`), from its linked items: a sprint's tasks done,
  `size(neighbors.filter(n, n.edge.rel == 'in_sprint' && n.edge.to == item.id && !n.item.deleted && n.item.fields.status == 'done'))`.
  sidedb computes it again on every device after every write and merge. See the [derived data guide](SideDBDerivedDataGuide.md).
- **An event** on each item (`KindSchema::event`) and `Events::count`, for counts over time: tasks completed per week.
- **An aggregate** (`KindSchema::aggregate`), for counts and sums over many linking items without reading them at
  each write: each item's part is kept in the index and the total summed from the parts, on every device from its
  merged items. A sprint's `open` count is `Aggregate::count("task", "in").when(...)`. See the derived data guide's
  [Aggregates](SideDBDerivedDataGuide.md#aggregates).

## Reads are local and eventually consistent

Every read is of the device's own copy, so a read never waits and works offline. In DynamoDB's terms, reads are
**eventually consistent**, and there is no strongly consistent read:
- **You read your own writes,** at once, on the device that made them (and in every process on it that opens the same
  database).
- **You read another device's writes** after it pushed them and your device pulled them. Until then you read the item
  as you last had it.
- **Every copy converges** once the syncs stop bringing anything new: no copy is left behind for good while it can
  reach the remote.

**When a sync happens.** sidedb syncs inside your calls, never on a thread of its own:
- every method syncs first when a sync is due by the database's schedule (`SyncPolicy`): every minute by default, 5
  seconds after a write, and backing off up to 15 minutes while the remote fails;
- a write no sync has pushed is due at once when the database is dropped, and for `Database::sync`, so a short command
  pushes its own write before it exits;
- `Database::sync` syncs if a sync is due, and `Database::sync_with` with `SyncOptions::now` whether one is or not;
  `Database::changes` with `ChangesQuery::follow` waits for changes and syncs whenever one is due;
- a handle opened with `SyncControl::Manual` syncs only through those two: no other method of it does, nor its feed, nor
  its drop;
- a sync you didn't ask for never fails your call: it is in `Database::status`, and in the feed as `Update::SyncFailed`. Writes
  stay on the device and go with the next sync that works, which the feed says too (`Update::SyncRecovered`).

So two devices that both use the database see each other's writes within about a minute, or as soon as either syncs.
A device that is offline for a week sees the week's changes at its first sync back, and they merge with what it wrote
meanwhile.

**What you can't ask** is "is this the latest?". No device knows what others wrote and haven't pushed. A page that must
show it shows when the device last synced (`SyncStatus::last_success`) instead.

## Concepts side by side

| MySQL / RDS | DynamoDB | sidedb |
|---|---|---|
| Database, on a server | Table, in a region | Database, a copy on every device (`Repository::database`), synced through a remote (`GitRepository`: the clone's git remote) |
| Table, row | Item collection, item | Kind, item (`Kind`, `Item`): one document each, with its own history |
| Primary key, `AUTO_INCREMENT` | Partition key | `ItemId`, a UUID v7 made on the device |
| Column, schema migration | Attribute, no schema | Field, typed by how it merges; the schema lives in the database and changes by lenses ([ADR-004](adr/ADR-004-the-schema-lives-in-the-database.md)) |
| Foreign key | An ID in an attribute | Link (`Change::link`), typed, with its own ID; a target may not have arrived yet |
| Index | Global secondary index | Index (`KindSchema::index`), and full-text search (`KindSchema::search`), local on each copy |
| Transaction | `TransactWriteItems` | A local transaction: atomic on the device only |
| Unique constraint | Conditional write | None: [check after a sync](#no-uniqueness-across-devices) |
| Row lock, `SELECT … FOR UPDATE` | Optimistic locking with a version attribute | No lock. An update names the version it was made from: a late one is merged, and refused only when it disagrees, on its device. Between devices, changes merge |
| Last write wins on an `UPDATE` | Last write wins on a `PutItem` | Between devices, a scalar: one value kept, the clash settled by a rule or listed until a person does; text, lists, links and counters merge |
| Trigger, generated column, view | Stream and a Lambda | Derived fields and events, in the schema, computed on every copy ([ADR-005](adr/ADR-005-derived-fields-as-expressions-in-the-schema.md)) |
| Binlog, change data capture | DynamoDB Streams | The changes feed (`Database::changes`) |
| Read replica, replication lag | Eventually consistent read | Every read; a device's own writes at once |
| Strongly consistent read | `ConsistentRead: true` | None |
| Point-in-time recovery | Point-in-time recovery | `Database::at` and `Database::revert` to a sync or a tag; `Items::revert` to one of an item's revisions |
| `DELETE` | `DeleteItem` | A tombstone (`Items::delete`), undone by `Items::restore`; nothing is purged |
