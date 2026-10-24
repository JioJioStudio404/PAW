#Requires -Version 5.1
<#
    Assemble the Windows portable package. Release builds call it from scripts/release-windows.ps1
    (CircleCI `release-build-windows`); locally it is the same entry point.

    The service binaries go NEXT TO jiojiopaw.exe on purpose: a portable tree has no Tauri
    resource directory, so resolve_service_dir() can only find them through its last
    candidate — the directory holding the running executable.
#>
[CmdletBinding()]
param(
    [string]$OutDir = (Join-Path $PSScriptRoot '..\..\..\dist-portable'),
    [switch]$Zip,
    # The one release Geo snapshot. This script runs its OWN portable preparation
    # (require mode: delete, then re-fetch). Before, that call passed no snapshot and only picked it up
    # from a job-level environment variable no guard could see — forget the variable and the portable
    # Geo silently came from the rolling upstream `latest` instead of the release snapshot.
    # Release packaging must pass it explicitly; check:release-workflow enforces that.
    [string]$SnapshotDir = ''
)

$ErrorActionPreference = 'Stop'
$repo = Resolve-Path (Join-Path $PSScriptRoot '..')
$out = [System.IO.Path]::GetFullPath($OutDir)
$pkg = Join-Path $out 'jiojiopaw'
$prepareBundle = Join-Path $repo 'packages\scripts\prepare-bundle.js'
$prepareArgs = @($prepareBundle, '--flavor', 'portable', '--platform', 'windows-amd64')
if ($SnapshotDir) { $prepareArgs += @('--snapshot-dir', $SnapshotDir) }
& node @prepareArgs
if ($LASTEXITCODE -ne 0) { throw "portable bundle preparation failed with exit code $LASTEXITCODE" }

$targetRoot = if ($env:CARGO_TARGET_DIR) {
    if ([System.IO.Path]::IsPathRooted($env:CARGO_TARGET_DIR)) {
        $env:CARGO_TARGET_DIR
    } else {
        Join-Path $repo $env:CARGO_TARGET_DIR
    }
} else {
    Join-Path $repo 'target'
}
$exe = Join-Path $targetRoot 'release\jiojiopaw.exe'
if (-not (Test-Path $exe)) { throw "missing $exe - run: pnpm --filter @jiojiopaw/desktop tauri build" }

if (Test-Path $pkg) { Remove-Item $pkg -Recurse -Force }
foreach ($d in 'core', 'profiles', 'prism\plugins') {
    New-Item -ItemType Directory -Force -Path (Join-Path $pkg $d) | Out-Null
}

Copy-Item $exe $pkg

# Service mode: without these the settings page can never install the service (no TUN without admin).
$svc = Join-Path $repo 'apps\desktop\src-tauri\service'
$svcFiles = @(Get-ChildItem (Join-Path $svc '*.exe') -ErrorAction SilentlyContinue)
if ($svcFiles.Count -eq 0) { throw "no service binaries in $svc - run: pnpm stage:service" }
$svcFiles | Copy-Item -Destination $pkg

$core = Join-Path $pkg 'core'
Get-ChildItem (Join-Path $repo 'apps\desktop\src-tauri\bundled') -File -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -ne '.gitkeep' } |
    Copy-Item -Destination $core

# Full/Portable must contain the verified lock/snapshot assets. Never adopt a user's runtime
# AppData bytes: they have a different provenance and would bypass the release bundle policy.
foreach ($f in 'jiojiopaw-mihomo.exe', 'geoip.metadb', 'GeoSite.dat') {
    if (-not (Test-Path (Join-Path $core $f))) { throw "portable package missing required asset: $f" }
}

New-Item -ItemType File -Force -Path (Join-Path $pkg '.portable') | Out-Null

# The portable build has no uninstaller - deleting the folder does not remove
# the system component (Windows service). The note lives in its own UTF-8 file so this script stays ASCII
# (CI runs it under Windows PowerShell 5.1, which reads a BOM-less script in the system code page).
Copy-Item (Join-Path $repo 'scripts\portable-readme.txt') (Join-Path $pkg 'README.txt')

if ($Zip) {
    $zipPath = Join-Path $out 'jiojiopaw-windows-portable.zip'
    if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
    Compress-Archive -Path (Join-Path $pkg '*') -DestinationPath $zipPath -CompressionLevel Optimal -Force
    Write-Host "zip: $zipPath"
}

Write-Host "portable: $pkg"
Get-ChildItem $pkg -Recurse -File |
    Select-Object @{ n = 'file'; e = { $_.FullName.Substring($pkg.Length + 1) } },
    @{ n = 'MB'; e = { [math]::Round($_.Length / 1MB, 2) } } |
    Sort-Object file
