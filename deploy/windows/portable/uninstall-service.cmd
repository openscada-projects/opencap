@echo off
rem Stops and removes the service. %ProgramData%\opencap (config, outbox, logs) stays.
"%~dp0opencap-engine.exe" service uninstall
