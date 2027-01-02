<#
.SYNOPSIS
  Packages a self-contained Windows portable bundle containing:
  - memobaton-desktop.exe
  - memobaton-server.exe
  - memobaton.ico
  - web-dist/ (official frontend/web/dist)
  - mobile-dist/ (official frontend/mobile/dist)
  - Sherpa ONNX, ONNX Runtime and Visual C++ x64 runtime DLLs
  - SHA256SUMS.txt
  Into a verifiable ZIP archive (`MemoBaton-windows-<version>-<arch>.zip`) + `.sha256`.

.NOTES
  Must be executed and verified on a real Windows machine for release acceptance.
  macOS compilation or dry-runs do NOT substitute for Windows hardware verification.
#>
param(
  [string]$OutDir = "",
  [string]$Version = "1.0.0",
  [string]$Arch = "x64",
  [string]$ServerBin = "",
  [string]$DesktopBin = "",
  [string]$WebDist = "",
  [string]$MobileDist = "",
  [string]$RuntimeDir = "",
  [switch]$EmitDelta,
  [switch]$SkipBuild,
  [switch]$DryRun
)

$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$DesktopWs = Resolve-Path (Join-Path $ScriptDir "..")
$RustWs = Resolve-Path (Join-Path $DesktopWs "..")
$RepoRoot = Resolve-Path (Join-Path $RustWs "..")

if ([string]::IsNullOrWhiteSpace($OutDir)) {
  $OutDir = Join-Path $DesktopWs "dist"
}
if ([string]::IsNullOrWhiteSpace($WebDist)) {
  $WebDist = Join-Path $RepoRoot "frontend\web\dist"
}
if ([string]::IsNullOrWhiteSpace($MobileDist)) {
  $MobileDist = Join-Path $RepoRoot "frontend\mobile\dist"
}
if ($Arch -ne "x64") { throw "Only x64 runtime binaries are supported" }
$SherpaVersion = "v1.12.7"
$UseCache = [string]::IsNullOrWhiteSpace($RuntimeDir)
if ($UseCache) {
  $RuntimeDir = Join-Path $DesktopWs "target\vendor-sherpa-$SherpaVersion\windows-x64"
}
$SherpaHashes = @{
  "sherpa-onnx-c-api.dll" = "47e7e40dbc75c1b34f9c6907d6db79cbfcecb31b798cd3145683592f20b4a02e"
  "onnxruntime.dll" = "b9dba35ec85d49c0186332c19a01601ae598ede701b79dcc70de50d4dba36fa6"
  "onnxruntime_providers_shared.dll" = "ba645bf03bd60df622cf27d6111d1359506a90d0e3b5558f0a271f0b560cf97c"
}
$CrtNames = @("msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll")
$RuntimeFiles = @($SherpaHashes.Keys) + $CrtNames

function Assert-WebDist($Dir, $Mount) {
  $Html = Get-Content -Raw -LiteralPath (Join-Path $Dir "index.html")
  $HasJs = $false
  foreach ($Ref in [regex]::Matches($Html, '(src|href)="([^"]+)"')) {
    $Asset = $Ref.Groups[2].Value
    if ($Asset.StartsWith($Mount)) { $Asset = $Asset.Substring($Mount.Length) }
    if ($Asset -match '^/|:|\.\./' -or (Get-Item -LiteralPath (Join-Path $Dir $Asset)).Length -le 0) {
      throw "Invalid asset for $Mount in $Dir - $Asset"
    }
    if ($Asset.EndsWith(".js")) { $HasJs = $true }
  }
  if (-not $HasJs) { throw "Missing built JS in $Dir" }
}

function Assert-X64($Path) {
  $Reader = [System.IO.BinaryReader]::new([System.IO.File]::OpenRead((Resolve-Path -LiteralPath $Path).Path))
  try {
    $Reader.BaseStream.Position = 0x3c
    $Reader.BaseStream.Position = $Reader.ReadUInt32()
    if ($Reader.ReadUInt32() -ne 0x4550 -or $Reader.ReadUInt16() -ne 0x8664) {
      throw "Expected an x64 PE binary at $Path"
    }
  } finally { $Reader.Dispose() }
}

