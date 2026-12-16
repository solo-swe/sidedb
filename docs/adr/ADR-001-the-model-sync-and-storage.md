# ADR-001: Items as Loro documents, synced over git, indexed in SQLite

- **Status:** accepted, 2026-12-15 (atm's CR-422, where [the design](../design.md) was reviewed); its storage location
  replaced by [ADR-002](ADR-002-sidedb-keeps-the-store.md)
- **Records:** the design's §8, decisions 1 to 3, and what §8 says the first ADR records

## Context

atm needs a store for its tasks and reviews that several people and agents edit at once, offline included, that
travels with a git repository without being in its working tree, and that answers lists and searches over tens of
thousands of items quickly. A spike (atm's ATM-1065) checked that Loro carries it: merges, concurrent writes found,
corrupt blobs refused, shallow snapshots, and the numbers at 10,000 items.

## Decision

- **The model (design §2):** an item has an ID (UUID v7), a kind set once, fields and links. **One Loro document per
  item:** its history is kept, and two replicas' changes merge, text character by character.
- **The sync (§3):** push, pull and merge by version vectors through a transport. A git ref outside `refs/heads/` and
  `refs/tags/` is the first transport, so a repository's data travels with it; a shared folder is the second. Every
  blob is checked before its import, and sizes are capped (§5).
- **Concurrent writes** are found from Loro's history and handed to the application's rules (§3.3): sidedb keeps
  Loro's choice and reports the other value.
- **The index (§2.4):** SQLite with FTS5, in one file with the documents (§4.1's option C), so a write is one
  transaction and the two never disagree.
- **No archive (§4.2):** finished items stay; history is trimmed behind every replica's recorded version instead.
- **The encoding policy (§4.3):** `loro` pinned at an exact version, fixtures from each pinned version read by every
  later one, and a store a later Loro wrote is read and never written.
- **The name:** sidedb.

## Consequences

- An application brings kinds, rules and hooks; sidedb knows nothing about atm.
- Loro is at the core, with no stated encoding promise across 1.x: the fixtures and the pin carry that risk.
- The data isn't readable with plain git tools: `sidedb export` gives it as JSON (§4.4).
- Concurrent writes to one scalar field keep one value by Loro's rule; the application decides what to tell people.
