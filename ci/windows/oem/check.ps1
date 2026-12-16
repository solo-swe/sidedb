# Runs in the VM over SSH (ci/windows/vm.sh check): copies the repository from the host's read-only share, then runs
# `cargo make check` on the copy. Building on the share itself would be slow, and the build writes `target/`.

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
if (-not (Test-Path C:\OEM\installed)) { throw 'the install has not finished: see C:\OEM\install.log' }
# A new SSH session reads the machine's variables as they were at sshd's start: read them again
$env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine')
$env:RUSTUP_HOME = 'C:\rust\rustup'
$env:CARGO_HOME = 'C:\rust\cargo'

$work = 'C:\work\sidedb'
# /MIR keeps the copy equal to the share, leaving out what the host built and the VM's own files
robocopy \\host.lan\Data $work /MIR /NFL /NDL /NJH /NP /R:2 /W:2 /XD target .git ci\windows\.state | Out-Null
if ($LASTEXITCODE -ge 8) { throw "copying the repository failed: robocopy exited with $LASTEXITCODE" }
Set-Location $work

# The tools `cargo make check` runs, installed once and kept in C:\rust\cargo\bin
foreach ($tool in @(@('cargo-make', 'cargo-make'), @('cargo-deny', 'cargo-deny'), @('ast-grep', 'ast-grep'))) {
    if (-not (Get-Command $tool[1] -ErrorAction SilentlyContinue)) {
        cargo install --locked $tool[0]
        if ($LASTEXITCODE -ne 0) { throw "installing $($tool[0]) failed" }
    }
}
git config --global user.name 'sidedb windows check'
git config --global user.email 'windows@example.invalid'

cargo make check
exit $LASTEXITCODE