# A pre-populated -RuntimeDir also supports offline builds. Never source DLLs
# from PATH or System32, which can hide missing dependencies on a clean PC.
function Initialize-Runtime {
  New-Item -ItemType Directory -Force -Path $RuntimeDir | Out-Null
  if ($SherpaHashes.Keys | Where-Object { -not (Test-Path (Join-Path $RuntimeDir $_)) }) {
    $Name = "sherpa-onnx-$SherpaVersion-win-x64-shared-no-tts"
    $Archive = Join-Path $RuntimeDir "$Name.tar.bz2"
    $Url = "https://github.com/k2-fsa/sherpa-onnx/releases/download/$SherpaVersion/$Name.tar.bz2"
    Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile $Archive
    if ((Get-FileHash $Archive -Algorithm SHA256).Hash -ne "af0690b40a2573845ae276ac764ce80ae8dd8d88c686611a44b6cdf149cb6f11") {
      throw "Sherpa ONNX archive checksum mismatch"
    }
    $Members = $SherpaHashes.Keys | ForEach-Object { "$Name/lib/$_" }
    tar -xjf $Archive -C $RuntimeDir --strip-components 2 @Members
    if ($LASTEXITCODE -ne 0) { throw "Cannot extract $Archive" }
  }
  if ($CrtNames | Where-Object { -not (Test-Path (Join-Path $RuntimeDir $_)) }) {
    $Crt = $null
    if ($env:VCToolsRedistDir) {
      $Crt = Get-Item "$env:VCToolsRedistDir\x64\Microsoft.VC*.CRT" | Select-Object -Last 1
    } elseif (${env:ProgramFiles(x86)}) {
      $VsWhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
      if (Test-Path $VsWhere) {
        $Vs = & $VsWhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if ($Vs) {
          $Crt = Get-Item "$Vs\VC\Redist\MSVC\14.*\x64\Microsoft.VC*.CRT" | Sort-Object FullName | Select-Object -Last 1
        }
      }
    }
    if (-not $Crt) { throw "Provide -RuntimeDir with the x64 DLLs or install Visual Studio C++ Build Tools" }
    foreach ($Dll in $CrtNames) { Copy-Item (Join-Path $Crt.FullName $Dll) $RuntimeDir -Force }
  }
}

$AssetsDir = Join-Path $DesktopWs "assets"
$IconPath = Join-Path $AssetsDir "memobaton.ico"
if ([string]::IsNullOrWhiteSpace($ServerBin)) {
  $ServerBin = Join-Path $RustWs "target\release\memobaton-server.exe"
}
if ([string]::IsNullOrWhiteSpace($DesktopBin)) {
  $DesktopBin = Join-Path $DesktopWs "target\release\memobaton-desktop.exe"
}

$BundleName = "MemoBaton-windows-$Version-$Arch"
$BundleDir = Join-Path $OutDir $BundleName
$ZipPath = "$BundleDir.zip"

Write-Host "Windows bundle plan:"
Write-Host "  bundle:   $BundleDir"
Write-Host "  zip:      $ZipPath"
Write-Host "  desktop:  $DesktopBin"
Write-Host "  server:   $ServerBin"
Write-Host "  icon:     $IconPath"
Write-Host "  web-dist: $WebDist"
Write-Host "  mobile:   $MobileDist"
Write-Host "  runtime:  $RuntimeDir"
Write-Host "  version:  $Version"
Write-Host "  arch:     $Arch"

Assert-WebDist $WebDist "/"
Assert-WebDist $MobileDist "/mobile/"
if ($UseCache -and -not $DryRun) { Initialize-Runtime }
foreach ($Dll in $RuntimeFiles) {
  $Path = Join-Path $RuntimeDir $Dll
  if ($DryRun -and $UseCache -and -not (Test-Path $Path)) {
    Write-Host "[dry-run] Will obtain $Dll at build time"
    continue
  }
  Assert-X64 $Path
  if ($SherpaHashes.ContainsKey($Dll) -and (Get-FileHash $Path -Algorithm SHA256).Hash -ne $SherpaHashes[$Dll]) {
    throw "Checksum mismatch for $Path. Expected Sherpa ONNX $SherpaVersion."
  }
}

if ($DryRun) {
  Write-Host "[dry-run] No files written."
  exit 0
}

if (-not $SkipBuild) {
  if (-not $PSBoundParameters.ContainsKey("ServerBin")) {
    Push-Location $RustWs
    cargo build --release --locked --bin memobaton-server
    if ($LASTEXITCODE -ne 0) { throw "memobaton-server build failed (exit $LASTEXITCODE)" }
    Pop-Location
  }

  if (-not $PSBoundParameters.ContainsKey("DesktopBin")) {
    Push-Location $DesktopWs
    cargo build --release --locked --bin memobaton-desktop
    if ($LASTEXITCODE -ne 0) { throw "memobaton-desktop build failed (exit $LASTEXITCODE)" }
    Pop-Location
  }
}

if (-not (Test-Path $ServerBin)) { throw "Missing memobaton-server.exe at $ServerBin" }
if (-not (Test-Path $DesktopBin)) { throw "Missing memobaton-desktop.exe at $DesktopBin" }
if (-not (Test-Path $IconPath)) { throw "Missing memobaton.ico at $IconPath" }
Assert-X64 $DesktopBin
Assert-X64 $ServerBin

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
if (Test-Path $BundleDir) { Remove-Item -Recurse -Force $BundleDir }
New-Item -ItemType Directory -Force -Path (Join-Path $BundleDir "web-dist") | Out-Null

