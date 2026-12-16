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
