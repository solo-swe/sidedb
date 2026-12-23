# Releasing sidedb

sidedb and sidedb-cli are published to crates.io by `.github/workflows/release.yml`, with crates.io's
[trusted publishing](https://crates.io/docs/trusted-publishing): the workflow trades GitHub's OIDC token for a crates.io
token that lasts 30 minutes. No crates.io token is stored in the repository, and no release is published from a
machine. Publishing can't be undone: a version can only be yanked.

## A release

1. **Bump the version** in `Cargo.toml`'s `[workspace.package]`, and the `sidedb` dependency's `version` in
   `crates/sidedb-cli/Cargo.toml` with it. Both crates always share one version. `CHANGELOG.md`'s *Unreleased*
   section takes the version's name and date: it names every break, in the API and in data (the design's §4.3).
2. **Check it** with `cargo make check` and `cargo publish --workspace --dry-run`. Commit, and push `main`.
3. **Wait for CI to pass on that commit** (`cargo make check` on Linux, macOS and Windows): the release doesn't run it
   again, it requires it. A job that failed for want of a runner (*not acquired by Runner*) passes when run again
   (*Re-run failed jobs*). When GitHub has no macOS runner time after time, test it on a Mac of your own (below).
4. **Tag it** on `main` and push the tag:
   ```
   git tag v0.2.0
   git push origin v0.2.0
   ```
5. **The workflow:**
   - checks that the tag names both crates' version and is on `main`;
   - checks, with GitHub's API, that CI passed on the tagged commit when it was pushed to `main`: it fails when CI has
     no run there, hasn't finished, or failed (a pull request's run tests a merge, so it doesn't count). The one
     exception is a macOS job that never got a runner (below);
   - waits in the `release` environment for the maintainer's approval in GitHub (*Actions*, the run, *Review
     deployments*);
   - then dry-runs and publishes `sidedb`, then `sidedb-cli`.
6. **Approve it** in GitHub.

A failed run publishes nothing, or only `sidedb`. Fix the cause, and run the workflow's failed jobs again: it skips a
crate whose version is on crates.io already. A release that stopped because CI hadn't passed yet goes on the same
way, once it has. A fix that changes the code needs a new patch version and tag.

## When GitHub has no macOS runner

The maintainer's own Mac can stand in for CI's macOS job. From Linux, on the pushed commit:

```
cargo make macos-test <host> --record
```

It builds the last commit's tests on Linux, runs them on the Mac by SSH, deletes them there, and records the result on
the commit in GitHub, as the status `macos-by-hand`. Without `--record` it only runs them. It never runs on its own.

- **The release accepts it only when** CI's run has finished, Linux and Windows passed, no macOS job of the commit ever
  started on a runner without passing, and the latest `macos-by-hand` status is a success from the maintainer's
  account. A macOS job that ran and failed can't be passed over. The rule is `ci/release/ci-passed.jq`, and `cargo make
  release-rule` tests it.
- **What it leaves out:** building on macOS with Apple's tools, and clippy there. CI covers both when it has a runner.
- **The status is the word of whoever recorded it,** not a proof: anyone with the maintainer's GitHub login could write
  one. Record it only with this command, never by hand. The release still waits for the maintainer's approval.
- **On the Mac:** Apple silicon, git, and a login by SSH that asks for nothing (a key, or Tailscale SSH). No Rust, no
  Xcode project, nothing kept.
- **On Linux:** [Zig](https://ziglang.org/download/), `cargo install cargo-zigbuild --locked`, `rustup target add
  aarch64-apple-darwin`, `rsync` and `gh`. The build is kept in `/var/tmp/sidedb-macos`, for the next time.

## Setting it up, once

Done by the maintainer, on GitHub and crates.io:

1. **The `release` environment** (the repository's *Settings*, *Environments*): with the maintainer as required
   reviewer, and one deployment rule, of ref type **Tag**, pattern `v*` (*Deployment branches and tags*, *Selected
   branches and tags*). A rule of ref type *Branch* doesn't match a tag: the publish job is then refused ("not allowed
   to deploy to release due to environment protection rules"), before it reaches crates.io.
2. **A trusted publisher for each crate** (on crates.io, the crate's *Settings*, *Trusted Publishing*, *Add*, GitHub):
   owner `solo-swe`, repository `sidedb`, workflow `release.yml`, environment `release`.

crates.io adds a trusted publisher only to a crate that already exists, published once with an API token. Both crates
exist (0.0.0 placeholders, then 0.1.0 from this workflow).
