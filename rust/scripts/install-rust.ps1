# Install MemoBaton Memo Core (memobaton-server.exe) + desktop and mobile Web (web-dist/, mobile-dist/)
# into a clean isolated prefix on Windows.
#
# Does NOT touch the legacy Python deployment, data directory, or port 8765.
# Preserves existing <DataDir> contents on upgrade/reinstall (including legacy
# %LOCALAPPDATA%\MemophinRust installations and memophin.sqlite3 databases).
# Runtime requires ZERO dev tools (no Rust, Node, or Python needed).
#
# Usage:
#   .\rust\scripts\install-rust.ps1 [-BundleDir <DIR> | -Build] [-Prefix <DIR>]
#                                   [-DataDir <DIR>] [-Port <PORT>]
#                                   [-BackupBeforeUpgrade] [-Init]

[CmdletBinding()]
param(
    [string]$BundleDir = "",
    [switch]$Build,
    [string]$Prefix = "",
    [string]$DataDir = "",
    [int]$Port = 8766,
    [switch]$BackupBeforeUpgrade,
    [switch]$Init
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if ($Port -lt 1 -or $Port -gt 65535 -or $Port -eq 8765) {
    throw "Refusing invalid or legacy-reserved port: $Port (use an unused port != 8765)."
}

$NewDefaultPrefix = Join-Path $env:LOCALAPPDATA "MemoBatonRust"
$LegacyDefaultPrefix = Join-Path $env:LOCALAPPDATA "MemophinRust"
if ([string]::IsNullOrWhiteSpace($Prefix)) {
    if (-not [string]::IsNullOrWhiteSpace($env:MEMOBATON_RUST_PREFIX)) {
        $Prefix = $env:MEMOBATON_RUST_PREFIX
    } elseif (-not [string]::IsNullOrWhiteSpace($env:MEMOPHIN_RUST_PREFIX)) {
        $Prefix = $env:MEMOPHIN_RUST_PREFIX
    } elseif ((Test-Path $LegacyDefaultPrefix) -and -not (Test-Path $NewDefaultPrefix)) {
        $Prefix = $LegacyDefaultPrefix
        Write-Host "==> Existing legacy install detected at $LegacyDefaultPrefix; reusing it to preserve data."
    } else {
        $Prefix = $NewDefaultPrefix
    }
}

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = (Resolve-Path (Join-Path $ScriptDir "..\..")).Path

if ([string]::IsNullOrWhiteSpace($DataDir)) {
    $DataDir = Join-Path $Prefix "data"
}

$SrcBin = ""
$SrcWeb = ""
$SrcMobile = ""

if (-not [string]::IsNullOrWhiteSpace($BundleDir)) {
    $SrcBin = Join-Path $BundleDir "memobaton-server.exe"
    $SrcWeb = Join-Path $BundleDir "web-dist"
    $SrcMobile = Join-Path $BundleDir "mobile-dist"
} elseif ($Build) {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw "cargo is required for -Build"
    }
    if (-not (Get-Command npm -ErrorAction SilentlyContinue)) {
        throw "npm is required for -Build"
    }
    Write-Host "==> Building memobaton-server.exe (release, locked)..."
    Push-Location (Join-Path $RepoRoot "rust")
    try {
        cargo build --release --locked --bin memobaton-server
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
    } finally {
        Pop-Location
    }
    foreach ($ui in 'web', 'mobile') {
        Push-Location (Join-Path $RepoRoot "frontend\$ui")
        try {
            npm ci --no-audit --no-fund
            if ($LASTEXITCODE -ne 0) { throw "npm ci failed for $ui" }
            npm run build
            if ($LASTEXITCODE -ne 0) { throw "npm run build failed for $ui" }
        } finally {
            Pop-Location
        }
    }
    $SrcBin = Join-Path $RepoRoot "rust\target\release\memobaton-server.exe"
    $SrcWeb = Join-Path $RepoRoot "frontend\web\dist"
    $SrcMobile = Join-Path $RepoRoot "frontend\mobile\dist"
} elseif ((Test-Path (Join-Path $ScriptDir "memobaton-server.exe")) -and (Test-Path (Join-Path $ScriptDir "web-dist\index.html"))) {
    $SrcBin = Join-Path $ScriptDir "memobaton-server.exe"
    $SrcWeb = Join-Path $ScriptDir "web-dist"
    $SrcMobile = Join-Path $ScriptDir "mobile-dist"
} else {
    $CandidateBin = Join-Path $RepoRoot "rust\target\release\memobaton-server.exe"
    $CandidateWeb = Join-Path $RepoRoot "frontend\web\dist"
    if ((Test-Path $CandidateBin) -and (Test-Path (Join-Path $CandidateWeb "index.html"))) {
        $SrcBin = $CandidateBin
        $SrcWeb = $CandidateWeb
        $SrcMobile = Join-Path $RepoRoot "frontend\mobile\dist"
    } else {
        throw "Could not locate memobaton-server.exe and web-dist\. Pass -BundleDir <DIR> or -Build."
    }
}

