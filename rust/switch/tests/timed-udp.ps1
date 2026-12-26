# Replay the pinned C functions with scripted BSD outcomes. Requires Git and MSVC.
param([string]$External)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot/../../..").Path
if (!$External) { $External = "$root/extern" }
$External = (Resolve-Path $External).Path
$vc = & "${env:ProgramFiles(x86)}/Microsoft Visual Studio/Installer/vswhere.exe" -latest -products '*' -find 'VC/Auxiliary/Build/vcvars64.bat' | Select-Object -First 1
if (!$vc) { throw 'Install MSVC x64 build tools' }

function Write-PinnedFile($module, $file) {
    $hash = git -C $root rev-parse "HEAD:extern/$module"
    $lines = git -C "$External/$module" show "${hash}:$file"
    if ($LASTEXITCODE) { throw "Missing pinned $module" }
    [IO.File]::WriteAllText("$dir/$file", ($lines -join "`n") + "`n")
}
function Invoke-SourcePatch($file, $target) {
    [IO.File]::WriteAllText("$dir/change.patch", [IO.File]::ReadAllText("$root/$file").Replace("`r", ""))
    git -c core.autocrlf=false apply "--include=$target" change.patch
    if ($LASTEXITCODE) { throw "Failed to apply $file" }
}
function Get-CSection($file, $begin, $end) {
    $data = [IO.File]::ReadAllText("$dir/$file")
    $i = $data.IndexOf($begin)
    if ($i -lt 0 -or ($j = $data.IndexOf($end, $i)) -le $i) { throw "Review source boundaries in $file" }
    $data.Substring($i, $j - $i)
}

$dir = "$root/rust/target/timed-udp"
New-Item -ItemType Directory -Path "$dir/src" -Force | Out-Null
Push-Location $dir
try {
    git init -q
    if ($LASTEXITCODE) { throw 'Cannot create isolated patch stage' }
    Write-PinnedFile netbird-switch socket_fixed.c
    Write-PinnedFile moonlight-common-c src/PlatformSockets.c
    $before = Get-CSection socket_fixed.c 'ssize_t recvfrom(' 'ssize_t send('
    [IO.File]::WriteAllText("$dir/old.h", $before.Replace('ssize_t recvfrom(', 'ssize_t oldRecv('))
    Invoke-SourcePatch rust/switch/remote/timed-udp.patch socket_fixed.c
    Invoke-SourcePatch patches/moonlight-common-c-netbird-ports.patch src/PlatformSockets.c
    Invoke-SourcePatch patches/moonlight-common-c-switch-receive-buffer.patch src/PlatformSockets.c
    $after = Get-CSection socket_fixed.c 'static inline ssize_t recvfromAttempts(' 'ssize_t send('
    $common = Get-CSection src/PlatformSockets.c 'int recvUdpSocket(' 'void closeSocket('
    # MSVC has no ELF weak symbols. Exercise both resolutions using a function pointer.
    $weak = 'extern int ariaTimedUdpRecv(int, char*, int) __attribute__((weak));'
    if (!$common.Contains($weak)) { throw 'Review timed media hook' }
    $common = $common.Replace($weak, '').Replace('ariaTimedUdpRecv', 'timedHook')
    [IO.File]::WriteAllText("$dir/receiver.h", $after + $common)
    & $env:ComSpec /d /c "call ""$vc"" >nul && cl /nologo /W4 /WX /std:c11 /MT /O2 /I. /Fe:timed-udp.exe ""$PSScriptRoot/timed-udp.c"""
    if ($LASTEXITCODE) { throw 'Timed UDP build failed' }
    & ./timed-udp.exe
    if ($LASTEXITCODE) { throw 'Timed UDP regression' }
} finally { Pop-Location }
