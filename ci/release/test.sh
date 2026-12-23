#!/usr/bin/env bash
# Tests ci-passed.jq, the rule release.yml publishes by. `cargo make release-rule` runs it, in `check` on Linux
set -euo pipefail

cd "$(dirname "$0")"
failed=0

# expect <the answer's beginning> <what the case is> <a jq filter that changes the base case>
# The base case: Linux and Windows passed, macOS never got a runner, and the maintainer's Mac passed
expect() {
    local got
    got="$(jq -n '
        def job($os; $conclusion): {run_id: 1, run_attempt: 1, labels: [$os], conclusion: $conclusion,
            runner_id: 7, steps: [{name: "Every check"}]};
        {maintainer: "ada",
         runs: [{id: 1, status: "completed", conclusion: "failure", html_url: "run-1"}],
         jobs: [job("ubuntu-24.04"; "success"), job("windows-2025"; "success"),
                (job("macos-15"; "cancelled") | .runner_id = 0 | .steps = [])],
         statuses: [{context: "macos-by-hand", state: "success", creator: {login: "ada"}, description: "macOS 27"}]}
        | '"$3" | jq -r -f ci-passed.jq)"
    if [[ "$got" != "$1"* ]]; then
        printf 'FAILED: %s\n  expected: %s\n  got:      %s\n' "$2" "$1" "$got" >&2
        failed=1
    fi
}

by_hand="passed: run-1, and macOS by hand: macOS 27"
no_runner="refused: the macOS job never got a runner"
ran="refused: the macOS job ran and didn't pass"
didnt_pass="refused: CI didn't pass"

expect "$by_hand" "macOS never ran, and passed by hand" '.'
expect "$by_hand" "GitHub gives no runner as null" '.jobs[2].runner_id = null'
expect "$by_hand" "other statuses are on the commit" '.statuses |= [{context: "x", state: "failure", creator: {login: "eve"}}] + .'
expect "passed: run-1" "a run succeeded" '.runs[0].conclusion = "success" | .statuses = []'
expect "passed: run-1" "a run succeeded, and a later one was canceled" \
    '.runs[0].conclusion = "success" | .runs = [{id: 2, status: "completed", conclusion: "cancelled", html_url: "run-2"}] + .runs'

expect "refused: CI has no run" "no run" '.runs = [] | .jobs = []'
expect "refused: CI hasn't finished" "a run goes on" '.runs[0].status = "in_progress" | .runs[0].conclusion = null'
expect "$didnt_pass" "Linux failed" '.jobs[0].conclusion = "failure"'
expect "$didnt_pass" "Windows failed" '.jobs[1].conclusion = "failure"'
expect "$didnt_pass" "Windows never ran" '.jobs[1] |= (.conclusion = "cancelled" | .runner_id = 0 | .steps = [])'
expect "$didnt_pass" "Windows has no job" 'del(.jobs[1])'
expect "$didnt_pass" "no jobs" '.jobs = []'
expect "$didnt_pass" "Linux failed when it ran again" \
    '.jobs += [.jobs[] | .run_attempt = 2] | .jobs[3].conclusion = "failure"'

expect "$ran" "macOS failed" '.jobs[2] |= (.conclusion = "failure" | .runner_id = 7 | .steps = [{name: "Every check"}])'
expect "$ran" "macOS was canceled as it ran" '.jobs[2].runner_id = 7'
expect "$ran" "macOS failed, then never got a runner when it ran again" \
    '.jobs += [.jobs[] | .run_attempt = 2] | .jobs[2] |= (.conclusion = "failure" | .runner_id = 7)'
expect "$ran" "macOS failed in an earlier run" \
    '.runs += [.runs[0] | .id = 2] | .jobs += [.jobs[] | .run_id = 2] | .jobs[2] |= (.conclusion = "failure" | .runner_id = 7)'

expect "$no_runner" "no status" '.statuses = []'
expect "$no_runner" "another status alone" '.statuses[0].context = "x"'
expect "refused: the latest macos-by-hand status is eve's" "someone else's status" '.statuses[0].creator.login = "eve"'
expect "refused: the tests on a Mac ended in failure" "failed on the Mac after it passed" \
    '.statuses = [.statuses[0] | .state = "failure"] + .statuses'

if [ "$failed" = 0 ]; then
    echo "the release rule: every case passed"
fi
exit "$failed"
