# Spike: sidedb in a mobile app, syncing through gix and S3

SDB-54, for the general-purpose ADR (SDB-52). The question: does sidedb work on a phone, sharing a database through
a git host or an S3 bucket, with no server of its own? The code is throwaway, in `spikes/mobile/` (its README says how
to run it); these are its figures, measured on 2026-12-19.

**In short:** yes, with two things to design first. sidedb's engine runs unchanged on Android, behind two new
transports: one through gitoxide (gix) and one through S3, both small. A sync with nothing new is one round trip on
either. But gix can't push yet, so the spike pushes by speaking git's receive-pack protocol itself. And the S3
layout tried here, one object per document, takes one request per document: fine for a few changes, far too many for
a first sync over a phone's network.

## What was built

- **The engine, unchanged.** The spike plugs its transports into sidedb's `Store` through the module the fuzzer uses
  (`sidedb::fuzzing`, built with `--cfg fuzzing`; the spike adds `ReplicaRecord` to it, the one change to sidedb).
- **A gix transport.** sidedb keeps a hidden bare repository per database (no clone, no `git` program), with the tree
  sidedb's git-ref transport writes (`items/<xx>/<id>.loro`). `list` is a gix fetch of the data ref (a pack only when
  it moved); `finish` writes the blobs, the changed trees and a commit, then pushes. **gix 0.91 has no push**: the
  spike sends `old new ref` and a pack it writes itself (whole objects, no deltas) over gix's transport, about 120
  lines. A push the remote refuses because the ref moved is the sync's conflict; sidedb pulls and pushes again.
- **An S3 transport.** Each document is an object named by its content's hash, written once; `head.json` lists every
  item's object and version. A sync commits with one conditional `PUT` of the head (`If-Match` its ETag, or
  `If-None-Match: *`); a `412` is a conflict. `list` is a `GET` of the head with `If-None-Match`: a `304` when nothing
  changed. Requests are signed by rusty-s3 and sent by ureq (blocking, rustls, no async runtime).
- **Credentials from the application.** Both transports take what an app's credential provider gives: a user name
  and token for HTTPS git, keys for S3. Neither stores a secret or shows UI.
- **Bindings.** UniFFI generates the Kotlin API (`run_scenario`, records for each location and measurement): it
  builds and generates. iOS wasn't built: there's no Mac at hand.
- **Where it ran.** On Linux, and on an Android 35 x86_64 emulator (KVM, 2 cores, in a container). The shared homes ran
  locally: git daemon, and RustFS 1.1.0 for S3 (MinIO publishes no images any more). Neither is GitHub or AWS: times
  below are this machine's and say little about a phone network; counts of round trips and bytes carry over.

## Figures

### A first sync, changes, and nothing new (1,000 tasks)

Each task has a title, a status and a paragraph of text. *Round trips* are git fetches and pushes, or S3 requests.

| Step | git: round trips | git: bytes | S3: requests | S3: bytes |
|---|---:|---:|---:|---:|
| First push of 1,000 items | 2 | 686 KB sent | 1,003 | 1.07 MB sent |
| New device's first sync | 1 | 934 KB received | 1,002 | 1.07 MB received |
| Push of 1 change | 2 | 7 KB sent | 3 | 132 KB sent |
| Push of 100 changes | 2 | 100 KB sent | 102 | 240 KB sent |
| Sync with nothing new | 1 | 0 | 1 (`304`) | 0 |
| Pull of 100 changes | 1 | 107 KB received | 101 | 240 KB received |
| Pull of 1 change | 1 | 1 KB received | 2 | 132 KB received |

- **git** costs a fixed two round trips to push and one to pull, whatever the size. On this machine each took about
  90 ms from Linux, all of it git daemon starting `upload-pack` (a plain `git ls-remote` takes the same). From the
  emulator each took 500 ms, also with a plain `nc`, so that is the emulator's path, not gix.
- **S3** costs one request per document, both ways. The first push of 1,000 items took 3.9 s even on localhost; at a
  phone's 50 to 150 ms a request, sent one by one, that is one to three minutes. And the head, about 130 bytes an
  item, is sent and fetched whole with every change: 131 KB for one change at 1,000 items, so about 1.3 MB at 10,000.
- **Nothing new** is one round trip on both, the cheapest sync (2 ms to S3 from the emulator).

### History: what a new device downloads

1,000 tasks, edited 10,000 then 100,000 times in all, a sync every 100 edits; then a new device's first sync.

