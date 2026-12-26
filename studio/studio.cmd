@echo off
cd /d "%~dp0"
where pythonw.exe >nul 2>nul || (echo Install Python 3.11 or newer with Tk first. & pause & exit /b 1)
start "ReplayLab Studio" pythonw.exe -B "%~dp0launch.pyw" %*
