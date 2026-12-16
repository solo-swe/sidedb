+++
id = "01a27cc6-12bf-70e5-b902-cc4330551e1f"
number = 7
title = "SDB-15: a clock and a git runner behind traits, the sync unit tested against fakes"
status = "approved"
tasks = ["SDB-15"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T02:54:45Z
updated = 2026-12-16T03:28:02Z
+++

## What changed
- **A clock** (`src/clock.rs`): a crate-private `Clock` trait (`now`, `sleep`), with `SystemClock` in use and
  `FakeClock` for tests (it stands still; a sleep moves it on at once). The store reads it for each commit's time
  (`set_next_commit_timestamp`, so Loro's own clock no longer decides) and for a sync's replica record; the folder
  transport waits on it for a lock. Neither is public: tests set it with `with_clock`.
- **A git runner** behind `GitTransport`: a crate-private `Git` trait with one method, `run(args, input, env)`. The
  real one, `GitCommandLine`, starts `git` and writes stdin from a thread. `GitTransport::new` is unchanged, and
  `with_git` takes any runner. `git cat-file --batch`'s answer is now parsed from the whole output by a pure function
  (`parse_batch`), and a record-only commit no longer runs `hash-object --stdin-paths` with nothing to hash.
- **The tests' fakes are hand-written, not mockall**: `ScriptedGit` (the commands expected in order, with git's
  answers; object reads and writes from a store in memory) and the store's `MemoryTransport` (now: staged stores
  that land only when `finish` succeeds, as a push; scripted `finish` answers; trim floors; a failing store). A mockall
  mock would have needed the same answers written as closures, with no store of objects. mockall isn't added.

## A bug the tests found
The trim's check for "already trimmed that far" compared the floor with `shallow_since_vv()`, which leaves the root's
own changes out (Loro's docs say so). The two never matched, so every sync over the history limit trimmed the document
again at the same point, and reported it as trimmed. It now compares frontiers: the floor must hold the root, and a
floor at the root trims nothing more (`store/sync.rs`, `trimmed_document`). Before the fix,
`a_document_past_the_history_limit_is_trimmed_to_what_every_replica_holds` failed; the git trim integration tests
still pass.

## Test report
`cargo make check`: all pass. Unit tests: 189 (they were 143), 0.89 s of the 1.5 s budget. Integration: 2.2 s of 10.

New unit cases:
- **GitTransport** (`src/sync/git/transport_tests.rs`, 30 tests):
  - opening: a ref outside `refs/` or among branches and tags is refused before git runs; git refusing the ref, a
    folder that isn't a clone, git missing; each remote gets its own tracking ref and cache;
  - listing: an empty remote (one query, no fetch); a deleted remote ref; a moved ref (fetched, items listed with the
    versions their headers name, blobs read once and fetched from that read); a ref where it was (no fetch, no
    blob read); the version cache kept for the next transport, and a damaged one read past;
  - the remote store: a later format refused; a later Loro listed and never written, not even a record; a
    `store.json` that went away; a `replicas` file read once per change and forgotten when it goes;
  - failures: the remote query failing (git's message); an unreadable `replicas` file or blob; a blob that isn't a
    document (empty version); a cache that can't be written;
  - storing: the conflict check against the listed version, five cases;
  - finishing:
    - nothing to push from a recorded replica runs no git;
    - the full commit, checked: the tree's entries, a work index removed after, the author, no force, the tracking
      ref by compare-and-set;
    - a first push to an empty remote;
    - a replica's first record (pushed, or let go when refused); a replica that merged only part isn't recorded;
    - a lost race is a conflict, and any other refusal an error;
    - each of the 7 commit steps failing;
    - replicas past `forget_before` dropped, except this one;
  - the trim floor: the lowest copy among recent replicas; unknown for an item not listed or a copy that can't be
    told; the listed copy when none was recorded since;
  - parsing: `cat-file --batch` (missing, non-blob, newlines, empty, truncated) and `ls-tree`.
- **Store sync** (15 more):
  - the record's time and TTL come from the clock, and a TTL past the clock's range is handled;
  - a refused or deferred item sets `merged_all` false;
  - a push that lost is pulled and pushed again; after 3 losses it waits; any other `finish` failure fails the sync;
    dropped replicas are reported;
  - trimming: to the floor; not where the transport can't tell; not for a floor with none of our changes; no
    further than our own version; not again at the same floor, nor for a floor before it; a requested trim, then
    forgotten; a failing store.
- **Folder** (3): a stale lock taken without waiting; a fresh lock, or one dated ahead, waited for past 30 s on the
  fake clock, at once; the default `finish` and `trim_floor`.
- **History**: the commit times are exact, from the fake clock.

Unit coverage (cargo llvm-cov, unit tests only): 94.6% of lines before, 96.75% now. `sync.rs` 100%, `store/sync.rs`
97.7%, `sync/folder.rs` 98.5%, `sync/git.rs` 92.9%. Of the 58 lines `git.rs` misses, 52 are the process runner and
`GitTransport::new`, which only the git integration tests reach. The rest of the gap is in the index, items and the
database (SDB-16's).

## For you to decide
- The real runner and `GitTransport::new` stay without unit tests: testing them means starting git. Counting them
  out of the coverage figure (an exclusion for the one runner), or leaving them as the known gap, is SDB-16's call.
