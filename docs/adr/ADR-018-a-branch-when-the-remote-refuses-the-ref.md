# ADR-018: A branch, when the remote refuses the ref

- **Status:** accepted, 2026-12-28 (SDB-97, CR-92), and built (SDB-104). Adds to
  [ADR-001](ADR-001-the-model-sync-and-storage.md) (sync through a git ref)
- **Design:** §3.2, §5

## Context

A database syncs through `refs/sidedb/db/<name>`. It is no branch, so no branch rule, branch list or CI run has to do
with it. Some hosts and company setups take only branches and tags. There every push fails, and the database is never
shared. Since SDB-96 the failure says that the remote refused.

The hard part seems to be agreement: every clone must look where the others write, and one may have synced to the ref
before the host began refusing it. Two things make it easy:

- **The remote can say it.** One `git ls-remote` asks for the ref and the branch together, for the round trip a sync
  makes anyway.
- **Two places can't lose anything.** Documents merge in any order, however often. A clone that finds data in both takes
  both.

## Decision

1. **A database may be kept on a branch instead,** `sidedb/db/<name>` (`refs/heads/sidedb/db/<name>`), with the same tree
   and the same commits. Its history has no commit in common with the code's, so nobody merges one into the other by
   mistake: git refuses to merge unrelated histories.
2. **If the branch is there, it is where the database is kept.** Every sync asks the remote for both:

   | On the remote | A sync pulls from | And pushes to |
   |---|---|---|
   | Neither | | The ref |
   | The ref | The ref | The ref |
   | The branch | The branch | The branch |
   | Both | Both, the ref only when it has a commit the branch doesn't hold | The branch |

   No clone has a setting to agree on. The first one that makes the branch moves the database for all.
3. **sidedb makes the branch by itself, when the remote refuses the ref:** git says `[remote rejected]` of the push, and it
   isn't a lost race. The same sync then pushes the same commit to the branch. If that is refused too, the sync fails with
   what the remote said of the ref, and nothing has changed.
   - A login or a permission that fails isn't this, and makes no branch.
   - The commit's parent is the last one of the ref, when there is one, so the database's history goes on.
4. **It can be chosen from the start,** by one person for all: `git config sidedb.<name>.place branch`, beside today's
   `sidedb.<name>.remote`. `ref` there says never to make the branch. Neither is needed to follow a branch that exists.
5. **There is no way back** in sidedb. Whoever wants one deletes the branch: the next sync then pushes to the ref again, all
   the data with it, as after any deleted ref (§5).
6. **The application isn't told, and has nothing to do.** It works with a database (ADR-002). No method, no status and no
   error names a ref or a branch. The README and the command's README say that a branch `sidedb/db/…` may appear, and what
   it is.

## A clone that doesn't know of branches

sidedb 0.7 and earlier look at the ref alone.

- **The host refuses the ref:** they fail to push, as today, and don't see what others write to the branch.
- **The host takes it,** and someone chose the branch: they go on with the ref. Newer clones merge what they write there
  into the branch, and they see none of it back.
- Upgrading ends both. Before 1.0 that is acceptable; the release notes say it.

A trim (§4.2) waits for every replica the remote has recorded. A clone that finds both places keeps the ref's records with
the branch's, so an old clone's edits aren't trimmed away under it.

## What a branch brings

- **It is seen:** in branch lists, in `git fetch`, which brings its history to every clone, and as a "recently pushed
  branch" on some hosts. That is why the ref stays the first choice.
- **CI:** GitHub runs the workflow files of the pushed commit, and the data branch has none. GitLab reads its
  configuration from there too, but Auto DevOps or a configuration kept elsewhere can run without a file. A commit
  pushed to the branch therefore ends its message with `[skip ci]`, which GitHub and GitLab both honor; `sidedb log`
  leaves it out. Another system that runs on every branch needs a rule of its own.
- **Branch protection:** a rule for all branches, such as "changes only by pull request", refuses it. The sync then fails as
  refused, and the message is the host's. Someone has to except `sidedb/db/*`.
- **Clean-up:** a person or a bot that deletes old branches may delete it. The next sync makes it again, from any clone.
- **A name taken:** a branch `sidedb` or `sidedb/db` in the project leaves no room for it, and git refuses the push. That
  too is a refused sync, with git's words.

## Security

- **Who can write there** is who can push a branch, which on most hosts is who can push the ref. Unlike the ref, a branch
  can be protected.
- **Making the branch moves every clone.** Whoever can do it could write to the ref already, and what they put there is
  checked and merged as any remote's data. They can't take anything away: each clone holds its own copy, and pushes it.
- **A branch of that name that holds no sidedb data** is refused as a ref like that is: the sync fails, and nothing is pushed
  over it. A push is never forced.

## Alternatives

- **Only by choice,** with no falling back: nothing appears in a project unasked, but the person who meets the problem is
  the one who has never heard of refs. Their data isn't shared until they read about it.
- **A place kept in the database's record or in a file of the project:** a clone would have to sync to learn where to sync.
- **Always a branch:** one place and no rule, but the branch is seen in every project, where today it is in none.
- **Tags:** hosts take them, but they aren't meant to move, and a moved one isn't fetched.
- **Another repository for the data:** `sidedb.<name>.remote` does it today. It needs a second repository, and each clone
  set up for it.

## Consequences

- A sync asks for two names in its one query. A sync with nothing new costs what it did.
- A database that sync shares is listed from both places (`Repository::databases`).
- A refused push costs one more push, until the branch exists.
- **Not known:** which hosts refuse custom refs, and in what words. The rule relies on `[remote rejected]`, which git itself
  prints for whatever a server declines, not on a host's text. Another cause that git reports so, such as a hook that is
  down, can make a branch that wasn't needed. That does no harm: the database goes on there.

## As built

- **What the ref holds and the branch doesn't** is pulled after the branch's documents, through the same checks and limits.
  The next push is a merge commit whose second parent is the ref's commit, so it is taken in once. While something of it
  was refused or left for the next sync, the push has the branch as its only parent, and the ref is read again.
- **A push of a replica's record alone** (§4.2) makes no branch: it waits for a push with documents.
- **A name taken by another branch** isn't a lost race, though git words it like one (`cannot lock ref … exists; cannot
  create`, or `refname conflict`).
- **A branch of the name without `store.json`** fails the sync, also when the ref is there and holds the database.
- **Tested** on real git with a server hook that refuses every ref but branches and tags (`tests/git_branch.rs`). A clone
  that knows only the ref is one whose remote shows it only the ref, not a build of 0.7.
- **Not checked yet:** GitHub and GitLab themselves, in a repository of our own.
