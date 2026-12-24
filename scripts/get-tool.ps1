# Gets a ready-made program in the version Plop is built and checked with, and gives its folder.
# Refuses a download whose SHA-256 isn't the one below. Keeps it in .dev/tools for the next time.
# Run on Windows: powershell -File scripts/get-tool.ps1 inlay
param([Parameter(Mandatory)][ValidateSet('inlay', 'cargo-about', 'cargo-deny')][string]$Name)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue' # drawing it makes Windows PowerShell download many times slower
$fail = [char]0x2717; $ok = [char]0x2713

$target = 'x86_64-pc-windows-msvc'
$tool = @{
    'inlay'       = @{
        Url    = "https://github.com/lsariol/inlay/releases/download/v0.1.2/inlay-0.1.2-$target.zip"
        Sha256 = 'dba2b7633a1bfe0f1aff2aebe752cab73591cfd8471d115616b472bc519d31da'
    }
    'cargo-about' = @{
        Url    = "https://github.com/EmbarkStudios/cargo-about/releases/download/0.9.3/cargo-about-0.9.3-$target.tar.gz"
        Sha256 = '9e2942533ef1c592c4a70bdb384cae1550a3f5fc9ae40379b6662e3d2f16fe02'
    }
    'cargo-deny'  = @{
        Url    = "https://github.com/EmbarkStudios/cargo-deny/releases/download/0.20.2/cargo-deny-0.20.2-$target.tar.gz"
        Sha256 = '975a22143262fd27476d19ee00c7af67978426e40e1dee94eed6bbade1cf87dc'
    }
}[$Name]

function Stop-Getting([string]$Message) {
    Write-Host "$fail $Message" -ForegroundColor Red
    exit 1
}

# The hash is part of the name, so another version is another folder.
$tools = Join-Path (Split-Path $PSScriptRoot) '.dev\tools'
$folder = Join-Path $tools "$Name-$($tool.Sha256.Substring(0, 12))"
if (-not (Test-Path $folder)) {
    $archive = "$folder.download"
    $unpacked = "$folder.unpacked"
    Remove-Item -Recurse $unpacked -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force $unpacked | Out-Null
    [Net.ServicePointManager]::SecurityProtocol = 'Tls12'
    try {
        Invoke-WebRequest -UseBasicParsing -Uri $tool.Url -OutFile $archive
    } catch {
        Stop-Getting "$($tool.Url) couldn't be downloaded: $($_.Exception.Message) Check the connection and try again."
    }
    $found = (Get-FileHash -Algorithm SHA256 $archive).Hash
    if ($found -ne $tool.Sha256) {
        Remove-Item $archive
        Stop-Getting "$($tool.Url) isn't the file Plop is built with: its SHA-256 is $found. Find out why before trusting it."
    }
    & "$env:SystemRoot\System32\tar.exe" -xf $archive -C $unpacked
    if ($LASTEXITCODE -ne 0) { Stop-Getting "$archive couldn't be unpacked. Delete it and try again." }
    Remove-Item $archive
    Move-Item $unpacked $folder
    Write-Host "$ok $Name downloaded" -ForegroundColor Green
}
$program = Get-ChildItem $folder -Recurse -Filter "$Name.exe" | Select-Object -First 1
if (-not $program) { Stop-Getting "$folder has no $Name.exe. Delete the folder and try again." }
$program.DirectoryName
exit 0
