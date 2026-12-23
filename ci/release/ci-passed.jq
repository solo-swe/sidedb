# Whether CI passed on a release's commit (release.yml, RELEASING.md): "passed: …", or "refused: …" and why.
#
# In: {maintainer, runs, jobs, statuses}, each as GitHub's API gives them: ci.yml's runs on the commit, pushed to main;
# the jobs of those runs, of every attempt; the commit's statuses, the latest first.
#
# CI passed when a run succeeded. Without one, the maintainer's own Mac may stand in for the macOS job, only when that
# job never ran: a macOS job that ran and didn't succeed, in any attempt, is never passed over.

def macos: any(.labels[]; startswith("macos-"));
def succeeded: .conclusion == "success";
def never_ran: (.runner_id // 0) == 0 and (.steps | length) == 0;

. as $in
| ([$in.runs[] | select(succeeded)] | first) as $green
| ([$in.runs[]] | max_by(.id)) as $run
| ([$in.jobs[] | select(.run_id == $run.id)]) as $of_run
| ([$of_run[] | select(.run_attempt == ($of_run | map(.run_attempt) | max))]) as $latest
| ([$in.statuses[] | select(.context == "macos-by-hand")] | first) as $by_hand
| if $green then "passed: \($green.html_url)"
  elif $run == null then "refused: CI has no run on main for it: push it to main and wait for CI before tagging"
  elif any($in.runs[]; .status != "completed") then
    "refused: CI hasn't finished: run this release's failed jobs again once it has"
  elif ([$latest[] | select(macos | not)] | length < 2 or any(.[]; succeeded | not)) then
    "refused: CI didn't pass: \($run.html_url)"
  elif any($in.jobs[] | select(macos); (succeeded or never_ran) | not) then
    "refused: the macOS job ran and didn't pass: \($run.html_url)"
  elif $by_hand == null then
    "refused: the macOS job never got a runner: run it again, or test the commit on a Mac (RELEASING.md)"
  elif $by_hand.creator.login != $in.maintainer then
    "refused: the latest macos-by-hand status is \($by_hand.creator.login)'s, not \($in.maintainer)'s"
  elif $by_hand.state != "success" then "refused: the tests on a Mac ended in \($by_hand.state)"
  else "passed: \($run.html_url), and macOS by hand: \($by_hand.description)"
  end