| | 10,000 edits (100 syncs) | 100,000 edits (1,000 syncs) |
|---|---:|---:|
| git, full history | 5.2 MB, 0.9 s | 61.5 MB, 2.3 s |
| git, the tip only (depth 1) | 0.52 MB, 0.6 s | 2.2 MB, 0.7 s |
| S3 (it keeps only the latest documents) | 1.45 MB, 1,002 requests | not run |

- **A shallow fetch is the answer for git:** the tip is 10 to 28 times smaller than the full history, and sidedb needs
  nothing older (each document carries its own Loro history). gix fetches shallow out of the box.
- **Git's delta compression on Loro documents:** the server's repository after these runs was 202.7 MB packed
  without deltas and 60.3 MB with them (`repack -F --window=250 --depth=50`): 3.4 times smaller. git's own
  automatic repack reached 73.8 MB. Successive versions of a Loro document delta well.
- **S3 sends documents uncompressed:** 1.45 MB where git's pack carries the same tip in 0.52 MB. Compressing objects
  (zstd or deflate) would close most of that.
- Peak memory: 36 MB for the 100,000-edit run's writer, 122 MB for a new device reading a 61 MB full history; under 25
  MB on the emulator at 1,000 items.

### Two devices pushing at once (100 tasks each)

Both change all 100 tasks and sync at the same moment (two threads, a barrier).

- **git:** one push is refused (the ref moved); that device pulls the other's 100 changes, merges and pushes again,
  in the same sync. A second sync on each finds nothing more: they converge.
- **S3:** the same, refused by the conditional `PUT` of the head (`412`). But the refused device had already written
  its 100 documents: **orphans**, which nothing references and nothing deletes. S3 needs a garbage collection (a
  lifecycle rule can't tell an orphan from a live object), or documents written only after the head is won.

### The app's size (arm64, stripped, `opt-level = "z"`, thin LTO)

| What the library holds | Size | Compressed (as an APK carries it) |
|---|---:|---:|
| sidedb alone (Loro, SQLite with FTS5, CEL, the bindings) | 7.5 MB | 3.3 MB |
| + gix, git:// only | 11.0 MB | 4.8 MB |
| + HTTPS (reqwest, rustls, aws-lc) | 14.7 MB | 6.4 MB |
| + S3 (rusty-s3, ureq) | 15.4 MB | 6.7 MB |

- A store delivers one ABI per device, so an app grows by about 6.7 MB to download.
- HTTPS is a quarter of it: reqwest and aws-lc. ureq (already there for S3) for git's HTTPS too, or ring in place of
  aws-lc, would share or shrink it; gix supports neither yet without work.
- sidedb's own 7.5 MB includes what an app never calls (its command line, through clap); a feature for the CLI would
  trim it.

## What the spike didn't do

- **No app, so no background sync.** The bindings generate, but no Android app was built (Gradle, an APK), so neither
  WorkManager nor a sync from a background task was tried, nor the app's size in a store. That is a day's work on its
  own, worth doing once the ADR settles the transports.
- **No GitHub, no AWS:** throttling, real latency and costs per request are the ADR's to research; the round trips and
  bytes above are what it multiplies.
- **No trimming:** neither transport keeps the record of replicas that sidedb's history trimming needs
  (`Transport::trim_floor`), so documents grow with every edit. The git-ref transport's `replicas` file carries over
  to gix as it is; S3 needs the same record in its head.
- **iOS:** not built.

## What this means for the ADR

1. **gix is enough to fetch, not to push.** The ADR's choice of gix holds only with a push sidedb writes and keeps
   (receive-pack and a pack writer: small, and it worked first time against git daemon), until gix has one. HTTPS
   pushes to GitHub were not tried.
2. **For S3, one object per document doesn't scale to a first sync.** The spike's layout shows the shape works
   (conditional writes give an atomic commit, a `304` makes an idle sync free), but a design needs **batches**: many
   documents per object (a pack, as git has), so a first sync is a few requests, and a head that isn't resent whole.
   Compress the objects, and garbage-collect the ones a refused commit leaves behind.
3. **A new device fetches shallow.** On git, depth 1; on S3, only the current objects. History stays where it is.
4. **An app grows by about 7 MB** with both transports; HTTPS is the part worth trimming.
5. **Next, before accepting the ADR:** a real Android app with a background sync, one run against GitHub over HTTPS,
   and one against S3 itself (AWS honours `If-Match` on `PUT` since 2024; the spike's figures came from RustFS).
