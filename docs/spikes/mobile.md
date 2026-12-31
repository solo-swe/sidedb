# Spike: sidedb in a mobile app, syncing through gix and S3

SDB-54, for the general-purpose ADR (SDB-52). The question: does sidedb work on a phone, sharing a database through
a git host or an S3 bucket, with no server of its own? The code is throwaway, in `spikes/mobile/` (its README says how
to run it).

**Measured on sidedb 0.9.0, on 2026-12-31.** The first figures were 0.3.0's, of 2026-12-19;
[what changed since](#what-changed-since-the-first-run) is at the end.

**In short:** yes, with three things to design first. sidedb's engine runs unchanged on Android, behind two new
transports: one through gitoxide (gix) and one through S3, both small. A sync with nothing new is one round trip on
either.
- **gix can't push yet,** so the spike pushes by speaking git's receive-pack protocol itself.
- **The S3 layout tried here, one object per document, takes one request per document:** fine for a few changes, far too
  many for a first sync over a phone's network.
- **Since 0.4.0 a transport has more to do** than the spike's do, and an application can't bring its own: both would be
  sidedb's to build and keep.

## What was built

- **The engine, unchanged.** The spike plugs its transports into sidedb's `Store` through the module the fuzzer uses
  (`sidedb::fuzzing`, built with `--cfg fuzzing`).
- **A gix transport.** sidedb keeps a hidden bare repository per database (no clone, no `git` program), with the tree
  sidedb's git transport writes for items (`items/<xx>/<id>.loro`). `list` is a gix fetch of the data ref (a pack only
  when it moved); `finish` writes the blobs, the changed trees and a commit, then pushes. **gix 0.91, still the latest
  release, has no push**: the spike sends `old new ref` and a pack it writes itself (whole objects, no deltas) over gix's
  transport, about 120 lines. A push the remote refuses because the ref moved is the sync's conflict; sidedb pulls and
  pushes again.
- **An S3 transport.** Each document is an object named by its content's hash, written once; `head.json` lists every
  item's object and version. A sync commits with one conditional `PUT` of the head (`If-Match` its ETag, or
  `If-None-Match: *`); a `412` is a conflict. `list` is a `GET` of the head with `If-None-Match`: a `304` when nothing
  changed. Requests are signed by rusty-s3 and sent by ureq (blocking, rustls, no async runtime).
- **Credentials from the application.** Both transports take what an app's credential provider gives: a user name
  and token for HTTPS git, keys for S3. Neither stores a secret or shows UI.
- **Bindings.** UniFFI generates the Kotlin API (`run_scenario`, records for each location and measurement): it
  builds and generates.
- **Where it ran.** On Linux, and on an Android 35 x86_64 emulator (KVM, 2 cores, in a container). The shared homes ran
  locally: git daemon, and RustFS 1.1.0 for S3 (MinIO publishes no images any more). Neither is GitHub or AWS: times
  below are this machine's, one run each, and say little about a phone network; counts of round trips and bytes carry
  over.

## Figures

### A first sync, changes, and nothing new

Each task has a title, a status and a paragraph of text. *Round trips* are git fetches and pushes, or S3 requests.

**1,000 tasks:**

| Step | git: round trips | git: bytes | S3: requests | S3: bytes |
|---|---:|---:|---:|---:|
| First push of 1,000 items | 2 | 694 KB sent | 1,003 | 1.07 MB sent |
| New device's first sync | 1 | 694 KB received | 1,002 | 1.07 MB received |
| Push of 1 change | 2 | 7 KB sent | 3 | 132 KB sent |
| Push of 100 changes | 2 | 101 KB sent | 102 | 240 KB sent |
| Sync with nothing new | 1 | 0 | 1 (`304`) | 0 |
| Pull of 100 changes | 1 | 143 KB received | 101 | 240 KB received |
| Pull of 1 change | 1 | 8 KB received | 2 | 132 KB received |

**10,000 tasks:**

| Step | git: round trips | git: bytes | S3: requests | S3: bytes |
|---|---:|---:|---:|---:|
| First push of 10,000 items | 2 | 6.8 MB sent | 10,003 | 10.8 MB sent |
| New device's first sync | 1 | 6.8 MB received | 10,002 | 10.8 MB received |
| Push of 1 change | 2 | 9 KB sent | 3 | 1.3 MB sent |
| Push of 100 changes | 2 | 211 KB sent | 102 | 1.4 MB sent |
| Sync with nothing new | 1 | 0 | 1 (`304`) | 0 |
| Pull of 100 changes | 1 | 267 KB received | 101 | 1.4 MB received |
| Pull of 1 change | 1 | 10 KB received | 2 | 1.3 MB received |

