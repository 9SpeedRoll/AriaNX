@echo off
setlocal
cd /d "%~dp0" || exit /b 1
aria-usb-probe.exe
set "result=%errorlevel%"
pause
exit /b %result%
