# Installs Plop without a window, starts and stops it, uninstalls it, and checks that nothing is
# left. The release workflow runs it on a fresh machine. It refuses to run where Plop was ever
# installed, since it deletes Plop's settings and data at the end.
# Run on Windows: powershell -File scripts/try-installer.ps1 -Setup <Plop-win-Setup.exe> -Version 0.1.0
param([Parameter(Mandatory)][string]$Setup, [Parameter(Mandatory)][string]$Version)
$ErrorActionPreference = 'Stop'
$fail = [char]0x2717; $ok = [char]0x2713

$folder = Join-Path $env:LOCALAPPDATA 'Programs\Plop'
$software = 'HKCU:\Software'
$run = "$software\Microsoft\Windows\CurrentVersion\Run"
$uninstall = "$software\Microsoft\Windows\CurrentVersion\Uninstall\Plop"

function Stop-Trying([string]$Message) {
    Write-Host "$fail $Message" -ForegroundColor Red
    Get-Content (Join-Path $env:TEMP 'Plop-setup.log') -Tail 40 -ErrorAction SilentlyContinue
    Get-Content (Join-Path $env:LOCALAPPDATA 'Plop\logs\*') -Tail 40 -ErrorAction SilentlyContinue
    exit 1
}

# Everything an installed Plop has on a PC.
function Find-Traces {
    $places = @(
        $folder
        (Join-Path $env:LOCALAPPDATA 'Plop')
        (Join-Path $env:APPDATA 'Plop')
        (Join-Path ([Environment]::GetFolderPath('Programs')) 'Plop.lnk')
        (Join-Path ([Environment]::GetFolderPath('Desktop')) 'Plop.lnk')
        $uninstall
        "$software\Classes\AppUserModelId\velopack.Plop"
        "$software\Classes\CLSID\{763CA0D5-2F8E-4C6A-8AA5-9C4FF1311B03}"
    )
    $places | Where-Object { Test-Path -LiteralPath $_ }
    if (Get-ItemProperty $run -Name Plop -ErrorAction SilentlyContinue) { "$run, value Plop" }
    cmdkey /list | Select-String 'target=(Plop/\S+)' | ForEach-Object { "credential $($_.Matches[0].Groups[1].Value)" }
    Get-Process plop -ErrorAction SilentlyContinue | ForEach-Object { "process $($_.Id), $($_.Path)" }
}

# Waits up to a minute for something to be true.
function Wait-Until([scriptblock]$Condition) {
    foreach ($second in 1..60) {
        if (& $Condition) { return $true }
        Start-Sleep 1
    }
    $false
}

function Invoke-Silently([string]$Program, [string[]]$Arguments) {
    $process = Start-Process $Program -ArgumentList $Arguments -PassThru
    # Reading the handle now keeps the exit code readable later.
    $null = $process.Handle
    if (-not $process.WaitForExit(180000)) {
        $process.Kill()
        Stop-Trying "$Program didn't end within three minutes."
    }
    if ($process.ExitCode -ne 0) { Stop-Trying "$Program ended with code $($process.ExitCode)." }
}

$traces = @(Find-Traces)
if ($traces) {
    Write-Host "$fail Plop is or was installed here, so this check won't run. Found:" -ForegroundColor Red
    $traces
    exit 1
}

Invoke-Silently $Setup @('--silent')
$installed = (Get-ItemProperty $uninstall -ErrorAction SilentlyContinue).DisplayVersion
if ($installed -ne $Version) { Stop-Trying "Installed Apps shows version '$installed', not $Version." }
$startup = (Get-ItemProperty $run -Name Plop -ErrorAction SilentlyContinue).Plop
if ($startup -ne "`"$folder\Plop.exe`" --background") { Stop-Trying "Plop doesn't start quietly with Windows. Its entry: '$startup'." }
Write-Host "$ok Installed"

Start-Process (Join-Path $folder 'Plop.exe') -ArgumentList '--background'
$log = Join-Path $env:LOCALAPPDATA 'Plop\logs\*.log'
$started = Wait-Until {
    (Test-Path (Join-Path $env:LOCALAPPDATA 'Plop\plop.db')) -and
    (Select-String -Path $log -Pattern 'Plop starts' -Quiet -ErrorAction SilentlyContinue)
}
if (-not $started) { Stop-Trying "Plop didn't start." }
Start-Sleep 10
$processes = @(Get-Process plop -ErrorAction SilentlyContinue)
if ($processes.Count -ne 1) { Stop-Trying "$($processes.Count) Plops are running, not one." }
if (Select-String -Path $log -Pattern 'ERROR' -Quiet) { Stop-Trying "Plop logged an error." }
Write-Host "$ok Started, and still running"

# Stands in for a sign-in, which only Plop itself can remove.
cmdkey /generic:Plop/token /user:Plop /pass:made-up | Out-Null
if (-not (@(Find-Traces) -match 'credential')) { Stop-Trying "The made-up sign-in wasn't stored." }

# This also stops Plop, as it does for a person who uninstalls it while it runs.
Invoke-Silently (Join-Path $folder 'Uninstall.exe') @('--silent', '--delete-data')
if (-not (Wait-Until { -not (Find-Traces) })) {
    Stop-Trying "Uninstalling left something behind: $((Find-Traces) -join '; ')"
}
Write-Host "$ok Stopped and uninstalled, with nothing left behind" -ForegroundColor Green
