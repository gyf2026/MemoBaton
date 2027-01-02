#requires -Version 5.1
<#
.SYNOPSIS
  Install the latest public MemoBaton desktop release, or a verified local ZIP.
.EXAMPLE
  .\install-windows.ps1 -Archive .\MemoBaton-windows-1.0.0-x64.zip -Sha256 $expected
#>
[CmdletBinding()]
param(
    [string] $Archive,
    [string] $Sha256,
    [string] $ProgramsDir,
    [string] $DesktopDir,
    [string] $ReuseRuntimeDir,
    [int] $WaitPid = 0,
    [switch] $Relaunch,
    [switch] $VerifyOnly
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$WindowsHost = [Environment]::OSVersion.Platform -eq [PlatformID]::Win32NT
if (!$VerifyOnly -and (!$WindowsHost -or ![Environment]::Is64BitOperatingSystem)) {
    throw 'MemoBaton desktop requires 64-bit Windows.'
}
if ($VerifyOnly) {
    $ProgramsDir = [IO.Path]::GetTempPath()
} else {
    if (!$ProgramsDir) { $ProgramsDir = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'Programs' }
    if (!$DesktopDir) { $DesktopDir = [Environment]::GetFolderPath('DesktopDirectory') }
    if (!$DesktopDir) { throw 'Cannot locate the current desktop.' }
}
$ProgramsDir = [IO.Directory]::CreateDirectory($ProgramsDir).FullName
$Target = Join-Path $ProgramsDir 'MemoBaton'
$Id = [Guid]::NewGuid().ToString('N')
$Work = [IO.Directory]::CreateDirectory((Join-Path $ProgramsDir ".memobaton-$Id")).FullName
$Previous = Join-Path $Work 'previous'
$NewLink = $null
$BackupLink = $null
$Activated = $false
$Committed = $false
try {
    if (!$Archive) {
        if ($Sha256) { throw 'Use -Sha256 with -Archive.' }
        $Base = 'https://github.com/gyf2026/MemoBaton/releases/latest/download'
        $Manifest = Join-Path $Work 'SHA256SUMS.txt'
        Invoke-WebRequest -UseBasicParsing -Uri "$Base/SHA256SUMS.txt" -OutFile $Manifest
        $Entries = @(Get-Content -LiteralPath $Manifest | Where-Object {
            $_ -cmatch '^[a-fA-F0-9]{64}  MemoBaton-windows-[A-Za-z0-9._+-]+-x64\.zip$'
        })
        if ($Entries.Count -ne 1) { throw 'Expected one Windows x64 ZIP in the latest release.' }
        $Sha256, $Name = $Entries[0] -split '  '
        $Archive = Join-Path $Work 'download.zip'
        Invoke-WebRequest -UseBasicParsing -Uri "$Base/$Name" -OutFile $Archive
    }
    if ($Sha256 -notmatch '^[a-f0-9]{64}$' -or (Get-FileHash -LiteralPath $Archive -Algorithm SHA256).Hash -ne $Sha256) {
        throw 'Missing or incorrect ZIP SHA-256.'
    }
    $Unpacked = Join-Path $Work 'unpacked'
    Expand-Archive -LiteralPath $Archive -DestinationPath $Unpacked
    $Folders = @(Get-ChildItem -Directory -LiteralPath $Unpacked)
    if ($Folders.Count -ne 1 -or $Folders[0].Name -notmatch '^(?:delta-)?MemoBaton-windows-[A-Za-z0-9._+-]+-x64$') {
        throw 'Expected a MemoBaton Windows desktop bundle.'
    }
    $Bundle = $Folders[0].FullName
    $ReuseManifest = Join-Path $Bundle 'runtime-reuse.json'
    if (Test-Path -LiteralPath $ReuseManifest) {
        if ([string]::IsNullOrWhiteSpace($ReuseRuntimeDir) -or !(Test-Path -LiteralPath $ReuseRuntimeDir -PathType Container)) {
            throw 'Delta package requires -ReuseRuntimeDir with matching runtime DLLs.'
        }
        $ReuseData = Get-Content -Raw -LiteralPath $ReuseManifest | ConvertFrom-Json
        if ($ReuseData.kind -ne 'runtime-reuse' -or !$ReuseData.files) {
            throw 'Invalid runtime-reuse.json manifest.'
        }
        foreach ($Prop in $ReuseData.files.PSObject.Properties) {
            $DllName = $Prop.Name
            $ExpectedHash = ([string]$Prop.Value).ToLowerInvariant()
            if ($DllName -match '[\\/:]' -or $DllName -match '\.\.') {
                throw "Unsafe DLL name in runtime-reuse.json: $DllName"
            }
            $SrcDll = Join-Path $ReuseRuntimeDir $DllName
            if (!(Test-Path -LiteralPath $SrcDll -PathType Leaf)) {
                throw "Missing reusable runtime DLL: $SrcDll"
            }
            $ActualHash = (Get-FileHash -LiteralPath $SrcDll -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($ActualHash -ne $ExpectedHash) {
                throw "Runtime DLL hash mismatch for $DllName."
            }
            Copy-Item -Force -LiteralPath $SrcDll -Destination (Join-Path $Bundle $DllName)
        }
        Remove-Item -Force -LiteralPath $ReuseManifest
    }
    foreach ($Name in 'memobaton-desktop.exe','memobaton-server.exe','memobaton.ico',
        'web-dist/index.html','mobile-dist/index.html','sherpa-onnx-c-api.dll','onnxruntime.dll',
        'onnxruntime_providers_shared.dll','msvcp140.dll','vcruntime140.dll','vcruntime140_1.dll') {
        $File = Get-Item -LiteralPath (Join-Path $Bundle $Name)
        if ($File.PSIsContainer -or !$File.Length) { throw "Missing resource: $Name" }
    }
    if ($VerifyOnly) { Write-Output "Verified: $Archive"; return }

    $DesktopDir = [IO.Directory]::CreateDirectory($DesktopDir).FullName
    $Link = Join-Path $DesktopDir 'MemoBaton.lnk'
    $Exe = Join-Path $Target 'memobaton-desktop.exe'
    $Shell = New-Object -ComObject WScript.Shell
    if ((Test-Path -LiteralPath $Link) -and $Shell.CreateShortcut($Link).TargetPath -ne $Exe) {
        throw "Refusing to replace an unrelated shortcut: $Link"
    }
    $Marker = '.memobaton-desktop-install'
    Set-Content -LiteralPath (Join-Path $Bundle $Marker) -Value 'org.memobaton.desktop' -Encoding ASCII
    if (Test-Path -LiteralPath $Target) {
        if (((Get-Item -LiteralPath $Target).Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            !(Test-Path -LiteralPath $Exe -PathType Leaf) -or
            (Get-Content -LiteralPath (Join-Path $Target $Marker) -Raw).Trim() -ne 'org.memobaton.desktop') {
            throw "Refusing to replace an unmanaged folder: $Target"
        }
        if ($WaitPid -gt 0) {
            for ($i = 0; $i -lt 60; $i++) {
                if (!(Get-Process -Id $WaitPid -ErrorAction SilentlyContinue)) { break }
                Start-Sleep -Milliseconds 500
            }
        }
        if (Get-Process -Name memobaton-desktop,memobaton-server -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -and [IO.Path]::GetDirectoryName($_.Path) -eq $Target }) {
            throw 'Quit MemoBaton before updating.'
        }
        [IO.Directory]::Move($Target, $Previous)
    }
    [IO.Directory]::Move($Bundle, $Target)
    $Activated = $true
    $NewLink = Join-Path $DesktopDir "MemoBaton-$Id.lnk"
    $Shortcut = $Shell.CreateShortcut($NewLink)
    $Shortcut.TargetPath = $Exe
    $Shortcut.WorkingDirectory = $Target
    $Shortcut.IconLocation = (Join-Path $Target 'memobaton.ico') + ',0'
    $Shortcut.Description = 'MemoBaton'
    $Shortcut.Save()
    if ($Shell.CreateShortcut($NewLink).TargetPath -ne $Exe) { throw 'Invalid desktop shortcut.' }
    if ([IO.File]::Exists($Link)) {
        $BackupLink = Join-Path $DesktopDir "MemoBaton-old-$Id.lnk"
        [IO.File]::Replace($NewLink, $Link, $BackupLink)
    }
    else { [IO.File]::Move($NewLink, $Link) }
    if ($Relaunch) {
        $Proc = Start-Process -FilePath $Exe -WorkingDirectory $Target -PassThru
        Start-Sleep -Seconds 2
        if ($Proc.HasExited -and $Proc.ExitCode -ne 0) {
            throw "Updated app exited during startup (code $($Proc.ExitCode)); restoring previous version."
        }
    }
    $Committed = $true
    if ($BackupLink) { [IO.File]::Delete($BackupLink) }
    Write-Output "Installed: $Exe"
    Write-Output "Desktop shortcut: $Link"
} finally {
    if (!$Committed) {
        if ($Activated) { [IO.Directory]::Move($Target, $Bundle) }
        if ([IO.Directory]::Exists($Previous)) { [IO.Directory]::Move($Previous, $Target) }
        if ($BackupLink -and [IO.File]::Exists($BackupLink)) {
            [IO.File]::Replace($BackupLink, $Link, $null)
            $BackupLink = $null
        }
    }
    if ($NewLink -and [IO.File]::Exists($NewLink)) { [IO.File]::Delete($NewLink) }
    Remove-Item -LiteralPath $Work -Recurse -Force
}
