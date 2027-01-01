@echo off
setlocal
set PORT=8787
if not defined DWELL_HUB set "DWELL_HUB=/root/dwell-hub"
if not "%~1"=="" set PORT=%~1
echo Starting Dwell-Hub (simulated home) on http://localhost:%PORT%/
start "Dwell-Hub" wsl.exe -d Ubuntu -- %DWELL_HUB%/scripts/serve-sim.sh %PORT%
timeout /t 2 /nobreak >nul
start "" "http://localhost:%PORT%/"
endlocal
