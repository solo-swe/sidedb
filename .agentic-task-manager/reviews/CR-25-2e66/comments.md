## examples/tasks/README.md:24 · round 1 · t1
> examples/tasks/seed.sh                 # tasks.sqlite: 3 projects and 25 tasks, due dates relative to today

- [ ] **Hakan Serce** · 2026-12-16T19:15:47Z · c1
  if it is already there, how do I delete it? Or should I?
  - **claude:dfa9ff76** · 2026-12-16T19:16:13Z · c2
    You can, any time: the database is only for trying the examples. Stop the web app if it runs, then run: rm -f tasks.sqlite tasks.sqlite-wal tasks.sqlite-shm (SQLite keeps the two others beside the file while it is open, and leftovers would confuse the next database of that name). Fixed in 3 places in ba6a4b2: the README now says so under seed.sh, seed.sh prints that exact command when it refuses, and .gitignore ignores the three files in the root, so they no longer show in git status. The tasks.sqlite in your root is yours: I left it.
