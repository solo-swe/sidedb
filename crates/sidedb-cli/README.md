# sidedb-cli

The `sidedb` command, for databases written by the [sidedb](https://crates.io/crates/sidedb) library and synced over
git. Each command parses its arguments, calls one method of the library and prints what it returns: a line each by
default, one value in full for `show`, and JSON with `--json` (a line per item or entry).

```sh
cargo install sidedb-cli
cd my-clone
sidedb db create tasks --schema schema.json         # a database, with its first schema
sidedb db set-default tasks                         # commands without --db use it
sidedb item create task --set title=Sign-in --set status=open
sidedb item list --eq status=open --order created:desc
sidedb item search sign-in --json
sidedb item show 0190f0e0-…                         # an item in full: fields, links, derived fields
sidedb item update 0190f0e0-… --read-at 7:12 --set status=done --message 'shipped'   # the version `show` gave
sidedb item history 0190f0e0-…                      # its revisions: ID, time, who, fields, message
sidedb schema update rename.json                    # a new schema version, from a lens
sidedb event count --width 7d --by-group            # what the schema's events count, a week each
sidedb log                                          # each sync: ID, time, author, items, message
sidedb item list --at v1.2 --json                   # the items as they were at a tag, or a sync `log` lists
sidedb sync                                         # synced tasks: 2 items in, 1 item out
sidedb status                                       # tasks	synced …	next sync …
sidedb changes                                      # every item, then each change as it comes
```

It runs in a git clone (`--repo <path>` runs it in another), and never takes a database's path: a database is named,
with `--db <name>` or the clone's default (`sidedb db set-default`). Without either, a command that needs a database
fails, saying so: it never guesses. `--author 'Name <email>'` writes as someone other than the clone's git user.

## Commands

| Command | What it does |
|---|---|
| `db list [--include-deleted]` | each database: its name and item count |
| `db show` | a database in full: items, replica, schema version, sync settings and status |
| `db create <name> [--schema FILE]` | a new database, with its first schema from a JSON file |
| `db update [--sync manual\|scheduled] [--sync-every D] [--sync-after-write D] [--backoff-cap D] [--author-mode full\|name-only]` | this clone's settings for the database |
| `db delete`, `db restore` | deletes a database, or undoes its latest deletion |
| `db revert --to <sync or tag>` | sets every item back to how it was then, as a change of its own |
| `db set-default <name>`, `db show-default`, `db clear-default` | the database commands use without `--db` |
| `item list`, `item search <text>` | the items a query or a search finds, of one kind with `--kind` |
| `item ids`, `item count` | what `item list` lists, as IDs or a number, without reading the items |
| `item count --kind <KIND> --by <FIELD>` | how many of them have each value of an indexed or derived field, or each element of a list |
| `item show <ID>...`, `item links <ID>` | items in full; the links to and from one |
| `item create <kind>`, `item update <ID> --read-at <VERSION>` | writes, with `--set`, `--unset`, `--set-text`, `--insert-text`, `--delete-text`, `--push`, `--increment`, `--link`, `--unlink`, `--message`, applied in order |
| `item delete <ID>...`, `item restore <ID>...` | deletes items, or brings them back |
| `item import <file or ->` | changes as JSON lines, all in one transaction |
| `item history <ID>`, `item revert <ID> --to <revision>`, `item trim <ID>` | an item's revisions, oldest first (or `--newest-first`); sets it back to one; drops its history |
| `clash list [--item ID] [--kind K]`, `clash settle <CLASH> --value V` or `--unset` | the fields replicas wrote apart that no one settled yet, with each value and who wrote it; settles one |
| `schema list`, `schema show [--version V]`, `schema update <file>` | the schema's versions; one in full; a new one |
| `event list`, `event count --width D [--by-group]` | the events the schema derives, oldest first (`--newest-first` for `event list`) |
| `sync [--if-due] [--message M]`, `status` | syncs now, or only when a sync is due; how syncing goes |
| `doctor [--db NAME]` | checks the health of each database the clone keeps, or one; fails when it finds an error |
| `log` | the database's syncs, newest first |
| `changes [--since CURSOR]` | the items, then each change, until stopped |

An update names the version of the item it was made from, which `item show` and an item's JSON give as `version`. What
changed since is merged with it; when the two give one field different values, nothing is written and the command
fails: read the item again. It prints the version it wrote, for the next update. In a file for `item import`, an update
is `{"update": "<ID>", "read_at": "<VERSION>", "ops": […]}`.

Reads take `--at <sync or tag>` to read the past, and `--schema-version <V>` to read at an older schema. A value
starting with `-` is written `--at=<value>`. `sidedb <command> --help` lists every flag.

`item list`, `item ids`, `item search`, `item history`, `clash list`, `event list` and `log` take `--limit N`; without it they list
everything, and a search its first 1,000 matches. When the limit leaves some out, a last line says where the rest
starts: `next`, a tab and a position, or `{"next": "…"}` with `--json`. `--after <position>` goes on from there.

## Sync

Sync is sidedb's: no application needs to be running for a database to be shared, and no command does anything about
it but `sync`.

- Every command works on the clone's own copy, which syncs when a sync is due: at most once a minute by default, and
  soon after a write. A sync that fails doesn't fail the command; it tries again later, backing off, and `status`
  shows the failure.
- `sidedb sync` syncs every database the clone holds and every one its remote shares: in a new clone, that is how the
  shared databases arrive. `--db <name>` syncs one.
- `sidedb db update --sync manual` syncs a database only when asked. A clone without a remote syncs nothing, and
  `sidedb sync` says why.
- `sidedb status` shows how syncing goes, a line per database, separated by tabs: when it last synced (UTC), or
  `never synced`; the failure since, if one came after it, with how many in a row and the first line of what git said;
  when it syncs next (`syncs when asked` when manual, `can't sync` without a remote); and `writes not shared yet` when
  it has writes no sync has pushed:

  ```
  tasks	synced 2026-12-17 09:12:04 UTC	failed 2026-12-17 09:40:31 UTC (3 in a row): git ls-remote: fatal: …	next sync 2026-12-17 09:48:31 UTC	writes not shared yet
  ```

**A branch `sidedb/db/<name>`** may appear in your repository. A database is kept beside your branches, but some hosts take
only branches and tags: there sidedb makes this branch, and every clone follows it by itself.

- Leave it there, and never merge it into your code. If someone deletes it, the next sync makes it again.
- Your host's rules for branches apply to it: a rule that asks for a pull request on every branch must except
  `sidedb/db/*`.
- `git config sidedb.<name>.place branch` uses a branch from the start, and `ref` never makes one. One person's choice of
  `branch` is enough: the others follow.
- A clone with sidedb 0.7 or older doesn't see the branch. Upgrade it.

## When something seems wrong

`sidedb doctor` checks every database the clone keeps, also one too damaged for `db list` to show:

```
tasks: 1 error, 1 warning
  error    index      1 item differs from its document (search), a defect in sidedb to report: 0190f0e0-…
  warning  links      1 link to items that aren't here, which a sync may bring, held by 1 item: 0190f0e4-…
  checked  file, schema, 1,205 documents, 1,204 items' index, 318 links, sync, clashes
```

- An **error** is a database that is damaged, whose lists and searches may be wrong, or that this sidedb can't write. The
  command then fails.
- A **warning** is something a sync, the next open or a person settles: a link to an item that isn't here yet, a sync that
  fails, clashes to settle.
- It reads each database as it is: it opens, repairs, changes and syncs nothing. It reads every document, so it takes as
  long as rebuilding the index does.

## Deleting

- `sidedb db delete` deletes a database. It is a change like any other: its next sync deletes it in every replica. The
  items are set aside, never removed, and the database reads as empty.
- `sidedb db restore` undoes the database's latest deletion: its items come back, with every change made to them.
- **No purge:** data that went into sidedb can't be erased with sidedb's commands. It stays in the replicas, the remote
  and the git history sync shares.

## Its schema

The schema lives in the database, as a chain of versions synced with it
([the schema guide](https://github.com/solo-swe/sidedb/blob/main/docs/SideDBSchemaGuide.md): every operation, the
file's forms, and examples). `sidedb schema update <file>` adds a version from a JSON file, a lens from the latest
version:

```json
{"lens": [{"op": "rename_field", "kind": "task", "from": "owner", "to": "assignee"},
          {"op": "add_field", "kind": "task", "field": "priority", "type": "scalar", "default": 4}]}
```

A lens that doesn't apply is refused, naming the operation. Nothing is rewritten: each application goes on reading
and writing at its own version, and its derived fields and events
([the derived data guide](https://github.com/solo-swe/sidedb/blob/main/docs/SideDBDerivedDataGuide.md)) are derived by
every replica.

## What it prints

- An item's JSON has its ID, kind, version, fields, links, who created and last updated it and when (UTC milliseconds), and
  `"derived"`: what its schema's expressions derive for it. A clone writes as its git `user.name` and `user.email`;
  `sidedb db update --author-mode name-only` keeps the email out, since what goes in a database syncs to every replica
  and can't be purged. It is what the writer's git said: a claim, not a proof.
- Text other replicas wrote (fields, messages, names) is printed with its control characters escaped.

Apache-2.0.
