# ADR-017: Checking a database's health

- **Status:** accepted, 2026-12-28 (SDB-93, CR-91), and built. Adds to
  [ADR-006](ADR-006-one-shape-for-the-api-and-the-command.md)
- **Design:** §4.1, §4.4, §6

## Context

Nothing checks whether a database is sound. A damaged file, or an index that no longer matches its documents, gives wrong
lists and searches, and says nothing. A damaged database may not even be missed: one whose file can't be read is left out
of `Repository::databases` and `sidedb db list`, silently.

Opening a database hides what a check looks for. It upgrades the file's format, rebuilds an index made for another
schema, and applies deletions. And a damaged one doesn't open, so nothing on an open `Database` can report it.

## Decision

1. **The repository checks a database, by name, without opening it:**

   ```rust
   let report = repo.check("tasks")?;
   if !report.is_sound() {
       for finding in &report.findings { eprintln!("{finding}"); }
   }
   for report in repo.check_all()? { /* every database the repository keeps, damaged ones too */ }
   ```

   It opens the file to read only, in one snapshot, so other processes go on writing. It writes nothing, syncs nothing and
   asks no remote. A damaged database is a finding, not an error: `check` fails only for a name the repository doesn't
   keep, or a clone it can't read.
2. **The report:**

   ```rust
   pub struct HealthReport {
       /// `None` for a file too damaged to say, which only `check_all` comes upon.
       pub database: Option<String>,
       pub findings: Vec<HealthFinding>,
       /// Every check, in order, with what it looked at, or why it didn't run.
       pub checks: Vec<CheckSummary>,
   }
   pub struct HealthFinding {
       pub severity: Severity,      // Error or Warning
       pub check: HealthCheck,      // File, Documents, Index, Links, Schema, Sync or Clashes
       pub message: String,
       pub items: Vec<ItemId>,      // all of them; the command prints the first 5 and how many more
   }
   ```

   One problem is one finding, with every item it's about. `is_sound` is true without an error, whatever the warnings.
3. **What each check finds:**

   | Check | Error | Warning |
   |---|---|---|
   | `file` | SQLite finds it damaged, or it isn't a database | An earlier format, upgraded when it's next opened: nothing else is checked |
   | `schema` | A file, a document or a schema version that this sidedb can't read, as a later one wrote it: the database is read, or not even that, and never written | |
   | `documents` | One that doesn't read, or isn't the item it's stored as; also of deleted databases' items | |
   | `index` | An item whose index differs from what its document gives: fields, links, search, derived fields, aggregates, events or clashes | An index made for another schema version, rebuilt when it's next opened |
   | `links` | | A link to an item that isn't here: a sync may still bring it |
   | `sync` | | Syncing fails now, with its kind and message; documents the change log says were refused |
   | `clashes` | | Items with unsettled clashes |

4. **The index is compared with one built again,** in memory, from the same documents and by the same code as any rebuild.
   So the check has no second idea of what an index should hold, and a new kind of index is checked as it's added. It
   costs the memory of a second copy of the database while it runs.
5. **A check that can't tell says so.** With a damaged file, the others run as far as they can read; one that couldn't
   run is in `checks` with why, never as passed. In a file that isn't known to be damaged, a check that can't read what it
   needs is an error too: the database is never sound without having been checked. The index isn't compared while a
   document doesn't read: what other items derive from that one would differ for that reason alone.
6. **The command is `sidedb doctor`,** with `--db` for one database and `--json`. It exits with 1 when there is an error,
   and with 0 for warnings alone.

   ```text
   $ sidedb doctor
   tasks: 1 error, 2 warnings
     error    index      3 items differ from their documents (search), a defect in sidedb to report: 0190f0e0-…, 0190f0e1-…, 0190f0e2-…
     warning  links      1 link to items that aren't here, which a sync may bring, held by 1 item: 0190f0e4-…
     warning  sync       failed 3 times in a row, last at 2026-12-28 09:12:04 UTC (unreachable): git ls-remote: Could not resolve host
     checked  file, schema, 1,205 documents, 1,204 items' index, 318 links, sync, clashes
   notes: sound
     checked  file, schema, 88 documents, 87 items' index, 0 links, sync, clashes
   ```

   The database's own record (its schema and deletions) is a document more than its items. Checks that didn't run are on
   a line of their own, `skipped`, with why.

   With `--json`, one report a line:

   ```json
   {"database":"notes","sound":true,"findings":[],"checks":[{"check":"file","examined":1,"skipped":null}]}
   ```
7. **It never repairs.** What to do is in each message. A damaged file has its items in the other replicas and in the
   history that sync shares. An index that differs is a defect in sidedb, to report.

## Alternatives

- **`Database::check`,** as the task has it: an open database is one whose file could be opened, upgraded and re-indexed
  first, so it couldn't find the worst cases.
- **Opening it, with the changes held back:** every step of opening would need a way not to act, for this one caller.
- **Rules of its own for each index table:** less memory, but a second implementation to keep right.
- **Only SQLite's own check:** it finds a damaged file, and not an index that is intact and wrong.
- **A repair** (`--fix`): the index could be rebuilt safely, but a fix hides the defect that made it needed. It can come
  once a real case shows what is needed.

## Consequences

- Two methods more on `Repository`, which breaks an application's own implementation of the trait, in 0.8.0 as others do.
- It reads every document and builds an index, so it runs only when asked: about what a rebuild costs. *Measured*: 0.8 s
  and 45 MB of memory for 10,000 items with a searched text of 20 words each, 23 MB on disk.
- SQLite may make its two side files next to a database it reads, as listing databases does today.
- **`Repository::databases` still leaves a damaged database out.** Whether it should name it is a question of its own.

## As built

- `src/store/health.rs` has the checks, over a `StorageView`. The storage gives two reads more, in its contract: what it
  finds wrong with its own file, and a fingerprint of each item's index, a hash for each part of it (fields, links,
  search, …). Two indexes of the same documents have the same fingerprints, so the comparison names the items and the
  parts that differ and holds neither index in memory as text.
- SQLite's part is its integrity check, a check for rows of items that aren't there, and the search index's terms, read
  back from it.
- The merge's property tests compare every replica's index, kept up write by write and merge by merge, with one built
  at once: what a check relies on to never call a sound index wrong.
