# Stage a portable folder. Registration is always a separate user action.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Destination,
    [Parameter(Mandatory)][string[]]$RuntimeFiles,
    [string]$Executable
)
$ErrorActionPreference = 'Stop'
$workspace = Split-Path -Parent $PSScriptRoot
if (-not $Executable) {
    Push-Location -LiteralPath $workspace
    try {
        cargo build --release --offline -p artemis-desktop --features native
        if ($LASTEXITCODE -ne 0) { throw 'Cargo build failed' }
        $metadata = cargo metadata --offline --no-deps --format-version 1 | ConvertFrom-Json
        if ($LASTEXITCODE -ne 0) { throw 'Cargo metadata failed' }
        $Executable = Join-Path $metadata.target_directory 'release/artemis-desktop.exe'
    } finally {
        Pop-Location
    }
}
$binary = Get-Item -LiteralPath $Executable
$files = @(Get-Item -LiteralPath $RuntimeFiles)
if ($files.Where({ $_.Extension -ne '.dll' -or $_.PSIsContainer })) {
    throw 'Pass only the runtime DLLs required by this build'
}
if ($files.Where({ $_.Name -eq 'SDL3.dll' }).Count -ne 1) { throw 'Include SDL3.dll' }
if ($files | Group-Object Name | Where-Object Count -gt 1) { throw 'Duplicate DLL names' }
if (Test-Path -LiteralPath $Destination) { throw 'Choose a new destination folder' }
$folder = New-Item -ItemType Directory -Path $Destination
Copy-Item -LiteralPath $binary.FullName -Destination (Join-Path $folder.FullName 'artemis-desktop.exe')
foreach ($dll in $files) {
    Copy-Item -LiteralPath $dll.FullName -Destination $folder.FullName
}
Copy-Item -LiteralPath (Join-Path $workspace '../LICENSE'), (Join-Path $workspace 'crates/desktop/README.md'), (Join-Path $PSScriptRoot 'register-handler.ps1') -Destination $folder.FullName
Write-Output $folder.FullName
