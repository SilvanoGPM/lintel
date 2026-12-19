# Lintel: instala ou atualiza para a versao mais recente publicada no GitHub.
#
#   irm https://raw.githubusercontent.com/SilvanoGPM/lintel/main/scripts/get.ps1 | iex
#
# Baixa o instalador da ultima release, confere o SHA-256 e roda sem perguntas (so para o
# usuario, sem administrador). Configuracoes e temas (%APPDATA%\Lintel) ficam como estao.
# Este arquivo fica so em ASCII de proposito: assim funciona com "irm | iex" em qualquer PowerShell.

& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    $repo = 'SilvanoGPM/lintel'
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    Write-Host '==> Procurando a ultima release do Lintel' -ForegroundColor Cyan
    $headers = @{ 'User-Agent' = 'lintel-get'; 'Accept' = 'application/vnd.github+json' }
    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases/latest" -Headers $headers
    $setup = $release.assets | Where-Object { $_.name -like 'Lintel-Setup-*.exe' } | Select-Object -First 1
    if (-not $setup) { throw "A release $($release.tag_name) nao tem o instalador." }

    $dir = Join-Path $env:TEMP "lintel-get-$($release.tag_name)"
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $file = Join-Path $dir $setup.name
    Write-Host "==> Baixando $($setup.name)" -ForegroundColor Cyan
    Invoke-WebRequest -Uri $setup.browser_download_url -OutFile $file -UseBasicParsing

    $sums = $release.assets | Where-Object { $_.name -eq 'SHA256SUMS.txt' } | Select-Object -First 1
    if ($sums) {
        $sumsFile = Join-Path $dir 'SHA256SUMS.txt'
        Invoke-WebRequest -Uri $sums.browser_download_url -OutFile $sumsFile -UseBasicParsing
        $line = Get-Content $sumsFile | Where-Object { $_ -match [regex]::Escape($setup.name) } | Select-Object -First 1
        $expected = if ($line) { ($line -split '\s+')[0] } else { '' }
        $sha = [System.Security.Cryptography.SHA256]::Create()
        $stream = [System.IO.File]::OpenRead($file)
        try { $actual = ([System.BitConverter]::ToString($sha.ComputeHash($stream)) -replace '-', '').ToLower() }
        finally { $stream.Dispose(); $sha.Dispose() }
        if ($expected -ne $actual) { throw "O SHA-256 do instalador nao confere (esperado $expected, veio $actual)." }
        Write-Host '    SHA-256 conferido'
    }

    Write-Host '==> Instalando' -ForegroundColor Cyan
    $p = Start-Process -FilePath $file -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART' -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "O instalador terminou com o codigo $($p.ExitCode)." }
    Remove-Item $dir -Recurse -Force -ErrorAction SilentlyContinue

    $exe = Join-Path $env:LOCALAPPDATA 'Programs\Lintel\lintel.exe'
    Start-Process -FilePath $exe -WorkingDirectory (Split-Path $exe)
    Write-Host ''
    Write-Host "Lintel $($release.tag_name) pronto. Encoste o mouse no topo da tela." -ForegroundColor Green
}
