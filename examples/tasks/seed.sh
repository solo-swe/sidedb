#!/bin/sh
# Adds tasks to try the task manager with, to a git repository: examples/tasks/seed.sh [repository], the one it runs
# in by default (sidedb's own clone will do). Run it from sidedb's root. It refuses a repository that has tasks
# already: `sidedb db delete --db tasks` deletes them first, and `sidedb db restore --db tasks` brings them back. Due dates are
# relative to the day it runs.
set -eu

repo=${1:-.}

cargo build --quiet --example tasks
bin=$PWD/target/debug/examples/tasks
if [ -x "$bin.exe" ]; then
    bin=$bin.exe
fi

# Runs the task manager on the repository
t() {
    "$bin" -C "$repo" "$@"
}

# Adds a task and prints its short ID
add() {
    t add "$@" | sed 's/^added //'
}

if [ "$(t list --all)" != "no tasks" ]; then
    echo "seed.sh: $repo has tasks already; to start again, delete them first:" >&2
    echo "  cargo run --quiet -p sidedb-cli -- db delete --repo $repo --db tasks" >&2
    exit 1
fi

t project-add Home --color '#c8553d' >/dev/null
t project-add Work --color '#3d7ea6' >/dev/null
t project-add 'Side project' --color '#5f8a3a' >/dev/null

# The inbox: no project
add 'Call the dentist' -P 2 -d today -l phone >/dev/null
add 'Return the library books' -d -2 >/dev/null
add 'Read the sidedb design' -l reading --description 'docs/design.md: the data model, sync, storage.' >/dev/null
add 'Back up the photos' -P 3 -d +12 >/dev/null

# Home
add 'Pay rent' -p Home -P 1 -d +3 -l bills >/dev/null
add 'Pay the electricity bill' -p Home -P 2 -d -1 -l bills >/dev/null
add 'Fix the leaking tap' -p Home -P 2 -d +1 -l errand >/dev/null
add 'Buy groceries' -p Home -d today -l errand --description 'Milk, eggs, bread, coffee.' >/dev/null
add 'Water the plants' -p Home -P 4 -d +2 >/dev/null
add 'Book the summer holiday' -p Home -P 3 -d +14 -l travel >/dev/null
garage=$(add 'Clear out the garage' -p Home -P 3 -d +7)
add 'Sort the boxes' -p Home --parent "$garage" >/dev/null
bikes=$(add 'Sell the old bikes' -p Home --parent "$garage" -l errand)
add 'Take the rest to the tip' -p Home --parent "$garage" -d +8 >/dev/null

# Work
add 'Write the quarterly report' -p Work -P 1 -d +5 -l writing --description 'Numbers from finance, then the summary.' >/dev/null
add 'Review the pull requests' -p Work -P 2 -d today -l code >/dev/null
add 'Prepare the team meeting' -p Work -P 2 -d tomorrow -l meeting >/dev/null
add 'Answer the support emails' -p Work -P 3 -d -3 -l email >/dev/null
add 'Update the onboarding guide' -p Work -P 4 -l writing >/dev/null
standup=$(add 'Send the standup notes' -p Work -d -1 -l meeting)
invoice=$(add 'Send the invoice' -p Work -P 1 -d -4 -l bills)

# Side project
add 'Sketch the landing page' -p 'Side project' -P 2 -d +4 -l design >/dev/null
add 'Pick a name' -p 'Side project' -P 1 -d +6 >/dev/null
add 'Set up continuous integration' -p 'Side project' -P 3 -d +10 -l code >/dev/null
old=$(add 'Try the old framework' -p 'Side project' -P 4)

# Some done, one removed
t complete "$bikes" >/dev/null
t complete "$standup" >/dev/null
t complete "$invoice" >/dev/null
t remove "$old" >/dev/null

echo "seed.sh: $repo has tasks to try. Try:"
echo "  cargo run --example tasks -- -C $repo list"
echo "  cargo run --example tasks -- -C $repo list --due today"
echo "  cargo run --example tasks -- -C $repo show $garage"
echo "To start again: cargo run --quiet -p sidedb-cli -- db delete --repo $repo --db tasks, then seed again"
