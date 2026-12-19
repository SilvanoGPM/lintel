<#
.SYNOPSIS
  Monta os pacotes de uma versão do Lintel em dist\ (usado pelo GitHub Actions).

.DESCRIPTION
  A partir de target\release (compile antes com cargo build --release), gera:
    Lintel-Setup-<versão>.exe    instalador (Inno Setup 6)
    Lintel-<versão>-x64.zip      versão portátil
    SHA256SUMS.txt               códigos de verificação
  Sem o Inno Setup instalado, gera só o .zip.
#>
param(
    [Parameter(Mandatory)][string]$Version
)

$ErrorActionPreference = 'Stop'
$Repo = Split-Path -Parent $PSScriptRoot
$Release = Join-Path $Repo 'target\release'
$Dist = Join-Path $Repo 'dist'
$Stage = Join-Path $Dist "Lintel-$Version"

$plugins = @(Get-ChildItem (Join-Path $Repo 'plugins') -Directory | ForEach-Object {
    $manifest = Join-Path $_.FullName 'plugin.json'
    if (Test-Path $manifest) { (Get-Content $manifest -Raw -Encoding UTF8 | ConvertFrom-Json).main }
} | Where-Object { $_ })
$files = @('lintel.exe') + $plugins
$missing = @($files | Where-Object { -not (Test-Path (Join-Path $Release $_)) })
if ($missing) { throw "Faltam em target\release: $($missing -join ', ')" }

if (Test-Path $Dist) { Remove-Item $Dist -Recurse -Force }
New-Item -ItemType Directory -Force -Path $Stage | Out-Null
foreach ($file in $files) { Copy-Item (Join-Path $Release $file) $Stage }
Copy-Item (Join-Path $Repo 'LICENSE') $Stage

# Portátil.
$zip = Join-Path $Dist "Lintel-$Version-x64.zip"
Compress-Archive -Path (Join-Path $Stage '*') -DestinationPath $zip
Write-Host "zip: $zip"

# Instalador.
$iscc = (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source
if (-not $iscc) {
    $iscc = @("${env:ProgramFiles(x86)}", $env:ProgramFiles, "$env:LOCALAPPDATA\Programs") | Where-Object { $_ } |
        ForEach-Object { Get-ChildItem (Join-Path $_ 'Inno Setup *\ISCC.exe') -ErrorAction SilentlyContinue } |
        Select-Object -First 1 -ExpandProperty FullName
}
if ($iscc) {
    & $iscc /Q "/DAppVersion=$Version" "/DBinDir=$Stage" "/DOutputDir=$Dist" (Join-Path $Repo 'installer\lintel.iss')
    if ($LASTEXITCODE -ne 0) { throw "O Inno Setup falhou (código $LASTEXITCODE)." }
    Write-Host "instalador: $(Join-Path $Dist "Lintel-Setup-$Version.exe")"
} else {
    Write-Warning 'Inno Setup não encontrado: só o .zip foi gerado.'
}

Remove-Item $Stage -Recurse -Force

# Códigos de verificação, no formato do sha256sum.
function Get-Sha256([string]$Path) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $stream = [System.IO.File]::OpenRead($Path)
    try { ([System.BitConverter]::ToString($sha.ComputeHash($stream)) -replace '-', '').ToLower() }
    finally { $stream.Dispose(); $sha.Dispose() }
}
$sums = Get-ChildItem $Dist -File | Where-Object { $_.Name -ne 'SHA256SUMS.txt' } | ForEach-Object {
    "$(Get-Sha256 $_.FullName)  $($_.Name)"
}
# Quebra de linha LF, para o sha256sum -c do Linux/macOS também aceitar.
[System.IO.File]::WriteAllText((Join-Path $Dist 'SHA256SUMS.txt'), (($sums -join "`n") + "`n"))
Get-ChildItem $Dist | Select-Object Name, Length | Format-Table -AutoSize
