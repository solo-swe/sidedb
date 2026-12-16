# Sets up the VM once, at the end of Windows' unattended install: an SSH server that takes the host's key, the MSVC
# build tools (the bundled SQLite is C), Git, and Rust. Everything is installed machine-wide, so it works whichever
# account this runs under. Its log is C:\OEM\install.log, readable over SSH or RDP.

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Start-Transcript -Path C:\OEM\install.log -Append
$downloads = 'C:\setup'
New-Item -ItemType Directory -Force -Path $downloads | Out-Null

function Download($url, $name) {
    $path = Join-Path $downloads $name
    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $path
    $path
}

function LatestAsset($repository, $pattern) {
    $release = Invoke-RestMethod -UseBasicParsing -Uri "https://api.github.com/repos/$repository/releases/latest"
    ($release.assets | Where-Object { $_.name -match $pattern } | Select-Object -First 1).browser_download_url
}

# SSH: Windows' own OpenSSH server, or Microsoft's MSI when the capability can't be installed
try {
    Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0 | Out-Null
} catch {
    $msi = Download (LatestAsset 'PowerShell/Win32-OpenSSH' 'Win64.*\.msi$') 'openssh.msi'
    Start-Process msiexec.exe -Wait -ArgumentList "/i `"$msi`" /qn"
}
Set-Service -Name sshd -StartupType Automatic
Start-Service sshd
# The account is an administrator: OpenSSH reads its keys from this file, which only Administrators and SYSTEM may hold
$keys = 'C:\ProgramData\ssh\administrators_authorized_keys'
Copy-Item C:\OEM\authorized_keys $keys -Force
icacls.exe $keys /inheritance:r /grant 'Administrators:F' /grant 'SYSTEM:F' | Out-Null
New-ItemProperty -Path HKLM:\SOFTWARE\OpenSSH -Name DefaultShell -Force `
    -Value 'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe' | Out-Null
if (-not (Get-NetFirewallRule -Name sshd -ErrorAction SilentlyContinue)) {
    New-NetFirewallRule -Name sshd -DisplayName 'OpenSSH Server' -Protocol TCP -LocalPort 22 -Action Allow | Out-Null
}

# The MSVC build tools: the C compiler and linker the msvc toolchain needs
$vs = Download 'https://aka.ms/vs/17/release/vs_buildtools.exe' 'vs_buildtools.exe'
$p = Start-Process $vs -Wait -PassThru -ArgumentList @(
    '--quiet', '--wait', '--norestart', '--nocache',
    '--add', 'Microsoft.VisualStudio.Workload.VCTools', '--includeRecommended')
# 3010: installed, a restart pending
if ($p.ExitCode -ne 0 -and $p.ExitCode -ne 3010) { throw "the build tools' installer exited with $($p.ExitCode)" }

# Git: the tests run it
$git = Download (LatestAsset 'git-for-windows/git' '^Git-[0-9.]+-64-bit\.exe$') 'git.exe'
Start-Process $git -Wait -ArgumentList '/VERYSILENT', '/NORESTART', '/NOCANCEL', '/SP-'

# Rust, for every account
[Environment]::SetEnvironmentVariable('RUSTUP_HOME', 'C:\rust\rustup', 'Machine')
[Environment]::SetEnvironmentVariable('CARGO_HOME', 'C:\rust\cargo', 'Machine')
$env:RUSTUP_HOME = 'C:\rust\rustup'
$env:CARGO_HOME = 'C:\rust\cargo'
$rustup = Download 'https://static.rust-lang.org/rustup/dist/x86_64-pc-windows-msvc/rustup-init.exe' 'rustup-init.exe'
& $rustup -y --no-modify-path --profile minimal --default-toolchain stable --component clippy,rustfmt
if ($LASTEXITCODE -ne 0) { throw "rustup-init exited with $LASTEXITCODE" }
$path = [Environment]::GetEnvironmentVariable('Path', 'Machine')
[Environment]::SetEnvironmentVariable('Path', "$path;C:\rust\cargo\bin", 'Machine')

'done' | Set-Content C:\OEM\installed
Stop-Transcript
