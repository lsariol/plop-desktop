# Downloads a ready-made program for the release workflow, and refuses one whose SHA-256 isn't the expected one.
# Run on Windows: powershell -File scripts/get-tool.ps1 -Url <.tar.gz or .zip> -Sha256 <hash> [-Out <dir>]
# Puts its .exe files in -Out, .dev/tools by default, and on the PATH of the workflow's next steps.
param([Parameter(Mandatory)][string]$Url, [Parameter(Mandatory)][string]$Sha256, [string]$Out = "")
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue' # drawing it makes Windows PowerShell download many times slower
Set-Location (Split-Path $PSScriptRoot)
$fail = [char]0x2717; $ok = [char]0x2713

function Stop-Getting([string]$Message) {
    Write-Host "$fail $Message" -ForegroundColor Red
    exit 1
}

if (-not $Out) { $Out = Join-Path (Get-Location) '.dev\tools' }
$name = ([uri]$Url).Segments[-1]
$unpacked = Join-Path $Out "unpacked-$name"
$archive = Join-Path $Out $name
New-Item -ItemType Directory -Force $unpacked | Out-Null

[Net.ServicePointManager]::SecurityProtocol = 'Tls12'
Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile $archive
$found = (Get-FileHash -Algorithm SHA256 $archive).Hash
if ($found -ne $Sha256) {
    Remove-Item $archive
    Stop-Getting "$name isn't the file this version was tested with. Expected SHA-256 $Sha256, got $found."
}

& "$env:SystemRoot\System32\tar.exe" -xf $archive -C $unpacked
if ($LASTEXITCODE -ne 0) { Stop-Getting "$name could not be unpacked." }
$programs = @(Get-ChildItem $unpacked -Recurse -Filter *.exe)
if (-not $programs) { Stop-Getting "$name has no program in it." }
$programs | Move-Item -Destination $Out -Force
Remove-Item -Recurse $unpacked, $archive
if ($env:GITHUB_PATH) { [IO.File]::AppendAllText($env:GITHUB_PATH, "$Out`n") }
Write-Host "$ok $($programs.Name -join ', ')" -ForegroundColor Green
