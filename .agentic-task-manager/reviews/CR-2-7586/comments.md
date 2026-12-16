## (the review) · round 1 · t1
- [ ] **Hakan Serce** · 2026-12-16T02:26:32Z · c1
  criterion
  - **claude:dfa9ff76** · 2026-12-16T02:30:55Z · c2
    Done in bbed51a: the two examples are now criterion benches in benches/ (cargo bench --bench index, --bench sync). criterion 0.8.2 is a dev-dependency with default features off (no plots or HTML reports), and cargo deny passes. The sync bench times each push and each pull with iter_custom, with the edits before them left out of the measured time. Results on this machine: query 0.33 ms, links to one item 1.7 ms, search 2.7 ms. Sync of 1,000 items: push 1 changed 22.6 ms, 20 changed 32 ms, all 1,000 changed 259 ms. Pull 13 ms, 24 ms and 206 ms. Nothing new 4.7 ms. The all-1,000 numbers run higher than the design table (169 ms) because each bench round adds history to every item. The guide now says benchmarks are run by hand for the design numbers and no test reads them, and the examples rule I had added is gone.
