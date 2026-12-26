@echo off
setlocal
cd /d "%~dp0" || exit /b 1
set "RUST_BACKTRACE=1"
echo Starting Aria Link. Leave this window open while testing.
powershell.exe -NoProfile -Command "$ErrorActionPreference='Stop'; $log=Join-Path $env:TEMP 'Aria-Link-startup.log'; $p=Start-Process '.\aria-link.exe' -RedirectStandardError $log -PassThru -Wait; Add-Content $log ('Exit code ' + $p.ExitCode); Get-Content $log; Write-Host 'Log saved to' $log; exit $p.ExitCode"
set "result=%errorlevel%"
pause
exit /b %result%
