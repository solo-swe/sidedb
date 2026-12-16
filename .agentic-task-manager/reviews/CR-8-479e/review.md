+++
id = "01a27d0b-09cc-7355-94af-81f93a4b479e"
number = 8
title = "SDB-15 again: the change CR-7 approved, to finish the task"
status = "approved"
tasks = ["SDB-15"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T04:10:05Z
updated = 2026-12-16T04:10:45Z
+++

The same change CR-7 approved (2cf7d7b), with nothing new. A new review because `atm loop next` handed SDB-15 back to in progress after CR-7's approval, before it was marked done, and atm then asked for a review to finish it.

CR-7 has the description and the test report: a clock and a git runner behind crate-private traits, the sync, the folder lock and the git transport unit tested against fakes, and the re-trim bug fixed.
