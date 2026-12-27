@echo off
setlocal
"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -NonInteractive -File "%~dp0Open-External-CAS.ps1" %*
set "external_cas_launch_status=%errorlevel%"
if not "%external_cas_launch_status%"=="0" if "%~1"=="" pause
exit /b %external_cas_launch_status%