**On the emulator,** the round trips are the same and the bytes nearly so. The times:

| Step | git, 1,000 | git, 10,000 | S3, 1,000 |
|---|---:|---:|---:|
| First push | 1.6 s | 3.4 s | 5.6 s |
| New device's first sync | 1.3 s | 3.9 s | 1.5 s |
| Push of 1 change | 1.3 s | 1.2 s | 19 ms |
| Sync with nothing new | 0.6 s | 0.5 s | 2 ms |

- **git** costs a fixed two round trips to push and one to pull, whatever the size. Each takes 0.5 to 0.6 s from the
  emulator and about 90 ms from Linux, nearly all of it in reaching git daemon: the first run found the same with a plain
  `nc` and `git ls-remote`.
- **S3** costs one request per document, both ways. At a phone's 50 to 150 ms a request, sent one by one, a first push
  is one to three minutes for 1,000 items, and 8 to 25 minutes for 10,000 (33 s even on localhost). And the head, about
  130 bytes an item, is sent and fetched whole with every change: 1.3 MB for one change at 10,000 items.
- **Nothing new** is one round trip on both, the cheapest sync.

### History: what a new device downloads

1,000 tasks, edited 10,000 then 100,000 times in all, a sync every 100 edits; then a new device's first sync, on Linux.

| | 10,000 edits (100 syncs) | 100,000 edits (1,000 syncs) |
|---|---:|---:|
| git, full history | 5.0 MB, 0.6 s | 48.9 MB, 2.6 s |
| git, the tip only (depth 1) | 0.59 MB, 0.4 s | 2.6 MB, 1.0 s |
| S3 (it keeps only the latest documents) | 1.56 MB, 1,002 requests | not run |

- **A shallow fetch is the answer for git:** the tip is 8 to 19 times smaller than the full history, and a sync needs
  nothing older (each document carries its own Loro history). gix fetches shallow out of the box. Reading the database at
  an earlier sync (`Database::at`) does need the older commits.
- **Git's delta compression on Loro documents:** the server's repository after all these runs was 265 MiB packed
  without deltas and 47 MiB with them (`repack -F --window=250 --depth=50`): 5.6 times smaller. That repack took 7 and a
  half minutes on one CPU. As it was pushed, with git's own automatic repacks, it was 74 MiB.
- **S3 sends documents uncompressed:** 1.56 MB where git's pack carries the same tip in 0.59 MB. Compressing objects
  (zstd or deflate) would close most of that.
- **Peak memory:** 37 MB for the 100,000-edit run's writer, and 109 MB for a new device reading its 49 MB full history. On
  the emulator, 26 MB at 1,000 items and 43 MB at 10,000.

### Two devices pushing at once (100 tasks each)

Both change all 100 tasks and sync at the same moment (two threads, a barrier).

- **git:** one push is refused (the ref moved); that device pulls the other's 100 changes, merges and pushes again,
  in the same sync: 4 round trips. The other gets the merge with its next sync.
