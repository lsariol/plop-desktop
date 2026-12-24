# Builds Plop's Windows installer and update files with Inlay and Velopack.
# Run on Windows: powershell -File scripts/package.ps1 [-Version 0.1.0] [-Out <dir>] [-NoBuild]
# Needs vpk and Visual Studio's C++ tools; the messages below say how to install each. Inlay and
# cargo-about are downloaded by scripts/get-tool.ps1. Writes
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

if (-not (Get-Command vpk -ErrorAction SilentlyContinue)) {
    Stop-Packaging "vpk not found. Install it with: dotnet tool install -g vpk --version 1.3.39-g8d2844f"
}
$tools = @{}
foreach ($name in 'inlay', 'cargo-about') {
    $tools[$name] = & "$PSScriptRoot\get-tool.ps1" $name
    if ($LASTEXITCODE -ne 0) { Stop-Packaging "$name is missing. See the message above." }
}

if (-not $NoBuild) {
    Write-Host "Building the release binary..."
    cargo build --release --locked -p plop-app
    if ($LASTEXITCODE -ne 0) { Stop-Packaging "Build failed. Fix the errors above and package again." }
}

# A DLL that Windows doesn't bring, such as Visual C++'s runtime, may be missing on another PC, and
# then Plop wouldn't start there.
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
if (Test-Path $vswhere) {
    # -all also finds an installation that its setup calls incomplete.
    $dumpbin = & $vswhere -all -latest -products * -find 'VC\Tools\MSVC\**\bin\Hostx64\x64\dumpbin.exe' | Select-Object -Last 1
}
if (-not $dumpbin) { Stop-Packaging "dumpbin.exe not found. Install Visual Studio's C++ build tools." }
$dlls = & $dumpbin /nologo /dependents "target\release\plop.exe" |
    ForEach-Object { if ($_ -match '^\s+(\S+\.dll)$') { $Matches[1] } }
if (-not $dlls) { Stop-Packaging "dumpbin didn't say which DLLs plop.exe needs." }
$foreign = $dlls | Where-Object {
    $file = Join-Path $env:SystemRoot "System32\$_"
    # Names that start this way are Windows' own, and stand for other files.
    $_ -notlike 'api-ms-win-*' -and
        -not ((Test-Path $file) -and (Get-AuthenticodeSignature $file).IsOSBinary)
}
if ($foreign) { Stop-Packaging "plop.exe needs $($foreign -join ', '), which isn't part of Windows. Link it statically; see .cargo/config.toml." }

# Only the program and its license notices go in the package: icons are built into plop.exe.
$stage = Join-Path (Get-Location) ".dev\package\stage"
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item "target\release\plop.exe" $stage
$notices = Join-Path $stage "third-party-licenses.html"
& "$($tools['cargo-about'])\cargo-about.exe" generate -c about.toml scripts/licenses.hbs -o $notices
if ($LASTEXITCODE -ne 0) { Stop-Packaging "The license notices couldn't be generated. See cargo-about's messages above." }
# cargo-about only knows crates, so the font's license is filled in here.
$font = [IO.File]::ReadAllText((Resolve-Path "crates\plop-app\assets\font\OFL.txt"))
[IO.File]::WriteAllText($notices, [IO.File]::ReadAllText($notices).Replace("FIGTREE-LICENSE", $font))

# The installer has software of its own, which comes with Inlay.
Copy-Item "$($tools['inlay'])\inlay-setup-licenses.txt" (Join-Path $stage "installer-licenses.txt")

& "$($tools['inlay'])\inlay.exe" package --source $stage --version $Version --out $Out
if ($LASTEXITCODE -ne 0) { Stop-Packaging "Packaging failed. See Inlay's messages above." }
Write-Host "$ok Plop $Version packaged in $Out" -ForegroundColor Green
Get-ChildItem $Out | Select-Object Name, @{n = 'MB'; e = { [math]::Round($_.Length / 1MB, 1) } } | Format-Table -AutoSize
