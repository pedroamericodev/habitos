@echo off
rem Gera a release do Habitos. Clique duas vezes, ou: release.bat 0.1.1 para trocar a versao.
cd /d "%~dp0"
powershell -NoProfile -ExecutionPolicy Bypass -File "scripts\release.ps1" %*
echo.
pause
