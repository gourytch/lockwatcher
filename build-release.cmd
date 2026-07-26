@echo off
rem One-shot release build: workspace binaries + WiX MSI installer.
rem See build-release.ps1 for the actual logic (WiX auto-download included).
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0build-release.ps1" %*
exit /b %ERRORLEVEL%
