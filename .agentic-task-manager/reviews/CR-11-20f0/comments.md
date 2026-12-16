## examples/tasks/model.rs:34-51 · round 1 · t1
>             KindSchema::new()
>                 .field("title", FieldType::Scalar)
>                 .search("title")
>                 .field("description", FieldType::Text)
>                 .search("description")
>                 .field("project", FieldType::Scalar)
>                 .index("project")
>                 .field("priority", FieldType::Scalar)
>                 .index("priority")
>                 .field("due", FieldType::Scalar)
>                 .index("due")
>                 .field("done", FieldType::Scalar)
>                 .index("done")
>                 .field("completed_at", FieldType::Scalar)
>                 // One value holding the list, so a label can be taken off: a list field is only appended to
>                 .field("labels", FieldType::Scalar)
>                 .link(SUBTASK_OF, [TASK])
>                 .derived("open_subtasks"),

- [ ] **Hakan Serce** · 2026-12-16T05:23:00Z · c1
  what happens if schema changes in the next version of the app? Does sidedb provide any mechanism for schema evolution?
  - **claude:dfa9ff76** · 2026-12-16T05:23:43Z · c2
    Partly. sidedb handles the index side of a schema change on its own. Migrating the data itself is left to the application, and there is no helper for it yet.

    **What sidedb does today**
    - **Indexing and hook changes rebuild the index.** The index's signature records which fields each kind indexes, searches and derives, plus the hook's `version()` (`Schema::index_signature`, design §2.4 and §2.5). When `Store::open` sees a different signature, it rebuilds the index from the documents and derives every item again. So adding `index("x")`, a searched field, a derived field, or new hook rules just works on the next open.
    - **The documents are never rewritten by a schema change.** A schema is checked only when something is written: `put` refuses an unknown kind, an unknown field, a value of the wrong type, or a link the schema doesn't allow.
    - **An older app keeps a newer app's data.** A field an older app doesn't know is kept in the document and carried through sync, never dropped (§2.3). So two versions of the app can share a database.

    **What it doesn't do**
    - There is no stored schema version and no migration step. Renaming a field, changing a field's type (a scalar to text, say), or splitting a kind is the application's to do. It does so with ordinary changes, usually one `put_all` at startup that rewrites the old shape into the new one.
    - Those changes sync like any other edit. Two replicas that run the same migration write the same values: they converge, but sync reports each field as a concurrent write.
    - Reading tolerates old shapes: `Item::field` returns whatever the document holds. This example's `Task::from_item` falls back to a default for a missing field or one of the wrong type, so old items still read.
    - Removing a kind from the schema leaves its items in place: they still read, but can no longer be written.

    **For this example** (`tasks-1`): the safe changes are adding fields, indexing or searching more fields, and new derived data (bump the hook's version). Renaming `labels` or changing its type would need a startup migration as described above.

    Should I add a task for 0.1 that documents this (a "Schema changes" part of §2.3 and the README) and shows a startup migration in this example? Or would you rather design a real mechanism (a stored schema version and a `migrate` hook that runs once per replica) after 0.1? I'd do the docs and the example now, and leave the mechanism for later.
    - **Hakan Serce** · 2026-12-16T05:24:40Z · c3
      How would an app manage migrations without a schema version?
      - **claude:dfa9ff76** · 2026-12-16T05:25:04Z · c4
        Today it would have to do it by hand, and it's awkward. That's a fair argument for building a mechanism into sidedb.

        **What an app can do with 0.1 as it stands**
        1. **Migrate by shape.** Each migration step checks the item itself ("has `labels` as a list and no `tags`") and rewrites it with a normal change. Applying a step to an item already in the new shape changes nothing.
        2. **Keep its own version in each item:** a field such as `schema: 2`, which the app writes and reads. A migration step then reads "below 2" in place of guessing from the shape.

        Either way, the app has to run its migration:
        - **on every open, over every item:** a full scan, since sidedb keeps no record of how far each copy has migrated;
        - **after every sync, over what it pulled:** a copy still running the old app keeps writing items in the old shape, and they arrive with each pull.

        **Where this goes wrong**
        - An old version and a new version editing the same item at the same time each write their own shape. The merged item can hold both the old field and the new one. The next migration fixes that, but until then the item reads in a mixed state.
        - An old app reading a new item sees fields it doesn't know. They're kept, as §2.3 says, but the old app can't tell that the item is newer than it understands, so it can't refuse to edit it. Its edits to a field whose meaning changed would be wrong.
        - Every app would build the same scan-and-rewrite loop again.

        **What a mechanism in sidedb could look like** (for discussion; not designed yet)
        - `Schema::version(n)` for the application. sidedb writes the version into each item it writes, as part of the item's header, not as an app field.
        - `Hook::migrate(item, from) -> Change`. sidedb runs it, inside its own transaction:
          - for each local item below `n`, once, on open, keeping a per-item record in the index so a copy that is already migrated pays nothing;
          - for each pulled item below `n`, during the merge.
        - An item above `n` (written by a newer app) still reads, but writes to it are refused with a clear error, so an old app can't damage data it doesn't understand.
        - Two copies migrating the same item write the same values, so they converge. sidedb could also leave those writes out of the concurrent-write report.

        This changes what an item holds, so the encoding policy applies (§4.3): items written by 0.1 must stay readable, and an item without a version reads as version 0.

        **Choices**
        - **(a)** Ship 0.1 as is. Document the two manual patterns above and their limits, and plan the mechanism for 0.2. Adding a version later is compatible: items with none read as version 0.
        - **(b)** Build the mechanism before 0.1. This takes a design section, the change to the item's header, tests on the merge path, and fuzzing of the new header, which pushes the release back.

        I'd take (a): items without a version read as 0, so nothing written by 0.1 has to be rewritten when it arrives. Which do you want?
        - **Hakan Serce** · 2026-12-16T05:27:44Z · c5
          let's build the mechanism, and test it properly as well, creat a task and list here.
          - **claude:dfa9ff76** · 2026-12-16T05:28:55Z · c6
            Done: five tasks in the 0.1 sprint. The release (SDB-19) now depends on all of them.

            - **SDB-27 Design: schema versions and migrations** (P1). Review mode is blocker: nothing is built until you approve the design. It settles:
              - where the version lives;
              - whether the version is per kind or per schema;
              - the `migrate` hook, and when it runs (on open, in a merge);
              - refusing writes to an item a newer app wrote;
              - how an older copy's concurrent edit after a migration is kept;
              - the concurrent-write report;
              - the index signature, the encoding (§4.3) and security (§5).
            - **SDB-28 The version in each item, and refusing writes to newer items** (P1). Covers the API, the header key, import checks, an encoding fixture, fuzz seeds, and unit tests for every case.
            - **SDB-29 The migrate hook, on open and in a merge** (P1). Migrates once per item, re-migrates an older copy's late edit, rolls back a failing step, and has unit tests with fakes.
            - **SDB-30 Property, integration, multi-replica and fuzz tests** (P1):
              - property tests: mixed-version replicas converge, and no old replica's edit is lost;
              - integration on a real file: a v1 store opened by v2;
              - a compose test over git: three replicas, one staying at v1;
              - 5-minute fuzz runs.
            - **SDB-31 Example: a schema migration in the task manager** (P2). A real v1-to-v2 step, its test, and a "Changing the schema" part in the README.

            They run in that order: SDB-27, then 28, 29, 30. SDB-31 needs 29 and this task.

            This review (CR-11, SDB-22) still waits on your decision. I'll start SDB-27 now.
