## (the review) · round 1 · t1
- [x] **Hakan Serce** · 2026-12-16T04:18:22Z · c1
  do we only use unit tests for coverage and are we making sure that integ test fuzz prop test doesnt count?
  - **claude:dfa9ff76** · 2026-12-16T04:19:59Z · c2
    Yes, unit tests only, and now property tests are left out too (747532e).

    - `cargo make coverage` runs `cargo llvm-cov --lib`, which builds and runs only the library's own test binary.
    - **Integration tests** (`tests/`) are separate binaries: `--lib` doesn't build them.
    - **Doctests**: llvm-cov counts them only with `--doctests`, which we never pass.
    - **Fuzzing**: `fuzz/` is another workspace, never built by it.
    - **Property tests** were the gap: `merge_props` is a module inside the library, so `--lib` ran it and counted what it reached. The task now passes `-- --skip merge_props`, and the log shows `194 passed; 2 filtered out`.

    Only one line was reached by the property tests alone: `store/sync.rs` 311, a concurrent write where the merge kept no value. The unit test for that case reached it only when the stores' random Loro peers fell one way. It now writes in opposite directions on two items, so the unset wins on exactly one of them whichever peers are drawn.

    Still 99.21%, the same 25 lines listed in the summary. AGENTS.md and the task's comment in `Makefile.toml` now say all of this.
