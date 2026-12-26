#Requires -Version 7.0
# Build the two independent Cargo workspaces, then verify the exact ZIP we ship.
[CmdletBinding()]
param(
    [string]$Version = (Get-Content -Raw -LiteralPath "$PSScriptRoot/../VERSION").Trim(),
    [string]$OutputDirectory = "$PSScriptRoot/../../dist",
    [switch]$Offline
)
$ErrorActionPreference = 'Stop'
if (-not $IsWindows) { throw 'Run the Windows x64 portable build on Windows.' }
if ($Version -notmatch '^\d+\.\d+\.\d+(-[a-zA-Z0-9]+([.-][a-zA-Z0-9]+)*)?$') {
    throw 'Supply the full AriaNX version, such as 2.0.0-alpha.19.test.1.'
}
$rust = Split-Path -Parent $PSScriptRoot
$output = [IO.Path]::GetFullPath($OutputDirectory, $PWD.Path)
$name = "Aria-Link-$Version-Windows-x64-portable.zip"
$archive = Join-Path $output $name
if ((Test-Path -LiteralPath $archive) -or (Test-Path -LiteralPath "$archive.sha256")) {
    throw "Release already exists. Use -OutputDirectory to keep the previous build. $archive"
}

function Build-AriaBinary([string]$Project, [string]$Binary) {
    $cargoArgs = @('build', '--locked', '--release', '--manifest-path', "$rust/$Project/Cargo.toml",
        '--bin', $Binary, '--message-format=json-render-diagnostics')
    if ($Offline) { $cargoArgs += '--offline' }
    # Use Cargo's actual path, including any configured target directory.
    $exe = cargo @cargoArgs | ForEach-Object {
        $message = $_ | ConvertFrom-Json
        if ($message.reason -eq 'compiler-artifact' -and $message.target.name -eq $Binary) {
            $message.executable
        }
    }
    if ($LASTEXITCODE -ne 0 -or -not $exe) { throw "Failed to build $Binary." }
    $file = [IO.File]::OpenRead($exe)
    try {
        $reader = [IO.BinaryReader]::new($file)
        $file.Position = 0x3c
        $file.Position = $reader.ReadUInt32() + 4
        if ($reader.ReadUInt16() -ne 0x8664) { throw "Expected x64 MSVC output for $Binary." }
    } finally { $file.Dispose() }
    return $exe
}

function Test-AriaBinary([string]$Folder, [string]$Binary) {
    $start = [Diagnostics.ProcessStartInfo]::new((Join-Path $Folder $Binary), '--smoke')
    $start.WorkingDirectory = $Folder
    $start.UseShellExecute = $false
    $start.WindowStyle = 'Hidden'
    $start.CreateNoWindow = $true
    $start.Environment['PATH'] = "$env:SystemRoot\System32;$env:SystemRoot"
    $process = [Diagnostics.Process]::Start($start)
    try {
        if (-not $process.WaitForExit(60000)) {
            $process.Kill()
            throw "$Binary smoke test timed out."
        }
        if ($process.ExitCode -ne 0) {
            throw ('{0} smoke test failed with 0x{1:X8}.' -f $Binary, $process.ExitCode)
        }
    } finally { $process.Dispose() }
}

$vs = & "${env:ProgramFiles(x86)}/Microsoft Visual Studio/Installer/vswhere.exe" -latest -products '*' `
    -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
$runtime = Get-ChildItem "$vs/VC/Redist/MSVC/*/x64/Microsoft.VC*.CRT/vcruntime140.dll" |
    Sort-Object { $_.VersionInfo.FileVersionRaw } -Descending | Select-Object -First 1
if (-not $runtime) { throw 'Install the Visual Studio x64 C++ Build Tools with the redistributable runtime.' }

$files = [ordered]@{
    'aria-link.exe' = Build-AriaBinary 'usb-companion' 'aria-link'
    'aria-link-usb.exe' = Build-AriaBinary 'usb-fixture' 'aria-compare'
    'vcruntime140.dll' = $runtime.FullName
    'Diagnose.cmd' = "$PSScriptRoot/Diagnose.cmd"
    'README.md' = "$PSScriptRoot/README.md"
    'LICENSE' = "$rust/../LICENSE"
    'Figtree-OFL.txt' = "$PSScriptRoot/src/fonts/OFL.txt"
    'Lucide-LICENSE.txt' = "$PSScriptRoot/src/lucide/LICENSE"
}
[IO.Directory]::CreateDirectory($output) | Out-Null
$work = Join-Path $output ('.aria-link-' + [guid]::NewGuid().ToString('N'))
$stage = [IO.Directory]::CreateDirectory("$work/files").FullName
$zip = Join-Path $work $name
$unpacked = Join-Path $work 'extracted'
try {
    Set-Content -LiteralPath "$stage/VERSION" -Value $Version -Encoding ascii
    foreach ($file in $files.GetEnumerator()) {
        Copy-Item -LiteralPath $file.Value -Destination "$stage/$($file.Key)"
    }
    $hashes = foreach ($entry in @($files.Keys) + 'VERSION') {
        $hash = (Get-FileHash -LiteralPath "$stage/$entry" -Algorithm SHA256).Hash.ToLowerInvariant()
        "$hash  $entry"
    }
    Set-Content -LiteralPath "$stage/SHA256SUMS" -Value $hashes -Encoding ascii
    [IO.Compression.ZipFile]::CreateFromDirectory($stage, $zip)
    [IO.Compression.ZipFile]::ExtractToDirectory($zip, $unpacked)
    foreach ($entry in @($files.Keys) + 'VERSION' + 'SHA256SUMS') {
        if ((Get-FileHash -LiteralPath "$stage/$entry").Hash -ne (Get-FileHash -LiteralPath "$unpacked/$entry").Hash) {
            throw "Checksum mismatch for $entry."
        }
    }
    Test-AriaBinary $unpacked 'aria-link-usb.exe'
    Test-AriaBinary $unpacked 'aria-link.exe'
    $digest = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    Set-Content -LiteralPath "$zip.sha256" -Value "$digest  $name" -Encoding ascii
    Move-Item -LiteralPath $zip -Destination $archive
    Move-Item -LiteralPath "$zip.sha256" -Destination "$archive.sha256"
    Write-Output $archive, "$archive.sha256"
} finally {
    # Remove only our new, private staging directory after checking its parent.
    $resolved = (Resolve-Path -LiteralPath $work).Path
    if ((Split-Path -Parent $resolved) -eq (Resolve-Path -LiteralPath $output).Path -and
        (Split-Path -Leaf $resolved) -match '^\.aria-link-[a-f0-9]{32}$') {
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
