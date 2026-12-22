# Builds Plop's Windows installer and update files with Inlay and Velopack.
# Run on Windows: powershell -File scripts/package.ps1 [-Version 0.1.0] [-Out <dir>] [-NoBuild]
# Needs inlay, vpk and cargo-about; the messages below say how to install each. Writes
# Plop-win-Setup.exe, a portable zip and the update feed to -Out, .dev/releases by default.
# Packaging several versions into the same folder gives a feed that updates from one to the next.
param([string]$Version = "", [string]$Out = "", [switch]$NoBuild)
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)
$fail = [char]0x2717; $ok = [char]0x2713

function Stop-Packaging([string]$Message) {
    Write-Host "$fail $Message" -ForegroundColor Red
    exit 1
}

if (-not $Version) {
    $line = Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
    $Version = $line.Matches[0].Groups[1].Value
}
if (-not $Out) { $Out = Join-Path (Get-Location) ".dev\releases" }

$tools = [ordered]@{
    'inlay'       = 'cargo install --locked --git https://github.com/lsariol/inlay --tag v0.1.0 inlay inlay-setup'
    'vpk'         = 'dotnet tool install -g vpk --version 1.3.39-g8d2844f'
    'cargo-about' = 'cargo install --locked cargo-about --version 0.9.3 --features cli'
}
foreach ($tool in $tools.Keys) {
    if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) {
        Stop-Packaging "$tool not found. Install it with: $($tools[$tool])"
    }
}

if (-not $NoBuild) {
    Write-Host "Building the release binary..."
    cargo build --release --locked -p plop-app
    if ($LASTEXITCODE -ne 0) { Stop-Packaging "Build failed. Fix the errors above and package again." }
}

# Only the program and its license notices go in the package: icons are built into plop.exe.
$stage = Join-Path (Get-Location) ".dev\package\stage"
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item "target\release\plop.exe" $stage
cargo about generate -c about.toml scripts/licenses.hbs -o (Join-Path $stage "third-party-licenses.html")
if ($LASTEXITCODE -ne 0) { Stop-Packaging "The license notices couldn't be generated. See cargo-about's messages above." }

inlay package --source $stage --version $Version --out $Out
if ($LASTEXITCODE -ne 0) { Stop-Packaging "Packaging failed. See Inlay's messages above." }
Write-Host "$ok Plop $Version packaged in $Out" -ForegroundColor Green
Get-ChildItem $Out | Select-Object Name, @{n = 'MB'; e = { [math]::Round($_.Length / 1MB, 1) } } | Format-Table -AutoSize
