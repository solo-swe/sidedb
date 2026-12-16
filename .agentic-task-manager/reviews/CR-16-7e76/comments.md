## (the review) · round 1 · t1
- [x] **Hakan Serce** · 2026-12-16T08:26:47Z · c1
  Update readme with this and typical code example for looping through long-polling.
  - **claude:dfa9ff76** · 2026-12-16T08:28:32Z · c3
    Done in de993e5: a README section, *Syncing, and knowing what changed*, after *Use*. It has the typical loop: `sync_through` once, then `changes(since, 30 s)`; reload on `complete: false`; redraw by ID; flag conflicts; show the status; carry the cursor. It also shows how a short command calls it (`Since::Now`, zero timeout) and what a failed sync does.

    Note that the README now describes an API SDB-35 and SDB-36 will build, so it will be true before the 0.1 release, not before.

## (the review) · round 1 · t2
- [ ] **Hakan Serce** · 2026-12-16T08:26:47Z · c2
  Is this something we should think together with the migrate hook, at all? or not?
  - **claude:dfa9ff76** · 2026-12-16T08:28:32Z · c4
    Yes, in four places. I added them to §3.5 as *With migrations* (de993e5):

    1. **A migration is a change:** the open and merges log rows with source `Migration`, so a waiting store, in this process or another, sees migrated items come through like any other change.
    2. **`ItemChange.schema_version`** (and a `version` column in the log): an older app can tell which items are now newer than it, and can say "upgrade to edit this" before a write is refused with `NewerItem`.
    3. **The open migrates before the first call:** `Since::Now` doesn't report the open's migration, but a cursor kept from before the upgrade does.
    4. **A failing step in a sync needs your decision.** As SDB-29 is built, a step that fails in a merge fails the whole sync. In a long-poll loop every call would then fail the same way until the app is fixed. I propose refusing just that item instead (`Refusal::Migration { step, error }`, in `Changes::refused` and the `SyncReport`): the other items merge, and the item isn't pushed over, as §5 already does for a bad document. The open would still fail on a failing step, since nothing there came from elsewhere. If you agree, I'll make that change as part of SDB-35, which builds on SDB-29.

    While writing SDB-30's property test I also found that in the expand phase (`writable_from` an older version), a step must copy into the new field and never unset the old one. An older writer's concurrent edit to the old field can lose to the unset by Lamport time, and the step then never sees it. The README's example already copies. SDB-30 adds the rule to §2.6 and the README.

## docs/design.md:479 · round 2 · t3
>     let changes = store.changes(since, Duration::from_secs(30))?; // returns early when something changes

- [ ] **Hakan Serce** · 2026-12-16T08:31:26Z · c5
  ? will it always return something even when there is no change?
  - **claude:dfa9ff76** · 2026-12-16T08:31:58Z · c6
    Yes. On timeout it returns `Ok(Changes)` with no items and no refusals, the cursor unchanged (passing it again misses nothing), and the sync status as of now, so a status line stays current. It never returns an `Option` and never waits without end: a zero timeout returns at once, a long one when it's up. `Changes::is_empty()` tells the loop there's nothing to redraw. Added to §3.5 in 31e66d2.

    That commit also picked up SDB-30's §2.6 bullet, *A step copies; only a contract step unsets*, which was uncommitted in the same file. It belongs to SDB-30, and its review will list it.
