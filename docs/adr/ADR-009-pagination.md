# ADR-009: A long list read a page at a time, from a position

- **Status:** accepted, 2026-12-22 (SDB-63, CR-55), and changed the same day, before a release: a page is what a list
  returns, not a method or a command of its own (Hakan, during CR-58). Built: items (SDB-64), events
  (SDB-66), search (SDB-67), an item's history and the log (SDB-68). Changes
  [ADR-006](ADR-006-one-shape-for-the-api-and-the-command.md)'s "Lists return iterators" for the lists it names
- **Design:** §2.4, §2.5, §6

## Context

An application shows a long list a page at a time: a web page with a "next" link, a list that grows as it's scrolled,
a script that works through a database in batches. What sidedb offers today:

- **`Query::limit(n)`** caps `list`, `ids` and `count`. Nothing continues after the last item read.
- **`ids(&query)` once, then `show(&ids[a..b])` for each page.** It needs no new API, and every page comes from one
  fixed set. But the caller has to keep the IDs between pages. A web request or a run of the command keeps nothing, so
  it reads every ID again for each page.
- **`list(&query)?.skip(n)`** loads the document of every item it skips.
- **`events().list` and `items().history`** have no limit at all, and `log` has one but can't go on past it.

Each page read through `ids` costs the whole list. Measured in a SQLite file with the index's tables, a page of 50 from
the middle of the list, the median of 31 runs, only the IDs (one shared Linux machine):

| Items of one kind | 10,000 | 100,000 |
|---|---|---|
| By ID: every ID, as `ids` reads them | 0.6 ms | 7.1 ms |
| By ID: 50 at an offset | 0.08 ms | 0.9 ms |
| By ID: **50 after a position** | **0.004 ms** | **0.004 ms** |
| Newest update first: every ID, as `ids` reads them | 2.2 ms | 31 ms |
| Newest update first: 50 after a position, today's indexes | 0.6 ms | 6.5 ms |
| Newest update first: **50 after a position, with the index of decision 6** | **0.005 ms** | **0.005 ms** |
| By ID, a field matching half of them: every ID | 1.7 ms | 20 ms |
| By ID, a field matching half of them: 50 after a position | 1.0 ms | 11 ms |
| Events of a kind: every one | 1.7 ms | 19 ms |
| Events of a kind: 50 after a position | 0.013 ms | 0.013 ms |

So at 10,000 items `ids` and `show` are enough, and at 100,000 they still are for a caller that keeps the IDs. A caller
that can't keep them pays up to 31 ms a page, before loading an item, for a page that can cost microseconds. That, and
events having no limit, is what this ADR is for.

## Decision

1. **A list returns a `Page`: the entries, and where the rest starts.** The query's `limit` is the page's size
   (`Query::all().limit(50)` pages through every item). There is no other way to read a list, and so no method or
   command named for a page:

   ```rust
   /// What a list returns: as many entries as the query's limit, all of them without one, and where the rest starts.
   #[non_exhaustive]
   pub struct Page<T> {            // and IntoIterator, over its entries
       pub entries: Vec<T>,
       /// Where the list goes on after them; `None` when nothing follows.
       pub next: Option<Position>,
   }

   /// A place in an ordered list: opaque, read and written as text (`Display`, `FromStr`, `Serialize`).
   pub struct Position { /* private */ }

   trait Items  { fn list(&self, query: &Query) -> Result<Page<Item>>;
                  fn ids(&self, query: &Query) -> Result<Page<ItemId>>;
                  fn search(&self, query: &SearchQuery) -> Result<Page<Item>>; }
   trait Events { fn list(&self, query: &EventQuery) -> Result<Page<(ItemId, Event)>>; }

   impl Query      { pub fn after(self, position: Position) -> Self; }
   impl EventQuery { pub fn limit(self, limit: u32) -> Self;
                     pub fn after(self, position: Position) -> Self; }
   impl SearchQuery { pub fn new(text: impl Into<String>) -> Self;
                      pub fn limit(self, limit: u32) -> Self;
                      pub fn after(self, position: Position) -> Self; }
   ```

   An item's history and a database's log are read the same way, with queries of their own (decision 9).

   Reading every page:

   ```rust
   let query = Query::kind("task").order(Order::LastUpdateNewestFirst).limit(50);
   let mut page = db.items().list(&query)?;
   loop {
       show(&page.entries);
       let Some(next) = page.next else { break };
       page = db.items().list(&query.clone().after(next))?;
   }
   ```

   - **The limit can differ from one page to the next:** a position doesn't hold it. Without one the page is the whole
     list, and `next` is `None`. A limit of 0 is refused (`Error::InvalidArgument`): it could never move on.
   - **A list is loaded before it's returned,** no longer an item at a time as an iterator reaches it, so one without a
     limit holds every item in memory. A long list is given a limit. An item that can't be read fails the list.
   - **`next` tells the end, not a short page.** One entry more than the limit is looked for in the index, so a full
     last page has no `next`. A page can be short and still have one: an item set aside since the query ran is left
     out.
   - **`next` comes from the index's rows, not from the items loaded.** An item another process changes between the
     query and its load can't move the position.

