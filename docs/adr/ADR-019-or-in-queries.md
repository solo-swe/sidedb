# ADR-019: OR in queries

- **Status:** proposed, 2026-12-29 (SDB-106), and built with it. Adds to [ADR-011](ADR-011-query-indexes.md) (filters)
- **Design:** §2.4, §6

## Context

Every condition of a `Query` is required. atm shows "the tasks of these sprints, or of no sprint", the backlog, in one
list, with its counts and its pages (SDB-IN-24). It wrote `is_in("sprint", [S3, S4, Null])`, which works because null
matches what `empty` does. Nothing said so, and it covers one field only.

## Decision

1. **`Query::any_of` takes conditions of which an item matches at least one:**

   ```rust
   let shown = Query::kind("task").eq("status", "open").any_of([
       Condition::is_in("sprint", ["S3".into(), "S4".into()]),
       Condition::empty("sprint"),
   ]);
   ```

   - `Condition` has the constructors `eq`, `is_in` and `empty`, each what the `Query` method of that name asks for. The
     conditions may be on one field or several.
   - The query's other conditions are all required, and another `any_of` too. So a query is an AND of ORs, which any mix of AND
     and OR can be written as.
   - `eq`, `is_in` and `empty` on the query are an `any_of` with one condition: there is one way a filter is run.
2. **It works wherever a query does:** lists, IDs, counts, counts by value, every order, pages, any kind, deleted items.
3. **The edges follow what a single condition does:**
   - An item that matches several conditions is listed, and counted, once.
   - No conditions match nothing, as `is_in` with no values.
   - A condition on a field that isn't indexed matches nothing, and so adds nothing to the others.
4. **How it is read:**
   - Conditions on one field are merged into one, so they cost what `is_in` with all their values does.
   - By ID, or when it matches few items, each condition's items are read from its own field's index, and joined.
   - A page in an order that has an index walks that index, and each row's columns say whether it matches. When a list's
     elements must be looked at, the matching items are collected first, as for a filter on a list today.

   Fifty of 10,000 tasks by three fields, from the middle, where most match: 0.10 ms, as with one plain condition. Collecting
   the items first took 3.6 ms. Without an index for the order it is 4 ms, against 1.3 ms for one plain condition.
5. **The command has one group:** each `--any-of` is one of its conditions, `FIELD=A,B` or `FIELD` alone for nothing in it.

   ```sh
   sidedb item list --kind task --eq status=open --any-of sprint=S3,S4 --any-of sprint
   ```

### Set aside

- **Saying only that null in `is_in` matches what `empty` does:** covers this one case, by a side door.
- **An AND inside an `any_of`:** can be written as several `any_of`. It can be added when a query needs it.
- **Who wrote an item, and when, in an `any_of`** ("created by Ada, or assigned to them"): they are kept in another table,
  and nobody has asked. `Condition` can gain them.
- **Several groups on the command line:** the flags would need a way to say where a group ends.

## Consequences

- Nothing existing changes: not the API, the stored data nor the index's format.
- `is_in` with a null among several values, in an order that has an index, gets the faster way too.