Copy-Item -Force $DesktopBin (Join-Path $BundleDir "memobaton-desktop.exe")
Copy-Item -Force $ServerBin (Join-Path $BundleDir "memobaton-server.exe")
Copy-Item -Force $IconPath (Join-Path $BundleDir "memobaton.ico")
Copy-Item -Force (Join-Path $ScriptDir "install-windows.ps1") (Join-Path $BundleDir "install-windows.ps1")
Copy-Item -Recurse -Force (Join-Path $WebDist "*") (Join-Path $BundleDir "web-dist")

Copy-Item -Recurse -Force -LiteralPath $MobileDist -Destination (Join-Path $BundleDir "mobile-dist")
foreach ($Doc in 'LICENSE', 'NOTICE', 'THIRD_PARTY.txt') {
  Copy-Item -LiteralPath (Join-Path $RepoRoot $Doc) -Destination $BundleDir
}
foreach ($Dll in $RuntimeFiles) { Copy-Item (Join-Path $RuntimeDir $Dll) $BundleDir }

$BundlePrefix = (Resolve-Path $BundleDir).Path.TrimEnd('\', '/') + [System.IO.Path]::DirectorySeparatorChar
$FilesToHash = Get-ChildItem -Path $BundleDir -Recurse -File |
  Where-Object { $_.Name -ne "SHA256SUMS.txt" } |
  Sort-Object FullName

$Hashes = foreach ($File in $FilesToHash) {
  $Rel = $File.FullName.Substring($BundlePrefix.Length).Replace('\', '/')
  $Hash = (Get-FileHash -Algorithm SHA256 $File.FullName).Hash.ToLowerInvariant()
  "$Hash  $Rel"
}
Set-Content -Path (Join-Path $BundleDir "SHA256SUMS.txt") -Value $Hashes -Encoding UTF8

if (Test-Path $ZipPath) { Remove-Item -Force $ZipPath }
Compress-Archive -Path $BundleDir -DestinationPath $ZipPath -Force

if (-not (Test-Path $ZipPath)) { throw "ZIP archive was not created at $ZipPath" }
$ZipInfo = Get-Item $ZipPath
if ($ZipInfo.Length -le 0) { throw "ZIP archive is empty at $ZipPath" }
$ZipHash = (Get-FileHash -Algorithm SHA256 $ZipPath).Hash.ToLowerInvariant()
Set-Content -Path "$ZipPath.sha256" -Value "$ZipHash  $(Split-Path -Leaf $ZipPath)" -Encoding UTF8

Write-Host "Packaged Windows bundle: $ZipPath ($($ZipInfo.Length) bytes)"
Write-Host "ZIP SHA-256: $ZipHash"

if ($EmitDelta) {
  $DeltaName = "delta-$BundleName"
  $DeltaDir = Join-Path $OutDir $DeltaName
  $DeltaZip = "$DeltaDir.zip"
  if (Test-Path $DeltaDir) { Remove-Item -Recurse -Force $DeltaDir }
  Copy-Item -Recurse -Force -LiteralPath $BundleDir -Destination $DeltaDir
  $RuntimeReuseHashes = @{}
  foreach ($Dll in $RuntimeFiles) {
    $DllPath = Join-Path $DeltaDir $Dll
    if (Test-Path $DllPath) {
      $RuntimeReuseHashes[$Dll] = (Get-FileHash -Algorithm SHA256 $DllPath).Hash.ToLowerInvariant()
      Remove-Item -Force $DllPath
    }
  }
  $ReuseMeta = @{ kind = "runtime-reuse"; files = $RuntimeReuseHashes } | ConvertTo-Json -Depth 4
  Set-Content -Path (Join-Path $DeltaDir "runtime-reuse.json") -Value $ReuseMeta -Encoding UTF8
  if (Test-Path $DeltaZip) { Remove-Item -Force $DeltaZip }
  Compress-Archive -Path $DeltaDir -DestinationPath $DeltaZip -Force
  $DeltaMeta = @{ kind = "runtime-reuse"; runtime_hashes = $RuntimeReuseHashes } | ConvertTo-Json -Depth 4
  Set-Content -Path "$DeltaZip.delta-meta.json" -Value $DeltaMeta -Encoding UTF8
  $DeltaSize = (Get-Item $DeltaZip).Length
  Write-Host "Packaged Windows runtime-reuse delta: $DeltaZip ($DeltaSize bytes vs full $($ZipInfo.Length) bytes)"
}
