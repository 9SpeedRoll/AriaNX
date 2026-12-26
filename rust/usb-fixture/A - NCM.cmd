@echo off
setlocal
cd /d "%~dp0" || exit /b 1
aria-compare.exe ncm
set "result=%errorlevel%"
pause
exit /b %result%