if (-not (Test-Path $SrcBin)) {
    throw "Server binary not found: $SrcBin"
}
if (-not (Test-Path (Join-Path $SrcWeb "index.html"))) {
    throw "Official web bundle index.html not found under: $SrcWeb"
}

if (-not (Test-Path -LiteralPath (Join-Path $SrcMobile "index.html") -PathType Leaf)) {
    throw "Mobile bundle index.html not found under: $SrcMobile"
}

$BinDir = Join-Path $Prefix "bin"
$DestBin = Join-Path $BinDir "memobaton-server.exe"
$LegacyDestBin = Join-Path $BinDir "memophin-server.exe"
$DestMobile = Join-Path $Prefix "mobile-dist"
$DestWeb = Join-Path $Prefix "web-dist"
$BackupDir = Join-Path $DataDir "backups"
$NewDbPath = Join-Path $DataDir "memobaton.sqlite3"
$LegacyDbPath = Join-Path $DataDir "memophin.sqlite3"
$ExistingDb = ""
if (Test-Path $NewDbPath) {
    $ExistingDb = $NewDbPath
} elseif (Test-Path $LegacyDbPath) {
    $ExistingDb = $LegacyDbPath
}

New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
New-Item -ItemType Directory -Force -Path $DataDir | Out-Null

$IsUpgrade = -not [string]::IsNullOrWhiteSpace($ExistingDb)
if ($IsUpgrade) {
    Write-Host "==> Existing database detected at $ExistingDb (preserving data)."
    if ($BackupBeforeUpgrade) {
        $BackupTool = if (Test-Path $DestBin) { $DestBin } elseif (Test-Path $LegacyDestBin) { $LegacyDestBin } else { $SrcBin }
        Write-Host "==> Creating pre-upgrade backup in $BackupDir..."
        & $BackupTool --data-dir $DataDir backup --out $BackupDir | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "Pre-upgrade backup failed with exit code $LASTEXITCODE" }
        Write-Host "    Pre-upgrade backup created."
    }
}

