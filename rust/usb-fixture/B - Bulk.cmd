@echo off
setlocal
cd /d "%~dp0" || exit /b 1
aria-compare.exe bulk
set "result=%errorlevel%"
pause
exit /b %result%