2. **A position is the last entry's sort key and ID, not an offset.** Every `Order` breaks ties by ID, so the two mark
   one place. An offset counts entries: when a sync adds or removes one before it, the next page repeats or skips
   another, and the database reads all it skips. Search is the exception (decision 8).

3. **A position holds its order, and is refused with another.** Its text names the order, the key and the ID.
   - Used with another order, or in another kind of list (items, events, a search, a history, a log):
     `Error::InvalidArgument`, when the query is read.
   - Text that isn't one: `MalformedPosition` from `parse`, as `MalformedCursor` for a cursor.
   - **With other filters it's accepted:** it's still a place in that order, so a reader can change a filter and go on
     from where they were.
   - **Its item needn't exist:** a deleted or set-aside item's position still marks its place.
   - It's good in any copy of the database, as it holds nothing of the copy's own. It isn't signed or secret: it
     only chooses where a read starts, and shows an ID and a time the caller was already given.
   - It isn't a `Cursor`, which is a place in one copy's change log. The two types keep one from being passed for the
     other.

4. **What a reader sees when the database changes between pages.** Each page is the list as it is when it's read; no
   snapshot is kept.

   | Between two pages | By ID or creation | Oldest update first | Newest update first |
   |---|---|---|---|
   | An item already read is edited | Nothing | Read again, at the end | Nothing |
   | An item not yet read is edited | Read, as it is now | Read, at its new place | **Missed:** it moved before the position |
   | An item arrives that sorts before the position | Missed | Missed | Missed |
   | An item arrives that sorts after it | Read | Read | Read |
   | An item not yet read is deleted | Left out | Left out | Left out |

   An item can arrive before the position in any order: a sync brings items created earlier elsewhere. A caller that
   needs one fixed set uses `ids` without a limit, and `show`; one that needs every change follows
   `Database::changes`. Documented on `list`.

5. **`count` counts what `list` would list,** as it does today with the limit: with `after`, from the position on. The
   whole match is the query without either. `Events::count` refuses a limit or a position (`Error::InvalidArgument`):
   buckets of part of a list are never what was meant.