- **S3:** the same, refused by the conditional `PUT` of the head (`412`), in 304 requests. But the refused device had
  already written its 100 documents: **orphans**, which nothing references and nothing deletes. S3 needs a garbage
  collection (a lifecycle rule can't tell an orphan from a live object), or documents written only after the head is won.

### The app's size (arm64, stripped, `opt-level = "z"`, thin LTO)

| What the library holds | Size | Compressed (as an APK carries it) |
|---|---:|---:|
| sidedb alone (Loro, SQLite with FTS5, CEL, the bindings) | 7.9 MB | 3.5 MB |
| + gix, git:// only | 11.3 MB | 5.0 MB |
| + HTTPS (reqwest, rustls, aws-lc) | 15.1 MB | 6.6 MB |
| + S3 (rusty-s3, ureq) | 15.7 MB | 6.9 MB |

- A store delivers one ABI per device, so an app grows by about 6.9 MB to download.
- HTTPS is a quarter of it: reqwest and aws-lc. ureq (already there for S3) for git's HTTPS too, or ring in place of
  aws-lc, would share or shrink it; gix supports neither yet without work.

## What a transport to ship has to do

The spike's transports still build and sync, but they do none of this. The first four came after the first run, the
last two were there before it:

- **Say that a sync is alive** (ADR-015): a sync that goes 15 s without a sign of life counts as dead, and another handle
  starts its own. gix and S3 have to give that sign while they wait for the network (`list_beating`, `finish_beating`).
- **Give up on a silent connection** (ADR-015): git's own limits do it for the `git` program. gix and the HTTP client need
  a limit of their own.
- **Say what kind of failure it was** (SDB-96): offline, refused or other. For git that is worked out from the `git`
  program's messages, so gix's errors and S3's answers need a mapping of their own.
- **Follow a database that moved to a branch** (ADR-018), and make the branch when the host refuses the ref. A gix
  transport that knows only the ref misses what others write to the branch.
- **Keep the record of replicas** that trimming needs (`trim_floor`, the design's §4.2). Without it documents grow with
  every edit. The git transport's `replicas` file carries over to gix as it is; S3 needs the same record in its head.
- **Write and check `store.json`,** the format's version, which tells an older sidedb to stay away. The spike's do
  neither.

What else the releases mean for a phone:
- **The storage engine and the transports are private** (ADR-014), so an application can't bring a transport.
- **`GitRepository` opens a clone.** A phone has none: opening a database by where it is shared is the ADR's to design.
- **`SyncControl::Manual` (0.7.0) fits a phone:** the screens read and write and never wait for the network, and a
  background task syncs. sidedb still starts no threads.

## What the spike didn't do

- **No app, so no background sync.** The bindings generate, but no Android app was built (Gradle, an APK), so neither
  WorkManager nor a sync from a background task was tried, nor the app's size in a store.
- **No GitHub, no AWS:** throttling, real latency and costs per request are the ADR's to research; the round trips and
  bytes above are what it multiplies.
- **No iOS build.**

## What this means for the ADR

1. **gix is enough to fetch, not to push.** The ADR's choice of gix holds only with a push sidedb writes and keeps
   (receive-pack and a pack writer: small, and it works against git daemon), until gix has one. HTTPS pushes to GitHub
   were not tried.
2. **A gix transport has to match the `git` one** (the list above), as clones with either share one database. The
   branch, the failure kinds and the record of replicas are most of the work, more than the push.
3. **For S3, one object per document doesn't scale to a first sync.** The spike's layout shows the shape works
   (conditional writes give an atomic commit, a `304` makes an idle sync cheap), but a design needs **batches**: many
   documents per object (a pack, as git has), so a first sync is a few requests, and a head that isn't resent whole.
   Compress the objects, and garbage-collect the ones a refused commit leaves behind.
4. **A new device fetches shallow.** On git, depth 1; on S3, only the current objects. History stays where it is.
5. **An app grows by about 7 MB** with both transports; HTTPS is the part worth trimming.
6. **Next, before accepting the ADR:** a real Android app with a background sync, one run against GitHub over HTTPS,
   and one against S3 itself.

## What changed since the first run

The same scenarios on 0.3.0 (2026-12-19) and 0.9.0. No conclusion changed; the section on transports and the 10,000-task
figures are new.

| | 0.3.0 | 0.9.0 |
|---|---:|---:|
| Round trips and requests, every step | | the same |
| git, pull of 1 change among 1,000 | 1 KB | 8 KB |
| git, pull of 100 changes among 1,000 | 107 KB | 143 KB |
| git, new device, full history after 100,000 edits | 61.5 MB | 48.9 MB |
| git, new device, the tip after 100,000 edits | 2.2 MB | 2.6 MB |
| S3, new device after 10,000 edits | 1.45 MB | 1.56 MB |
| The library with both transports, compressed | 6.7 MB | 6.9 MB |

- **Why git's pulls differ isn't known.** The server chooses what a pack holds and how it is compressed, and its image
  isn't pinned to a version, so they needn't come from sidedb.
- **sidedb alone was given as 7.5 MB, too low:** without a transport the compiler could leave out part of the engine. That
  build now has a transport that does nothing.
- **The spike's code** needed one change for 0.9.0: a method that nothing used, and that called one no longer public, is
  gone.
