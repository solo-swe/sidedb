# sidedb

**A local-first item store, synced with [Loro](https://loro.dev) CRDTs over git refs.**

> **Early days.** This repository holds the design and the plan; the published crate is a placeholder (0.0.0) that
> holds the name. Nothing here is usable yet.

sidedb stores **items**: each has an ID, a kind, key/value fields and links to other items. Every item is a Loro
document, so its history is kept and two replicas' changes merge, text character by character. A local SQLite index
(with FTS5 search) answers lists, filters, link lookups and full-text search without loading every item, and derived
data is computed by the application's own rules after every change and merge. Replicas push, pull and merge through a
transport: a **git ref** first, so a repository's data travels with it without ever being in its working tree (and
without branches, pull requests or CI runs), and a folder second, for tests and replicas sharing a disk.

What that gives an application: no archive (50,000 settled items cost what their index rows cost), concurrent edits
that both survive, every item's history, and working offline first.

Its first user is [atm](https://github.com/solo-swe/agentic-task-manager), the Agentic Task Manager, for its tasks and
reviews. Nothing in sidedb knows about atm.

## Read more

- [The design](docs/design.md): the data model, sync, storage, security, and the plan (S1 to S11).
- [The spike](https://github.com/solo-swe/agentic-task-manager/blob/main/docs/item-store-spike.md) that proved Loro
  carries it: merges, concurrent writes found, trimming, and 10,000 items written in under a quarter of a second.

## License

[Apache-2.0](LICENSE).
