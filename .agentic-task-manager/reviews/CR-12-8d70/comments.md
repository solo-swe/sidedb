## (the review) · round 1 · t1
- [x] **Hakan Serce** · 2026-12-16T05:39:44Z · c1
  Give me some real life scenarios for migration, like upgarade of a single app, upgrade on one side where multiple apps on multiple machines access data, etc. And show me how the design handles the application.
  - **claude:dfa9ff76** · 2026-12-16T05:40:41Z · c2
    Below are seven scenarios, all using the task manager example.

    **The running example.** `tasks` version 1 keeps a task's project as a scalar field `project` holding the project's ID. Version 2 makes it a link, `in_project`, so that `links_of(project)` lists a project's tasks in one lookup. Its step:

    ```rust
    fn migrate(&self, item: &Item, to: u32) -> Option<Change> {
        match (item.kind().as_str(), to) {
            ("task", 2) => {
                let project = scalar_id(item, "project")?;           // nothing left in the old shape: None
                Some(Change::update(item.id())
                    .link("in_project", project)                      // ID derived from (item, rel, target, 2)
                    .unset("project")
                    .message("project as a link"))
            }
            _ => None,
        }
    }
    ```

    Running it on a task that is already in the new shape returns `None`. Running it on a task with both a link and a leftover `project` (scenario 3) links that project and unsets the field. If the project differs from the one already linked, that is a real conflict: the step keeps both links and leaves it to the app's `resolve`, or picks one. The app decides.

    ---

    ### 1. One app, one machine, no sync
    Alice upgrades `tasks` from v1 to v2 and runs `tasks list`.
    - `Store::open` finds every task below version 2 with one query on the index's version column.
    - It migrates them in transactions of 256. Each task gets one commit, `sidedb:v2 / project as a link`, plus the key `"2"` in its `schema` map. The derive hook runs again on each.
    - The next `tasks list` finds nothing below 2 and does no work.
    - **Crash midway:** each batch is atomic. The next open finds the rest and carries on.
    - **A broken step** (one that writes an unknown field) fails the open with `MigrationWrite`, naming the task and the step. Nothing of the failing batch is written. Alice's data is untouched, and v1 still opens it.

    ### 2. One person, two machines; the laptop upgrades first
    Alice has v2 on her laptop and v1 on her desktop. Both sync through `refs/tasks/data`.
    - The laptop migrates on open and pushes. The desktop (v1) pulls. Its tasks are now at version 2, newer than it knows.
      - **It reads them all:** `list`, `show` and `find` work. A v1 `list --project Home` no longer finds them, though, because v1 reads the `project` field and that field is gone.
      - **It can't change them:** `tasks complete X` fails with `NewerItem { item_version: 2, schema_version: 1 }`, and the app says "upgrade tasks to edit this".
      - Tasks the desktop **creates** are v1 tasks. It can edit them until the laptop's next sync migrates them.
    - **The issue this scenario exposes:** with the design as written, every version bump makes older apps read-only, even for a change they could live with. Proposal below.

    ### 3. The same, with a concurrent edit
    Before the desktop syncs, Alice moves task X to project Work on the desktop (v1: `set project`). Meanwhile the laptop migrated X to v2 (a link to Home, `project` unset).
    - The desktop pulls the laptop's push. The merge holds both changes: X is at version 2, and `project = Work` is back as a concurrent write to the old field. The desktop doesn't migrate X, because X is newer than the desktop knows.
    - The desktop pushes the merged X. Its edit is in a commit stamped `sidedb:v1`.
    - The laptop pulls. X is at 2, but the import brought a v1 commit, so it runs `migrate(X, 2)` again. The step finds the leftover `project = Work`, links Work and unsets the field.
      - X now has two links, Home and Work: the earlier migration's and Alice's later move. The step, or `resolve`, picks Work. That is an app rule like any concurrent write.
    - The laptop pushes. Both machines converge, and **Alice's move from the desktop is not lost.**

    ### 4. A team; upgrades roll out over a week
    Ten people. On Monday everyone runs v1. By Friday, some run v2, some run v3 (v3 adds a step that turns `due` from text into a number), and two still run v1.
    - Each item's version is the highest key in its `schema` map. Every replica agrees on it after a sync.
    - A **v3** replica pulling a v1 person's edit runs steps 2 and 3 from 1. A **v2** replica pulling an item at v3 reads it and doesn't write it. The **v1** people can read everything.
    - **Two people upgrading at the same moment** both migrate the same items offline. Their writes are equal scalar values, and the links get the same derived IDs, so the merge converges to one shape. The concurrent-write report leaves out equal values, so nobody sees a fake conflict.
    - **Convergence** doesn't depend on who upgrades when, because steps are idempotent and depend only on the item. SDB-30's property tests check this with random orders and mixed versions.

    ### 5. Two apps on one machine, one file
    `tasks` (CLI) and `tasks_web` share `tasks.sqlite`. Alice upgrades the CLI to v2 and leaves the web server, still v1, running.
    - The CLI opens and migrates the file's tasks: one writer, through SQLite's lock.
    - The running web server's next query reads them at v2. Its writes to them get `NewerItem`, which it shows as "upgrade the web app". Restarting it at v1 doesn't migrate anything back, because there is no downgrade (scenario 7).
    - Restarted at v2, its open finds nothing to migrate: the CLI already did it.

    ### 6. Another app sharing the ref, with its own kinds
    atm and a reporting tool both sync one ref. The reporting tool has only a `report` kind.
    - Tasks are a kind the reporting tool doesn't have, so it never migrates them. It carries them through sync untouched, as it does today. Its own `report` kind has its own version and migrates on its own.

    ### 7. A bad migration, or a downgrade
    - **A bug in v2's step:** don't roll back. Ship v3 with a step that repairs it. Old values are still in each item's Loro history (`Store::history`) unless the item was trimmed past them, so a repair can recover them.
    - **A downgrade to v1** after migrating: the items stay at v2. v1 reads them and refuses writes to them. Nothing is lost; upgrading again restores editing.

    ---

    ### The proposal: compatible versions
    Scenario 2 shows the design is too strict. Many schema changes are additive or reversible, and older apps could keep editing if they were allowed to. The common pattern is **expand, then contract**:
    - **v2 (expand):** add the link and *keep* `project` in step with it.
      - v1 apps keep editing `project`.
      - Each v1 edit arrives at a v2 replica stamped v1, and the step runs again to update the link from the field. This is exactly the re-migration of scenario 3.
    - **v3 (contract), weeks later, once no one runs v1:** unset `project`. Only now are v1 apps read-only.

    To allow this, a version would declare **the oldest version that may still write it**:
    - `KindSchema::version(2).writable_from(1)`. The default is the version itself: writable only from that version, as the design says now.
    - In the item: the value of key `"2"` is the floor, `1`, instead of `true`. An item's floor is the value at its highest key. Every replica at the same version writes the same value, so it merges cleanly.
    - `put` refuses only when the app's version is below the item's floor (`NewerItem` names both).
    - Nothing else changes. The re-migration in a merge already handles edits from older writers.

    Should I add `writable_from` to §2.6, with scenarios 2 and 3 as the design's worked examples? My view: without it, every schema change forces everyone to upgrade at once, which works against the reason for syncing local copies in the first place.
    - **Hakan Serce** · 2026-12-16T05:51:08Z · c3
      How will writable_from protect  an old version from updating a record and loosing all the fields they are not aware of?
      - **claude:dfa9ff76** · 2026-12-16T05:51:46Z · c4
        `writable_from` isn't what protects fields an older app doesn't know. sidedb's write model already does that, and it holds with or without this design.

        **Why an old app can't drop fields it doesn't know**
        - A `put` never replaces a record. A `Change` is a list of operations on the item's Loro document: set this field, unset that one, add this link, insert this text. Fields the change doesn't name aren't touched, whether or not the writer's schema knows them.
        - There is no "save the whole record" operation in the API. So v1, when it updates task X, writes `title`, and the `in_project` link or the `estimate` field v2 added stays as it was.
        - An old app can't write a field it doesn't know either: `put` refuses it with `UnknownField`.
        - This is tested today, in `src/store/tests.rs`, `fields_a_newer_schema_wrote_are_carried_through`. An older app renames an item that a newer app gave `estimate` (a scalar) and `log` (text). After the sync, the newer app still has both, and the older app was refused when it tried to set `estimate`.
        - The design's §2.3 rule ("an unknown field … is kept and carried through, never dropped") is that test.

        **What `writable_from` is for: fields both versions know, whose meaning changed**
        The real risk with an older writer isn't loss. It's a write that is valid in v1's terms and wrong in v2's:
        - v2 keeps the field `due` but writes it as a number. v1 writes `"2026-12-20"` into it.
        - v2 moves the project to a link. v1 sets `project`, which v2 no longer reads.

        `writable_from(1)` is the application's promise that v2 can absorb v1's writes. Either v2 didn't change the meaning of any field v1 writes, or v2's step repairs a v1-shaped write when it runs again (the `project` case: the step turns the leftover field into the link). Without that promise, which is the default, v1 is refused (`NewerItem`) and can't make such a write at all.

        **One way an app can still lose data, and why sidedb can't stop it**
        A scalar holding a whole object or list is one value, last writer wins. The task example's `labels` is one: a list held in one scalar, so that a label can be removed. If v2 starts storing more inside that value (say `{"name": …, "color": …}` per label) and v1 rewrites the list, v1's write replaces it and drops what v2 added.
        - To sidedb that is an ordinary write to a field v1 knows.
        - The rule for applications: new data goes into new fields, never inside a value an older version rewrites. A version that breaks this rule must not declare `writable_from` an older one.
        - I'll put this rule in §2.6, next to the step rules.

        **What sidedb checks, and what it can't**
        - Checked: a v1 write only names fields in v1's schema, with v1's types. Fields v1 doesn't know are never touched. With the strict default, v1 can't write a v2 item at all.
        - Not checked: whether v2 still understands v1's writes. That depends on what the fields mean, which sidedb doesn't know, so it stays the application's declaration. Strict is the default, so forgetting to declare anything is safe.

        **Tests** (added to SDB-30's plan):
        - Property tests: mixed-version replicas where v1 edits items that v2 has extended; after convergence, every field v2 wrote is still there.
        - A unit test for each refusal: v1 against a v2 item with no `writable_from` (refused), with `writable_from(1)` (allowed), and with `writable_from(2)` against a v1 writer (refused).

        If that answers it, I'll add `writable_from`, the "new data in new fields" rule and scenarios 2 and 3 to §2.6, and start round 2.
        - **Hakan Serce** · 2026-12-16T05:56:22Z · c5
          This is good, can you document that in the readme with an example in a section. Also this property of sidedb should go into the intro parts of README, talking about Why? and How? sections
          - **claude:dfa9ff76** · 2026-12-16T05:58:08Z · c6
            Done, in round 2 (commit c4bac03).

            **README**
            - **New "Why" and "How" sections in the intro.**
              - "Why" adds surviving the application changing: old and new versions editing the same items for weeks, with neither erasing the other's writes.
              - "How" explains that a write is a set of operations, never a whole record, so an older app keeps a newer app's fields. It also covers versions per kind and the `migrate` hook.
            - **A "Changing the schema" section with a worked example.** Task projects move from a field to a link:
              - version 2 expands (`writable_from(1)`, with its `migrate` step in code);
              - what happens machine by machine: Alice's laptop and her desktop, the desktop's edit absorbed, two machines migrating at once;
              - version 3 contracts;
              - the three rules a step keeps, including "new data goes into new fields".

            **Design §2.6**
            - `writable_from(m)`: the value of each version key in the `schema` map is now the version's floor. `put` refuses only below the item's floor.
            - A part on what protects what: per-field writes and `UnknownField` protect unknown fields; the floor protects meaning; and the one case sidedb can't check (a value rewritten whole).
            - Every scenario from c2, written up as worked examples.
            - §5 is updated for the floor, and so is the test plan.

            **Tasks.** SDB-28 (the version and the floor) and SDB-30 (property tests for unknown fields surviving older writers, and expand then contract over git) now include all of this.

            The README's example uses the API SDB-28 and SDB-29 will add, and the README isn't compiled as a doctest. SDB-31 puts the same migration into the task manager example, where it is compiled and tested.

## (the review) · round 2 · t2
- [ ] **Hakan Serce** · 2026-12-16T06:09:19Z · c7
  Can we use git tagging or commit history to go back in time with the db or is it not possible with refs?
  - **claude:dfa9ff76** · 2026-12-16T06:09:52Z · c8
    Yes, the data is there. Reading it is half built, and going back has to be done as a forward change, never by moving the ref.

    **What the ref's history already holds**
    - Every sync that pushes adds one commit to the data ref (`refs/tasks/data`), whose parent is the commit it fetched (§3.2). So `git log refs/tasks/data` is the database's history, one entry per push, with the author the app named (`with_author`).
    - **Each commit's tree is the whole database at that moment:** one blob per item, each a full Loro snapshot. Any past commit can be read on its own, without the commits around it.
    - **Trimming doesn't erase it.** Trimming (§4.2) only shortens what newer blobs hold. The old commits keep their old blobs, so git's history is a backup that Loro's trimming never touches.
    - **Tags work.** `git tag tasks-before-v2 refs/tasks/data` names a commit, and `git push origin tasks-before-v2` shares it. sidedb never syncs to `refs/tags/` (it refuses a data ref there), but reading one is fine.

    **The limits**
    - **Granularity is one sync,** not one write. Edits that haven't been pushed yet aren't in git. Within one item, Loro's own history has every write (`Store::history`; `LoroDoc::checkout` can rebuild any version), back to the last trim.
    - **A forced rewrite of the remote ref** can orphan old commits, and the server's gc can then remove them. A tag keeps the commit alive.

    **What's missing to use it**
    - **Reading a past state.** `sidedb export` and `GitRepository::export` take a ref name today, not a commit or a tag. Adding `--at <commit or tag>` is small: the code already reads a commit's tree (`ls-tree` on the commit). A `sidedb log` would list the ref's commits: time, author, items changed.
    - **Going back.** Pointing the ref at an old commit (`git push --force`) doesn't work, and §5 says why: every replica still holds the newer changes, and its next sync merges them over the old state and pushes them back. Loro never loses a change it has seen. Going back has to be **a new change that sets every item back** to its state at that commit. That would be a `Store::revert_to(commit)`: one commit per item changed, so the revert syncs like any edit, appears in history, and can itself be undone. Items created since then get a tombstone, so they can be restored.
      - It runs into the same limit as migrations: text, lists and counters can't be set back exactly by a forward write. A text field goes back by deleting and inserting text, which merges with a concurrent edit; a list or counter goes back by its difference. That's part of designing it.

    **How it ties into migrations.** It's the safety net for a contract step: tag the ref before version 3 drops the old field, and if the step was wrong, read the tag to repair the data (the "bad step" scenario in §2.6). No new mechanism is needed for that beyond reading at a commit.

    **Proposal**
    - Not part of SDB-27. Two tasks for the backlog, after 0.1:
      1. Reading at a point in time: `--at` in `sidedb export` and `GitRepository::export`, plus `sidedb log`.
      2. `Store::revert_to`, designed first, given the text, list and counter question.
    - One line in §2.6 now: "Before a contract step, tag the data ref; the tag is a readable backup."

    Should I add the two backlog tasks and the line? Or do you want reading at a point in time in 0.1? It's the smaller of the two.
    - **Hakan Serce** · 2026-12-16T06:16:44Z · c9
      these should be part of SDB-27 design and implementation tasks for this sprint. Both of them.
      - **claude:dfa9ff76** · 2026-12-16T06:18:48Z · c10
        Done: round 3 (commit 4d0245d) adds [§4.5 Going back in time](docs/design.md#45-going-back-in-time), and two tasks in the 0.1 sprint. The release depends on both.

        **The design, in short**
        - **Reading:**
          - `GitRepository::log`: the ref's commits, with time, author, message and the items each changed.
          - `GitRepository::database_at(db, commit or tag)`: a commit must be in the database's history; a tag may point anywhere but must hold a database.
          - An export at a point is the existing `export` on that `GitDatabase`.
          - Command: `sidedb log` and `sidedb export --at <commit or tag>`. Both write nothing.
        - **Setting back:** `Store::revert_to(past_state, ids)`. It writes a forward change, one commit per item, never a moved ref: a forced ref would be merged over by every replica holding newer changes. For each item it compares the past item with the current one:
          - scalars are set or unset;
          - text goes through `LoroText::update`, a diff, so a concurrent edit elsewhere in the text survives;
          - list entries are diffed by value, since a deleted entry can't come back, only an equal one;
          - counters change by the difference;
          - links are removed or added back under their own IDs;
          - an item created since gets a tombstone.
        - **Migrations:** versions are never set back. If the past item is at an older version, the migration's steps run on the reverted item in the same commit, so the result is the past state in today's shape.
        - **What it leaves alone:** fields the schema doesn't know (counted in the report), and items above the floor (listed).
        - **A revert can be undone** with another `revert_to`, to the commit the revert pushed.
        - **Where it lives:** in the library, not in the `sidedb` command, which never writes. The task manager example gets `tasks revert --to <commit or tag>`.
        - **Before a contract step, tag the data ref.** This is in §2.6's bad-step scenario and in the README's example.
        - **Security:** past blobs get the sync's checks; `rev` goes after `--end-of-options`; tag names are checked as refs. All of this is in §5.

        **README:** "Why" now includes going back to an earlier state. "How" has a bullet on the ref's history as the database's history. The "Changing the schema" example tags the ref before version 3.

        **Tasks**
        - **SDB-32** Reading a database at a commit or a tag, and its log. It runs after this design.
        - **SDB-33** `Store::revert_to`. It runs after SDB-32 and SDB-29, since it reuses the migration steps. Its tests:
          - unit tests per value type and case;
          - on real git, a revert synced against a replica that edited concurrently;
          - a property test: a revert to any point converges.

        One choice to check: **per-item undo from Loro's own history** (one item, back to any single write, not just to a push) would reuse the same revert with `LoroDoc::fork_at`. I've left it for later, as §4.5 says. Tell me if you want it in too.
        - **claude:dfa9ff76** · 2026-12-16T06:47:27Z · c11
          Round 4 (commit 1a35168) adds per-item undo, as you asked in chat: §4.5, *One item, to one of its commits*.

          - `Store::revert_item(id, commit)`: one item back to what it was right after one of its own commits, write by write. It works without git, so on the folder transport too.
          - `Commit::id` (peer and counter) names a commit in `Store::history`.
          - The past item comes from `LoroDoc::fork_at` the commit, and is written by the same comparison as `revert_to`: the same rules for every value type, the version and its migration steps, unknown fields and the floor.
          - A commit a trim dropped can't be named: `Error::UnknownCommit`.
          - **Concurrent commits:** going back to a commit also undoes another replica's edit made concurrently with it, since that edit isn't in the commit's past. The application shows the commits in order, so a person sees what they go back past.
          - The task manager example gets `tasks undo <task> [--to <commit>]`.
          - The README's "How" mentions it.

          SDB-33 now covers it, with its tests (each commit, the first, the last, a trimmed one, past a concurrent commit, without git) and the property test.
