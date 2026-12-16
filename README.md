# sidedb

**A local-first item store, synced with [Loro](https://loro.dev) CRDTs over git refs.**

> **0.1, the first release.** Until 1.0 a minor release may change the API; data written by any release stays
> readable by every later one.

sidedb stores **items**: each has an ID, a kind, key/value fields and links to other items. Every item is a Loro
document, so its history is kept and two replicas' changes merge, text character by character. A local SQLite index
(with FTS5 search) answers lists, filters, link lookups and full-text search without loading every item, and derived
data is computed by the application's own rules after every change and merge. Replicas push, pull and merge through a
transport: a **git ref** first, so a repository's data travels with it without ever being in its working tree (and
without branches, pull requests or CI runs), and a folder second, for tests and replicas sharing a disk.

What that gives an application: no archive (50,000 settled items cost what their index rows cost), concurrent edits
that both survive, every item's history, and working offline first.

## Use

```toml
[dependencies]
sidedb = "0.1"
```

```rust
use sidedb::{Change, FieldType, GitTransport, KindSchema, Schema, Store};

let schema = Schema::new().kind(
    "task",
    KindSchema::new().field("title", FieldType::Scalar).field("description", FieldType::Text).search("description"),
);
let mut store = Store::open("items.sqlite", schema)?;
let id = store.put(Change::create("task").set("title", "Sign-in page").message("add the sign-in task"))?;
let report = store.sync(&mut GitTransport::new(".", "origin", "refs/sidedb/items")?)?;
```

The model, the merge, trimming and the encoding caveat are in the [crate's docs](https://docs.rs/sidedb).
The `sidedb` command (`cargo install sidedb-cli`) lists the databases among a clone's git refs (`sidedb listdbs`) and
prints their items as JSON (`sidedb export --json`), writing nothing.

## Read more

- [The design](docs/design.md): the data model, sync, storage, security, and the plan (S1 to S11).
- [The spike](https://github.com/solo-swe/agentic-task-manager/blob/main/docs/item-store-spike.md) that proved Loro
  carries it: merges, concurrent writes found, trimming, and 10,000 items written in under a quarter of a second.

## License

[Apache-2.0](LICENSE).
