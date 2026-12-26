$ErrorActionPreference='Stop'
$vs=& "${env:ProgramFiles(x86)}/Microsoft Visual Studio/Installer/vswhere.exe" -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (!$vs) { throw 'MSVC build tools required' }
$out="$PSScriptRoot/../build/usb-display"
New-Item -ItemType Directory -Force $out | Out-Null
Push-Location $out
try {
    & cmd.exe /d /c "call `"$vs/VC/Auxiliary/Build/vcvars64.bat`" >nul && cl.exe /nologo /std:c11 /W4 /WX /RTC1 /Od `"$PSScriptRoot/tests.c`" `"$PSScriptRoot/control_tests.c`" `"$PSScriptRoot/worker_tests.c`" `"$PSScriptRoot/link.c`" /Fe:tests.exe"
    if ($LASTEXITCODE) { throw 'Test compile failed' }
    & ./tests.exe
    if ($LASTEXITCODE) { throw 'Protocol tests failed' }
} finally { Pop-Location }
