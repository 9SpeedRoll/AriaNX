# Generate twelve-frame closed GOPs for the host playback replays.
# Run from rust/ with ffmpeg and ffprobe on PATH. Only write test artifacts.
param([switch]$RecoveryOnly)
$ErrorActionPreference = 'Stop'
$directory = Join-Path (Resolve-Path "$PSScriptRoot/../../..").Path 'target/pipeline-fixtures'
New-Item -ItemType Directory -Path $directory -Force | Out-Null
foreach ($size in '1280x720', '1920x1080', '2048x1536') {
    if ($RecoveryOnly -and $size -eq '1920x1080') { continue }
    $codecs = @('hevc', 'h264')
    if (!$RecoveryOnly -and $size -ne '2048x1536') { $codecs += 'av1', 'hevc10', 'av110' }
    foreach ($codec in $codecs) {
        $pixelFormat = if ($codec.EndsWith('10')) { 'yuv420p10le' } else { 'yuv420p' }
        if ($codec.StartsWith('av1')) {
            $extension = 'ivf'
            $encoder = @('-c:v', 'libaom-av1', '-cpu-used', '8', '-usage', 'realtime',
                         '-lag-in-frames', '0', '-crf', '35', '-row-mt', '1')
        } elseif ($codec.StartsWith('hevc')) {
            $extension = 'hevc'
            $encoder = @('-c:v', 'libx265', '-preset', 'ultrafast', '-tune', 'zerolatency',
                         '-x265-params', 'log-level=error:pools=2:scenecut=0:bframes=0')
        } else {
            $extension = 'h264'
            $encoder = @('-c:v', 'libx264', '-preset', 'ultrafast', '-tune', 'zerolatency',
                         '-bf', '0', '-sc_threshold', '0')
        }
        $file = Join-Path $directory "$size-$codec.$extension"
        ffmpeg -y -nostdin -hide_banner -loglevel error -f lavfi -i "testsrc2=size=${size}:rate=60" `
            -frames:v 12 -pix_fmt $pixelFormat -threads 3 -g 12 @encoder -f $extension $file
        if ($LASTEXITCODE -ne 0) { throw "Encoding failed for $file" }
        $sizes = @(ffprobe -v error -show_entries packet=size -of csv=p=0 $file)
        if ($LASTEXITCODE -ne 0 -or $sizes.Count -ne 12) { throw "Invalid GOP in $file" }
        $sizes | Set-Content -Encoding ascii -LiteralPath "$file.sizes"
    }
}
$env:ARTEMIS_STRESS_DIR = (Resolve-Path $directory).Path
