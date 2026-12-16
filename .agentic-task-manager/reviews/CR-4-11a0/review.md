+++
id = "01a27c93-aef3-73ba-824a-0f8cb24511a0"
number = 4
title = "SDB-12: cargo make check on Windows in our own dockur/windows VM"
status = "approved"
tasks = ["SDB-12"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T01:59:43Z
updated = 2026-12-16T04:07:40Z
+++

`cargo make check` passes on Windows, in this project's own dockur/windows VM.

## What changed
- **`ci/windows/compose.yml`**: our own container `sidedb-windows`, set up from scratch.
  - Windows 11 LTSC (the smallest current download), 4 CPUs, 8 GB of RAM, a sparse 96 GB disk.
  - Ports on 127.0.0.1 only: 18006 for the web viewer, 13389 for RDP, 12222 for SSH.
  - The disk is kept in `~/.local/share/sidedb-windows`, outside the repository. The repository is shared into the VM read-only.
- **`ci/windows/oem/install.ps1`**: run once, at the end of the unattended install. It installs:
  - OpenSSH server, taking only a key that `vm.sh` generates in `ci/windows/.state/` (gitignored);
  - the MSVC build tools (the bundled SQLite is C);
  - Git for Windows;
  - Rust, machine-wide.
- **`ci/windows/oem/check.ps1`**: copies the repository from the share to the VM's own disk (leaving out `target/` and `.git`), installs cargo-make, cargo-deny and ast-grep once, and runs `cargo make check`.
- **`ci/windows/vm.sh up|wait|check|ssh|down`**: `up` refuses while another `sidedb-*` container runs.
- **Two Windows-only test bugs fixed.** `a_store_reopens_with_its_items` and the three `sync_folder` tests removed their temporary folder while a store still had its file open. Windows refuses to delete an open file, while Linux allows it. They now close their stores first, and AGENTS.md has the rule.
- **AGENTS.md**: how to use the VM, and `sg docker` for a shell that predates the docker group (as this session's did).

## Test report
- **Runs:** 4 in the VM.
  1. Failed at the formatting check, on unformatted SDB-17 work in my working tree. The VM copies the working tree, unfinished work included.
  2. Unit tests: 138 of 139. `a_store_reopens_with_its_items` failed with error 32 (file in use).
  3. Unit tests and the git integration tests passed. The 3 `sync_folder` tests failed with the same error.
  4. **Everything passed**: fmt, ast-grep, clippy, 139 unit tests (1.07 s), every integration test, the CLI tests, the doctests, deny. 44.8 s in all, once the tools were installed.
- **The library's code needed no change for Windows.**
- **Install time:** the first install (download, Windows, build tools) took about an hour, unattended. The VM is stopped now, and its disk is kept for the next start.

## Risks and limits
- **The git tests are slower on Windows:** git_costs 7.2 s, git_transport 6.2 s, git_trim 6.7 s, against 0.1 to 0.4 s each on Linux. Process start-up costs more there, and these tests run git many times. On Windows the integration tests together take about 21 s, over SDB-20's 10 s budget. SDB-20 needs to decide whether the budget is per platform, or cut the number of git processes. I'll take that up in SDB-20.
- **Image not pinned:** `dockurr/windows` is the latest tag. It's a dev tool, but pinning a version would make a rebuild reproducible.
- **Downloads in `install.ps1`:** it fetches the build tools, Git and rustup from their official addresses. It runs inside the VM only.
