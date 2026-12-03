@echo off
rem Registers opencap-engine as a Windows service (automatic start, LocalService) and starts it.
rem Run from an elevated prompt, from the folder the zip was extracted to: the service keeps using
rem this copy of opencap-engine.exe, so extract it somewhere permanent first (for example
rem C:\Program Files\OpenCap).
rem Options: install-service.cmd --account NetworkService   (or LocalSystem, or DOMAIN\user --password ...)
"%~dp0opencap-engine.exe" service install %* || exit /b 1
"%~dp0opencap-engine.exe" service start || exit /b 1
echo.
echo Web UI: http://127.0.0.1:8080/    Config: %ProgramData%\opencap\config
