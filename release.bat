@echo off
setlocal
rem Gera a release do Habitos pelo GitHub Actions.
rem Clique duas vezes para gerar a versao atual, ou rode: release.bat 0.1.1 para trocar a versao antes.
cd /d "%~dp0"
set REPO=pedroamericodev/habitos

if not "%~1"=="" (
  powershell -NoProfile -Command "$v='%~1'; foreach($f in 'src-tauri\tauri.conf.json','package.json'){ (Get-Content $f -Raw) -replace '\"version\":\s*\"[^\"]+\"', ('\"version\": \"'+$v+'\"') | Set-Content $f -NoNewline -Encoding utf8 }; (Get-Content src-tauri\Cargo.toml -Raw) -replace '(?m)^version = \"[^\"]+\"', ('version = \"'+$v+'\"') | Set-Content src-tauri\Cargo.toml -NoNewline -Encoding utf8"
  git add -A
  git commit -m "chore: versao %~1"
  git push
)

for /f "usebackq delims=" %%v in (`powershell -NoProfile -Command "(Get-Content src-tauri\tauri.conf.json -Raw | ConvertFrom-Json).version"`) do set VERSAO=%%v
set TAG=v%VERSAO%
echo Gerando release %TAG%...

gh release delete %TAG% --repo %REPO% --yes --cleanup-tag >nul 2>&1
gh api -X DELETE repos/%REPO%/git/refs/tags/%TAG% >nul 2>&1

gh workflow run release.yml --repo %REPO% --ref main || goto erro
timeout /t 6 /nobreak >nul
for /f "usebackq delims=" %%i in (`gh run list --repo %REPO% --workflow release.yml --limit 1 --json databaseId --jq ".[0].databaseId"`) do set RUN=%%i
gh run watch %RUN% --repo %REPO% --exit-status || goto erro

echo.
echo Pronto: https://github.com/%REPO%/releases/tag/%TAG%
pause
exit /b 0

:erro
echo.
echo Deu erro. Se for de login, rode "gh auth login" uma vez e tente de novo.
pause
exit /b 1
