## (the review) · round 1 · t1
- [ ] **Hakan Serce** · 2026-12-16T05:39:44Z · c1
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
