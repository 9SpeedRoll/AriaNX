# Run the simulated Switch scheduler from any working directory.
[CmdletBinding(DefaultParameterSetName='Replay')]
param(
    [Parameter(ParameterSetName='Replay')][ValidateRange(0,8000)][int]$LeadUs = 5000,
    [string]$FFmpegRoot,
    [Parameter(ParameterSetName='Replay')]
    [Parameter(ParameterSetName='Hitches')]
    [string]$Trace,
    [Parameter(ParameterSetName='Hitches',Mandatory)][switch]$Hitches,
    [Parameter(ParameterSetName='Rates',Mandatory)][switch]$Rates
)
$ErrorActionPreference = 'Stop'
$saved = @{}
foreach ($key in 'LINK','FFMPEG_INCLUDE_DIR','FFMPEG_LIB_DIR','Path','ARTEMIS_REPLAY_LEAD_US','ARTEMIS_REPLAY_TRACE') {
    $saved[$key] = [Environment]::GetEnvironmentVariable($key)
}
if ($Trace) { $Trace = (Resolve-Path -LiteralPath $Trace).ProviderPath }
Push-Location (Join-Path $PSScriptRoot '../rust')
try {
    if (!$FFmpegRoot -and !$env:FFMPEG_LIB_DIR) {
        $FFmpegRoot = Get-Item "$env:TEMP/aria-eden-*/eden-src/.cache/cpm/ffmpeg/windows-amd64-8*" -ErrorAction SilentlyContinue |
            Sort-Object LastWriteTime -Descending | Select-Object -First 1 -ExpandProperty FullName
    }
    if ($FFmpegRoot) {
        $env:FFMPEG_INCLUDE_DIR = Join-Path $FFmpegRoot 'include'
        $env:FFMPEG_LIB_DIR = Join-Path $FFmpegRoot 'lib'
    }
    if (!$env:FFMPEG_LIB_DIR -or !$env:FFMPEG_INCLUDE_DIR) {
        throw 'Supply -FFmpegRoot with the Windows FFmpeg SDK containing include, lib and bin.'
    }
    $bin = Join-Path (Split-Path $env:FFMPEG_LIB_DIR -Parent) 'bin'
    $env:Path = "$bin;$env:Path"
    $env:LINK = "$env:LINK ole32.lib user32.lib bcrypt.lib"
    $env:ARTEMIS_REPLAY_LEAD_US = "$LeadUs"
    $env:ARTEMIS_REPLAY_TRACE = if ($Trace) { $Trace } else { $null }
    if ($Rates) {
        cargo test --locked --release -p artemis-playback --features ffmpeg --lib vsync::rates:: -- --include-ignored --nocapture --test-threads=1
    } elseif ($Hitches) {
        $filter = if ($Trace) { 'switch_hitch_replay' } else { 'switch_hitch' }
        cargo test --locked --release -p artemis-playback --features ffmpeg --lib $filter -- --ignored --nocapture --test-threads=1
    } else {
        cargo test --locked -p artemis-playback --features ffmpeg --lib switch_profile_replay -- --nocapture --test-threads=1
    }
    if ($LASTEXITCODE) { throw "Switch replay failed ($LASTEXITCODE)" }
} finally {
    Pop-Location
    foreach ($key in $saved.Keys) {
        if ($null -eq $saved[$key]) {
            [Environment]::SetEnvironmentVariable($key, [NullString]::Value)
        } else {
            [Environment]::SetEnvironmentVariable($key, $saved[$key])
        }
    }
}