6. **Items with no recorded time still come last, read by a second statement.** Today's `ORDER BY i.updated_at IS NULL,
   i.updated_at DESC, i.id DESC` can't use an index, so even a first page sorts every item. Instead, the items with a
   time are read first, then, if the page isn't full, those without, both in one read transaction:

   ```sql
   -- Newest update first; :time and :id are the position's
   SELECT i.id, i.updated_at FROM item_index i
   WHERE i.kind = :kind AND i.deleted = 0 AND i.updated_at IS NOT NULL AND (i.updated_at, i.id) < (:time, :id)
   ORDER BY i.updated_at DESC, i.id DESC LIMIT :n;

   -- Then those with no time: from the start, or after :id when the position is among them
   SELECT i.id FROM item_index i
   WHERE i.kind = :kind AND i.deleted = 0 AND i.updated_at IS NULL AND i.id < :id
   ORDER BY i.id DESC LIMIT :rest;
   ```

   | Order | After the position | Index |
   |---|---|---|
   | `Id` | `i.id > :id` | `item_index_kind`, there already |
   | `Creation` | `(i.created_at, i.id) > (…)` | new: `(kind, deleted, created_at, id)` |
   | `CreationNewestFirst` | `(i.created_at, i.id) < (…)` | the same |
   | `LastUpdate` | `(i.updated_at, i.id) > (…)` | new: `(kind, deleted, updated_at, id)` |
   | `LastUpdateNewestFirst` | `(i.updated_at, i.id) < (…)` | the same |

   - **The comparison is a row value,** `(a, b) < (x, y)`. The same condition written with `OR` isn't used to seek:
     1.5 ms against 0.005 ms at 100,000 items.
   - **`list` and `ids` use the same statements,** so a first page by time gets faster too: 6.8 ms to 0.004 ms at
     100,000, for the latest 50.
   - **Queries still slower than that:** a condition on a field builds its set of matches for each page (5 to 11 ms for
     50,000 matches), and `with_deleted` by time sorts (6 ms at 100,000). A query of any kind by time uses today's
     index on the time alone (0.016 ms).

7. **Events: a position is the time, the item, and which of that item's events at that time it is.** They're listed by
   time, then item, then the order their rules give them. The row's own number (`seq`) isn't in the position: deriving
   an item again replaces its rows, and they get new numbers. The page finds the row first, then reads on from it:

   ```sql
   SELECT seq FROM events WHERE item = :item AND time = :time ORDER BY seq LIMIT 1 OFFSET :nth - 1;

   SELECT item, time, kind, actor, subject, group_name, seq FROM events
   WHERE (time, item, seq) > (:time, :item, :seq)
   ORDER BY time, item, seq LIMIT :n;
   ```

   - **All of the item's events at that time count,** those the query's filters leave out too. So the position is the
     same event when the filters change (decision 3), which a count of the events read wouldn't be.
   - No index is added. If those events change between two pages, one of them can be repeated or missed.
   - **`EventQuery::newest_first()` reverses the whole order** (added in SDB-66): a timeline is
     usually read from its latest event, and pages oldest first would reach it last. Its positions are its own, as each
     `Order`'s are.

8. **Search is paged the same way: a query with `limit` and `after`, and a `Page` back** (Hakan, in CR-55). Its text
   moves into a `SearchQuery`, which `search` takes, as `list` takes a `Query`:

   ```rust
   let query = SearchQuery::new("loro AND page").limit(20);
   let page = db.items().search(&query)?;                  // the best 20
   let rest = page.next.map(|next| query.after(next));     // the query for the 20 after them
   ```

   - **Its position is the number of matches read,** the one place an offset is used (decision 2). Matches are ordered
     by rank, and a match's rank depends on every text in the index, so each write moves all of them a little. That
     hardly changes their order, but it breaks a position made of a rank. Measured, reading on from the middle of the
     matches after new texts were written:

     | Matches repeated or missed after | 1 new text | 10 | 100 |
     |---|---|---|---|
     | By count, 3,737 matches in 10,000 texts | **0** | **1** | **16** |
     | By rank and ID, the same | 19 | 19 | 38 |
     | By count, 37,892 matches in 100,000 texts | **0** | **1** | **12** |
     | By rank and ID, the same | 104 | 104 | 104 |

   - **A page costs what a search costs.** FTS5 ranks every match to find the best, whichever page is asked for: 3.4 ms
     for 3,737 matches, 42 ms for 37,892. A search with fewer matches costs less, however many texts there are.
   - **A position is refused with another text** (`Error::InvalidArgument`): it holds a hash of its own, as a count of
     one search's matches means nothing in another's. `SearchQuery::kind` (SDB-70) makes it another search too: the
     hash is then of the kind and the text.
   - **The limit is 1,000 unless the query sets one,** as `search` has today, and it can be set higher. Pages go on
     past it to the last match.

9. **An item's history and a database's log are paged too** (Hakan, in CR-55), as neither has a limit on its length:
   - **A history** is trimmed only when its item's document is over 1 MiB, and never further than every replica holds
     (design §4.2). That bounds its bytes, loosely, and not its revisions: thousands of small ones fit.
   - **A log** gains an entry with every sync that changes an item, and nothing ever shortens it.

   ```rust
   let query = HistoryQuery::new().newest_first().limit(20);
   let history = db.items().history(id, &query)?;      // History { revisions: Page<ItemRevision>, trimmed }

   let query = LogQuery::new().limit(20);
   let page = db.log(&query)?;                          // Page<DatabaseRevision>, newest first
   ```

   - **A history page keeps the result short; it saves little time.** The item's document is loaded whole for each page,
     and that is most of the cost: 2.8 ms of the 3.3 ms a history of 3,000 revisions takes. (Measuring for this ADR
     found that history taking 1.7 s. SDB-65 fixed it, for whole histories and pages alike.)
   - **Oldest first, or `newest_first()`,** which a long history is usually read by.
   - **A history's position is the revision's place in its order** (its Lamport time and its peer) and the item's ID;
     another item's is refused. A revision a sync brings can sort before the position and be missed, as in decision 4.
     Revisions trimmed between two pages are left out.
   - **A log's position is the ID of the last sync read.** The next page starts at the sync before it. New syncs come
     first in the log, so pages never repeat or miss one. A position that isn't in the database's history is refused,
     as `Database::at` refuses it.
   - **`log` takes the `LogQuery` in place of its `Option<usize>`,** and `history` gains the `HistoryQuery`. Each reads
     the whole without a limit.

   **Not paged:** an item's links, taken to be a reasonable number (Hakan, in CR-55), though the links *to* an item
   have no limit: one for each item that links to it, 9,999 in the benchmark. They're read from the index, with no
   document loaded. The lists of databases and of schema versions are short. Each can gain a page later without
   changing this design.

10. **The command mirrors the API** (ADR-006), with no command for a page: `item list`, `item ids`, `item search`,
    `event list`, `item history` and `log` take `--limit N` (everything without it; 1,000 matches for a search) and
    `--after POSITION`, and `event list` and `item history` take `--newest-first`. `item count` takes both too.
    - **A list prints a line per entry, and one more when the limit left some out:** `next<TAB>POSITION`, or
      `{"next": "…"}` with `--json`.
    - **`--json` stays a line per entry,** not one object holding them all, so what reads `item list --json` a line at
      a time goes on working. Only a list with a `--limit`, or a search, can end with the `next` line.
      `item history` goes on printing its revisions as one object, with `trimmed`, and the `next` line after it.

11. **The past and other schema versions page the same way.** `Database::at` and `at_schema` read through the same
    index, and no order reads a field of the schema. A position from one view is good in another.

### Set aside

- **A `page` method beside each list, and `item page` beside `item list`,** as this ADR first decided: two ways to read
  one list, a second one again for each of search, history and log, and a name for how a result is returned rather than
  for what is asked.
- **Documenting `ids` and `show` as the way to page, and adding nothing:** right for a caller that keeps the IDs, and
  still documented for it. It leaves the web request, the command and events without an answer.
- **`Query::offset(n)`:** the simplest to add, and it jumps to page 7. It repeats and skips entries under sync, and its
  cost grows with the offset. An application that wants numbered pages has `ids`.
- **`after` alone, with the position taken from the last item:** no new method, but the caller builds the position for
  the order it asked for, has to read one page too many to find the end, and takes the time from an item that may have
  changed since the query ran.
- **A search position made of the rank and the ID,** as the other orders' are: decision 8's table.
- **An iterator that carries its position** (`list(..)?.position()`): it's known only once the iterator has been read
  to the limit, and is easily asked for too early.
- **A snapshot kept between pages:** nothing in sidedb holds state for a reader, and an open read transaction would keep
  SQLite's log from being trimmed. `ids` is the snapshot, held by the caller.

## Consequences

- **No method is added, and the lists break:** `Page`, `Position`, `MalformedPosition`, `SearchQuery`, `HistoryQuery` and
  `LogQuery` are new.
  - `Items::list`, `Items::ids` and `Events::list` return a `Page`. A `for` loop over a list gets each item, not a
    `Result`; the IDs are in `ids(..)?.entries`. A limit of 0 is refused, where it gave an empty list.
  - `Items::search(text)` becomes `search(&SearchQuery::new(text))`, `Items::history(id)` becomes
    `history(id, &HistoryQuery::new())`, and `Database::log(Some(20))` becomes `log(&LogQuery::new().limit(20))`.
  - An application's own implementation of these traits, if it has one, changes with them. A minor release, as before
    1.0 one may break the API.
- **The index gains two indexes,** and its format goes to 9: every index is rebuilt once. Documents and stored data
  don't change. Each index takes about 5.7 MiB for 100,000 items, and each write of an item updates both. Measured in
  SDB-64 (`cargo bench --bench index`), that adds too little to a write to tell from noise: at 10,000 items, 113 µs from
  110 µs.
- **§5:** a position may come from outside (a link's parameter). It's parsed strictly, and its values are bound as SQL
  arguments, never written into the statement. No new source of synced data, and no check loosened.
- **Tests (SDB-64):**
  - Every order: no items, one, many; a page's size under, at and over the total; equal times; items with no time, and
    a page that crosses from those with a time to those without, or starts among them.
  - Reading all pages gives the same entries in the same order as the list without a limit, for every order and size.
  - Each row of decision 4's table, with an item written, deleted, set aside or synced in between.
  - Refusals: a limit of 0, another order's position, an event's position for items and the reverse, malformed text,
    a limit or a position given to `Events::count`.
  - Positions as text: written and read back, for each order, with negative times.
  - Events: several of one item at one time, split across pages; an item derived again between pages.
  - Search: all pages give every match, in the search's order, past 1,000 too; equal ranks; another text's
    position refused; a match deleted between pages.
  - A history, both ways: all pages give the whole history; revisions made apart and merged between pages; a trim
    between pages; another item's position refused.
  - A log: all pages give the whole log; a sync between pages; a position outside the history refused. Through a
    `GitRepository` and an `InMemoryRepository`.
  - Query plans: each order's statement seeks in its index, and sorts nothing for a kind alone.
  - The command's lists with a limit, as text and as JSON; a list going on at a past revision and at an older schema
    version.
- The design's §2.4, §2.5, §4.4 and §6, and the README, describe pages.
