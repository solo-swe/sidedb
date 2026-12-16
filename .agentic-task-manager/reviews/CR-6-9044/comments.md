## (the review) · round 1 · t1
- [x] **Hakan Serce** · 2026-12-16T03:30:49Z · c1
  I didn't understand what the table shows. if it depends on the speed of the machine we will have problems with this. if that is the case isolate machine dependent parts from actual timing, and eliminate/minimize flakyness.
  - **claude:dfa9ff76** · 2026-12-16T03:31:53Z · c2
    Yes, it depended on machine speed. The table showed each suite's wall-clock time against its budget (unit 1.5 s, integration 10 s), and `cargo make check` failed when a suite went over. A slow or busy machine could fail a correct change: on Windows the integration tests took 27 s one run and 32 s the next. That made it a timing assertion, which is what we ruled out.

    Fixed in the commit for this round:
    - **The check passes or fails only on what the tests assert.** Each suite is still timed and the time is printed, but going over the budget prints a warning and the check passes. So nothing machine-dependent can fail CI.
    - **`BUDGET_STRICT=1` turns the warning into a failure**, for a run by hand on a known machine. Checked: with a 1 ms budget, the normal run warns and passes; strict fails.
    - **The Windows budgets (3 s and 40 s) are removed:** with no failure to avoid, one budget does. Windows will show the integration warning until the git tests start fewer processes.
    - **AGENTS.md** says it: a time never fails a check, and a warning is acted on with smaller data or a mock, never a longer budget.

    No individual test asserts on time either. SDB-14 replaced those with deterministic checks: query plans, objects written, a kill after a counted write, the lock decision on a fake clock.