# Stage all assets before changing the installed version.
$Stage = Join-Path $Prefix (".install-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $Stage | Out-Null
$Items = @(
    @{ Source = $SrcWeb; Destination = $DestWeb }
    @{ Source = $SrcMobile; Destination = $DestMobile }
    @{ Source = $SrcBin; Destination = $DestBin }
)
$Docs = if ($SrcBin -eq (Join-Path $RepoRoot "rust\target\release\memobaton-server.exe")) {
    $RepoRoot
} else {
    Split-Path -Parent $SrcBin
}
foreach ($Doc in 'LICENSE', 'NOTICE', 'THIRD_PARTY.txt') {
    $Source = Join-Path $Docs $Doc
    if (Test-Path -LiteralPath $Source -PathType Leaf) {
        $Items += @{ Source = $Source; Destination = Join-Path $Prefix $Doc }
    }
}
$Changes = @()
try {
    foreach ($Item in $Items) {
        $Name = Split-Path -Leaf $Item.Destination
        Copy-Item -LiteralPath $Item.Source -Recurse -Destination (Join-Path $Stage $Name)
    }
    foreach ($Item in $Items) {
        $Name = Split-Path -Leaf $Item.Destination
        $Previous = Join-Path $Stage "old-$Name"
        if (Test-Path -LiteralPath $Item.Destination) {
            Move-Item -LiteralPath $Item.Destination -Destination $Previous
        }
        $Changes = @($Item) + $Changes
        Move-Item -LiteralPath (Join-Path $Stage $Name) -Destination $Item.Destination
    }
} catch {
    foreach ($Item in $Changes) {
        $Name = Split-Path -Leaf $Item.Destination
        $Previous = Join-Path $Stage "old-$Name"
        if (Test-Path -LiteralPath $Item.Destination) {
            Move-Item -LiteralPath $Item.Destination -Destination (Join-Path $Stage "failed-$Name")
        }
        if (Test-Path -LiteralPath $Previous) {
            Move-Item -LiteralPath $Previous -Destination $Item.Destination
        }
    }
    Remove-Item -LiteralPath $Stage -Recurse -Force
    throw
}
Remove-Item -LiteralPath $Stage -Recurse -Force

# Generate runtime launcher script (zero dev tools required at runtime)
$Launcher = Join-Path $Prefix "run-memobaton-rust.ps1"
$EscDataDir = $DataDir.Replace("'", "''")
$EscDestMobile = $DestMobile.Replace("'", "''")
$EscDestWeb = $DestWeb.Replace("'", "''")
$EscDestBin = $DestBin.Replace("'", "''")
$LauncherBody = @"
param([Parameter(ValueFromRemainingArguments = `$true)][string[]]`$ExtraArgs)
if (-not `$env:MEMOBATON_DATA_DIR) { `$env:MEMOBATON_DATA_DIR = if (`$env:MEMOPHIN_DATA_DIR) { `$env:MEMOPHIN_DATA_DIR } else { '$EscDataDir' } }
if (-not `$env:MEMOBATON_WEB_DIR) { `$env:MEMOBATON_WEB_DIR = if (`$env:MEMOPHIN_WEB_DIR) { `$env:MEMOPHIN_WEB_DIR } else { '$EscDestWeb' } }
if (-not `$env:MEMOBATON_MOBILE_DIR) { `$env:MEMOBATON_MOBILE_DIR = '$EscDestMobile' }
if (-not `$env:MEMOBATON_SERVER_HOST) { `$env:MEMOBATON_SERVER_HOST = if (`$env:MEMOPHIN_SERVER_HOST) { `$env:MEMOPHIN_SERVER_HOST } else { '127.0.0.1' } }
if (-not `$env:MEMOBATON_SERVER_PORT) { `$env:MEMOBATON_SERVER_PORT = if (`$env:MEMOPHIN_SERVER_PORT) { `$env:MEMOPHIN_SERVER_PORT } else { '$Port' } }
if (-not `$env:MEMOBATON_REQUIRE_TOKEN) { `$env:MEMOBATON_REQUIRE_TOKEN = if (`$env:MEMOPHIN_REQUIRE_TOKEN) { `$env:MEMOPHIN_REQUIRE_TOKEN } else { 'true' } }
& '$EscDestBin' @ExtraArgs
exit `$LASTEXITCODE
"@
Set-Content -Path $Launcher -Value $LauncherBody -Encoding UTF8

$BootstrapFile = ""
if ($Init -and -not $IsUpgrade) {
    Write-Host "==> Initializing isolated instance identity (pair-local)..."
    $SecretsDir = Join-Path $DataDir ".secrets"
    New-Item -ItemType Directory -Force -Path $SecretsDir | Out-Null
    $CurrentUser = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
    # Restrict .secrets directory ACL to current user before writing credentials.
    & icacls $SecretsDir /inheritance:r /grant:r "${CurrentUser}:(OI)(CI)F" | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Failed to restrict ACL on $SecretsDir" }

    $BootstrapFile = Join-Path $SecretsDir "bootstrap-owner-token.json"
    $BootstrapTmp = Join-Path $SecretsDir ".bootstrap-owner-token.json.tmp.$PID"
    try {
        $PairJson = (& $DestBin --data-dir $DataDir pair-local --json | Out-String)
        if ($LASTEXITCODE -ne 0) { throw "pair-local failed with exit code $LASTEXITCODE" }
        [System.IO.File]::WriteAllText($BootstrapTmp, $PairJson, (New-Object System.Text.UTF8Encoding($false)))
        & icacls $BootstrapTmp /inheritance:r /grant:r "${CurrentUser}:F" | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "Failed to restrict ACL on $BootstrapTmp" }
        Move-Item -Force -Path $BootstrapTmp -Destination $BootstrapFile
    } finally {
        if (Test-Path $BootstrapTmp) { Remove-Item -Force $BootstrapTmp -ErrorAction SilentlyContinue }
    }
    Write-Host "    Initialized database & owner identity at $DataDir."
    Write-Host "    Bootstrap owner credentials saved (user-only ACL) to:"
    Write-Host "      $BootstrapFile"
    Write-Host "    Read this file privately to sign in or configure clients; delete it once stored safely."
}

Write-Host ""
Write-Host "MemoBaton Memo Core + Official Web installed successfully!"
Write-Host "  Binary:   $DestBin"
Write-Host "  Mobile:   $DestMobile"
Write-Host "  Web UI:   $DestWeb"
Write-Host "  Data dir: $DataDir (preserved on upgrades)"
Write-Host "  Launcher: $Launcher"
if (-not [string]::IsNullOrWhiteSpace($BootstrapFile)) {
    Write-Host "  Bootstrap credentials: $BootstrapFile (user-only ACL; do not share or commit)"
}
Write-Host ""
Write-Host "Next steps (isolated, never touches legacy port 8765):"
Write-Host "  1. First-time bootstrap (if -Init was not passed; prints one-time tokens):"
Write-Host "       & '$Launcher' pair-local --json"
Write-Host "  2. Start server with bundled offline Web UI:"
Write-Host "       & '$Launcher'"
Write-Host "     Open: http://127.0.0.1:$Port/"
Write-Host "  3. Create a verified backup before upgrades:"
Write-Host "       & '$Launcher' backup --out '$BackupDir'"
Write-Host "  4. Verify database health:"
Write-Host "       & '$Launcher' doctor --json"
Write-Host ""
Write-Host "NOTE: macOS/Linux verification does NOT substitute for Windows native testing."
