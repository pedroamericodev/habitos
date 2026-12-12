# Gera uma release do Hábitos pelo GitHub Actions.
# Uso (na pasta do projeto):  .\scripts\release.ps1            -> usa a versão atual do tauri.conf.json
#                              .\scripts\release.ps1 0.1.1      -> troca a versão, commita, sobe e gera
# Precisa do GitHub CLI logado (gh auth login).
param([string]$Versao)

$ErrorActionPreference = 'Stop'
$repo = 'pedroamericodev/habitos'
$conf = Join-Path $PSScriptRoot '..\src-tauri\tauri.conf.json'

if ($Versao) {
    foreach ($arq in @($conf, (Join-Path $PSScriptRoot '..\package.json'))) {
        (Get-Content $arq -Raw) -replace '"version":\s*"[^"]+"', "`"version`": `"$Versao`"" | Set-Content $arq -NoNewline -Encoding utf8
    }
    $cargo = Join-Path $PSScriptRoot '..\src-tauri\Cargo.toml'
    (Get-Content $cargo -Raw) -replace '(?m)^version = "[^"]+"', "version = `"$Versao`"" | Set-Content $cargo -NoNewline -Encoding utf8
    git add -A
    git commit -m "chore: versão $Versao"
    git push
}

$versao = (Get-Content $conf -Raw | ConvertFrom-Json).version
$tag = "v$versao"
Write-Host "Gerando release $tag..."

# Se já existir release ou tag com esse número, apaga para gerar de novo no código atual.
gh release delete $tag --repo $repo --yes --cleanup-tag 2>$null
gh api -X DELETE "repos/$repo/git/refs/tags/$tag" 2>$null

gh workflow run release.yml --repo $repo --ref main
Start-Sleep 5
$run = gh run list --repo $repo --workflow release.yml --limit 1 --json databaseId --jq '.[0].databaseId'
gh run watch $run --repo $repo --exit-status

Write-Host "Pronto: https://github.com/$repo/releases/tag/$tag"
