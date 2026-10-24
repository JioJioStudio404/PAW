#Requires -Version 5.1
<#
    Windows release build: Full + Lite (NSIS + MSI each).
    ⭐ No portable package is published any more (the portable packer stays in scripts/ for local use).

    Called by the CircleCI job `release-build-windows` (tag release and rehearsal alike). It replaces
    the Windows half of the retired .github/workflows/release.yml — every lesson recorded there is
    kept below and marked.

    Preconditions (the job provides them; this script refuses to run without them):
      * release-assets/            the ONE Geo snapshot, resolved once by `release-resolve-assets`
      * env JJP_BUNDLE_PLATFORM    = windows-amd64   (job-level, V7 S1)
      * env JJP_GEO_SNAPSHOT_DIR   = release-assets  (job-level, V7 S1)
      * Rust 1.92, Node 24, pnpm 10.12.1, 7-Zip; `pnpm install` already done
    Output:
      * unsigned/windows-amd64/    5 artifacts + build-artifacts.json   (persisted to the workspace)
      * acceptance-tools/          jiojiopaw-svc-selftest.exe            (store_artifacts only;
                                                                           never in a package — C5)

    check:release-workflow audits this file: every prepare-bundle call must bind the snapshot, and
    the five content gates below must stay literal (one line each, --lock and --snapshot on it).
#>
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3

$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $repo

function Assert-Exit([string]$what) {
    if ($LASTEXITCODE -ne 0) { throw "$what failed with exit code $LASTEXITCODE" }
}

if ($env:JJP_BUNDLE_PLATFORM -ne 'windows-amd64') { throw 'JJP_BUNDLE_PLATFORM must be windows-amd64 at job level (V7 S1)' }
if ($env:JJP_GEO_SNAPSHOT_DIR -ne 'release-assets') { throw 'JJP_GEO_SNAPSHOT_DIR must be release-assets at job level (V7 S1)' }
if (-not (Test-Path 'release-assets\assets.snapshot.json')) { throw 'release-assets snapshot is missing — attach the workspace first' }

$prefix = 'jiojiopaw'

$sevenZip = (Get-Command 7z -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty Source)
if (-not $sevenZip) { $sevenZip = 'C:\Program Files\7-Zip\7z.exe' }
if (-not (Test-Path $sevenZip)) { throw '7-Zip not found (needed to open the NSIS installers)' }

$dist = Join-Path $repo 'unsigned\windows-amd64'
$work = Join-Path $repo 'target\release-inspect\windows-amd64'
foreach ($dir in $dist, $work) {
    if (Test-Path $dir) { Remove-Item $dir -Recurse -Force }
    New-Item -ItemType Directory -Force $dir | Out-Null
}

# CARGO_TARGET_DIR must stay ABSOLUTE. The 2026-07-30 rehearsal of the old workflow died because a
# relative value resolved against two different bases (`tauri build` runs cargo from src-tauri, the
# collect step from the repo root).
function Set-TargetDir([string]$flavor) {
    $env:CARGO_TARGET_DIR = Join-Path $repo "target\release\windows-amd64\$flavor"
    return $env:CARGO_TARGET_DIR
}

function Build-Installers([string]$flavor) {
    $target = Set-TargetDir $flavor
    & pnpm stage:service
    Assert-Exit "stage:service ($flavor)"
    & node packages/scripts/prepare-bundle.js --flavor $flavor --platform windows-amd64 --snapshot-dir release-assets
    Assert-Exit "prepare-bundle ($flavor)"
    & pnpm --filter @jiojiopaw/desktop tauri build
    Assert-Exit "tauri build ($flavor)"
    $bundle = Join-Path $target 'release\bundle'
    $exe = @(Get-ChildItem (Join-Path $bundle 'nsis\*.exe'))
    $msi = @(Get-ChildItem (Join-Path $bundle 'msi\*.msi'))
    if ($exe.Count -ne 1 -or $msi.Count -ne 1) { throw "expected one $flavor NSIS and one $flavor MSI, found $($exe.Count) / $($msi.Count)" }
    Copy-Item $exe[0].FullName (Join-Path $dist "$prefix-windows-amd64-$flavor.exe")
    Copy-Item $msi[0].FullName (Join-Path $dist "$prefix-windows-amd64-$flavor.msi")
    # The compiled installers hide their registry writes; the generated sources do not.
    node packages/scripts/assert-url-schemes.js --platform windows-amd64 --nsis (Join-Path $target 'release\nsis\x64\installer.nsi') --wxs (Join-Path $target 'release\wix\x64\main.wxs')
    Assert-Exit "URL scheme gate ($flavor)"
}

function Expand-Nsis([string]$flavor) {
    $into = Join-Path $work "$flavor-nsis"
    & $sevenZip x (Join-Path $dist "$prefix-windows-amd64-$flavor.exe") "-o$into" -y | Out-Null
    Assert-Exit "7z extraction ($flavor)"
    return $into
}

function Expand-Msi([string]$flavor) {
    $into = Join-Path $work "$flavor-msi"
    $msi = Join-Path $dist "$prefix-windows-amd64-$flavor.msi"
    $proc = Start-Process -FilePath msiexec.exe -ArgumentList "/a `"$msi`" /qn TARGETDIR=`"$into`"" -Wait -PassThru
    if ($proc.ExitCode -ne 0) { throw "msiexec administrative extraction ($flavor) failed: $($proc.ExitCode)" }
    return $into
}

# ── Full ────────────────────────────────────────────────────────────────────────────────
Build-Installers 'full'
$fullNsis = Expand-Nsis 'full'
node packages/scripts/assert-bundle-contents.js --root $fullNsis --flavor full --platform windows-amd64 --lock packages/scripts/bundled-assets.lock.json --snapshot release-assets
Assert-Exit 'content gate: full NSIS'
$fullMsi = Expand-Msi 'full'
node packages/scripts/assert-bundle-contents.js --root $fullMsi --flavor full --platform windows-amd64 --lock packages/scripts/bundled-assets.lock.json --snapshot release-assets
Assert-Exit 'content gate: full MSI'

# The acceptance probe is built by stage:service but must never ship (C5): keep it as a CI artifact
# for the service acceptance run, taken from the Full target dir before Lite reuses the staging directory.
$tools = Join-Path $repo 'acceptance-tools'
New-Item -ItemType Directory -Force $tools | Out-Null
Copy-Item (Join-Path $env:CARGO_TARGET_DIR 'release\jiojiopaw-svc-selftest.exe') $tools

# ── Lite ────────────────────────────────────────────────────────────────────────────────
Build-Installers 'lite'
$liteNsis = Expand-Nsis 'lite'
node packages/scripts/assert-bundle-contents.js --root $liteNsis --flavor lite --platform windows-amd64 --lock packages/scripts/bundled-assets.lock.json --snapshot release-assets
Assert-Exit 'content gate: lite NSIS'
$liteMsi = Expand-Msi 'lite'
node packages/scripts/assert-bundle-contents.js --root $liteMsi --flavor lite --platform windows-amd64 --lock packages/scripts/bundled-assets.lock.json --snapshot release-assets
Assert-Exit 'content gate: lite MSI'

node packages/scripts/release-artifact-manifest.js --mode build --directory unsigned/windows-amd64 --platform windows-amd64
Assert-Exit 'build artifact manifest'
Get-ChildItem $dist | Select-Object Name, @{ n = 'MB'; e = { [math]::Round($_.Length / 1MB, 2) } }
