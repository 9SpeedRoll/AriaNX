# Stage a portable folder. Registration is always a separate user action.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Destination,
    [Parameter(Mandatory)][string[]]$RuntimeFiles,
    [string]$Executable,
    [switch]$Verify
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
if ($binary.PSIsContainer -or $binary.Extension -ne '.exe') { throw 'Pass the built artemis-desktop.exe' }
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
if ($Verify) {
    # Keep the caller's drivers and search path intact. Developer DLLs
    # outside the package must not make an incomplete package look usable.
    $start = New-Object System.Diagnostics.ProcessStartInfo
    $start.FileName = Join-Path $folder.FullName 'artemis-desktop.exe'
    $start.WorkingDirectory = $folder.FullName
    $start.Arguments = '--self-test'
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.WindowStyle = 'Hidden'
    $start.EnvironmentVariables['PATH'] = "$env:SystemRoot\System32;$env:SystemRoot"
    $start.EnvironmentVariables['SDL_AUDIO_DRIVER'] = 'dummy'
    $start.EnvironmentVariables['SDL_VIDEO_DRIVER'] = 'dummy'
    $start.EnvironmentVariables['SDL_RENDER_DRIVER'] = 'software'
    $test = [System.Diagnostics.Process]::Start($start)
    try {
        if (-not $test.WaitForExit(60000)) {
            $test.Kill()
            throw 'Packaged self-test timed out. Check the DLL dependencies.'
        }
        if ($test.ExitCode -ne 0) {
            throw ('Packaged self-test failed with 0x{0:X8}. Check the DLL dependencies.' -f $test.ExitCode)
        }
    } finally {
        $test.Dispose()
    }
}
Write-Output $folder.FullName
