$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot/../../..").Path
$enet = "$root/extern/moonlight-common-c/enet"
$dir = "$root/rust/target/enet-pipe"
New-Item -Type Directory -Path "$dir/enet" -Force | Out-Null
Copy-Item "$enet/protocol.c" "$dir/enet/protocol.c"
$vc = & "${env:ProgramFiles(x86)}/Microsoft Visual Studio/Installer/vswhere.exe" -latest -products '*' -find 'VC/Auxiliary/Build/vcvars64.bat' | Select-Object -First 1
if (!$vc) { throw 'Install MSVC x64 build tools' }
Push-Location $dir
try {
    git init -q
    git apply --ignore-whitespace --include=enet/protocol.c "$root/patches/moonlight-common-c-native-pipe.patch"
    if ($LASTEXITCODE) { throw 'ENet patch failed' }
    $sources = ('callbacks','compress','host','list','packet','peer','win32') | ForEach-Object { "$enet/$_.c" }
    $sources += "$PSScriptRoot/enet-pipe.c"
    $argsList = ($sources | ForEach-Object { '"' + $_ + '"' }) -join ' '
    & $env:ComSpec /d /c "call ""$vc"" && cl /nologo /std:c11 /MT /DENET_BUILDING_LIB /Ienet /I""$enet/include"" /Fe:enet-pipe.exe $argsList ws2_32.lib winmm.lib"
    if ($LASTEXITCODE) { throw 'ENet build failed' }
    & ./enet-pipe.exe
    if ($LASTEXITCODE) { throw 'ENet regression failed' }
} finally { Pop-Location }
