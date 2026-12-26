@echo off
python -B -u "%~dp0cli.py" %*
exit /b %errorlevel%
