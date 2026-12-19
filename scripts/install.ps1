<#
.SYNOPSIS
  Instala ou atualiza o Lintel e os plugins que vêm com ela.

.DESCRIPTION
  Compila o release, fecha a ilha que estiver rodando, copia a ilha e os plugins para
  %LOCALAPPDATA%\Programs\Lintel, cria o atalho no Menu Iniciar, registra em
  "Aplicativos instalados" (com desinstalação), ajusta o "Iniciar com o Windows" e os hooks
  do Claude Code para o novo caminho e abre a ilha instalada.

  Rodar de novo atualiza. As configurações, temas e dados dos plugins ficam em
  %APPDATA%\Lintel e não são tocados.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\install.ps1
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\install.ps1 -NoBuild
#>
param(
    # Usa o que já está em target\release, sem compilar.
    [switch]$NoBuild,
    # Não abre a ilha no fim (e não ajusta os hooks do Claude Code).
    [switch]$NoStart
)

$ErrorActionPreference = 'Stop'

$AppId = 'Lintel'
$AppName = 'Lintel'
$InstallDir = Join-Path $env:LOCALAPPDATA "Programs\$AppId"
$Repo = Split-Path -Parent $PSScriptRoot
$Release = Join-Path $Repo 'target\release'
# O mesmo registro que o instalador .exe (Inno Setup, AppId=Lintel) usa.
$UninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\${AppId}_is1"
$RunKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$Shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) "$AppName.lnk"
$ClaudeSettings = Join-Path $env:USERPROFILE '.claude\settings.json'
$HookMark = '--send claude'

function Write-Step([string]$text) { Write-Host "==> $text" -ForegroundColor Cyan }

Add-Type -ErrorAction SilentlyContinue @'
using System; using System.Runtime.InteropServices; using System.Text;
public static class IslandWin {
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc p, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
    public static int CloseIsland(uint pid) {
        int sent = 0;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            var sb = new StringBuilder(64); GetClassName(h, sb, 64);
            if (p == pid && sb.ToString() == "DynamicIslandWindow") { PostMessage(h, 0x0010, IntPtr.Zero, IntPtr.Zero); sent++; }
            return true;
        }, IntPtr.Zero);
        return sent;
    }
}
'@

# Ilhas rodando (o processo principal; os `--send` dos hooks duram milissegundos), inclusive
# as de antes do nome Lintel.
function Get-IslandHosts {
    @(Get-CimInstance Win32_Process -Filter "Name = 'lintel.exe' OR Name = 'dynamic-island.exe'" |
        Where-Object { $_.CommandLine -notmatch '--send' })
}

function Wait-Gone([int[]]$ids, [int]$seconds) {
    $deadline = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $deadline) {
        if (-not (Get-Process -Id $ids -ErrorAction SilentlyContinue)) { return $true }
        Start-Sleep -Milliseconds 300
    }
    -not (Get-Process -Id $ids -ErrorAction SilentlyContinue)
}

# Fecha a ilha como o "Sair" da bandeja (salva o config e encerra os plugins). Devolve os
# caminhos do que estava rodando, para reabrir se algo der errado.
function Stop-Island {
    $hosts = Get-IslandHosts
    if (-not $hosts) { return @() }
    $paths = @($hosts | ForEach-Object { $_.ExecutablePath } | Select-Object -Unique)
    $ids = @($hosts | ForEach-Object { [int]$_.ProcessId })
    $children = @(Get-CimInstance Win32_Process | Where-Object { $ids -contains [int]$_.ParentProcessId } |
        ForEach-Object { [int]$_.ProcessId })

    Write-Step 'Fechando a ilha que está rodando'
    # `--quit` vem da versão instalada; versões antigas não o conhecem, e para elas fechar a
    # janela dá no mesmo (salva o config e encerra os plugins).
    $installed = Join-Path $InstallDir 'lintel.exe'
    if (Test-Path $installed) { & $installed --quit | Out-Null }
    if (-not (Test-Path $installed) -or -not (Wait-Gone $ids 15)) {
        foreach ($id in $ids) { [void][IslandWin]::CloseIsland([uint32]$id) }
        if (-not (Wait-Gone $ids 60)) {
            Write-Warning 'A ilha não fechou sozinha; encerrando à força.'
            Stop-Process -Id $ids -Force -ErrorAction SilentlyContinue
            [void](Wait-Gone $ids 10)
        }
    }
    if ($children -and -not (Wait-Gone $children 10)) {
        Stop-Process -Id $children -Force -ErrorAction SilentlyContinue
        [void](Wait-Gone $children 5)
    }
    $paths
}

# --- O que instalar ---------------------------------------------------------------------------

$plugins = @(Get-ChildItem (Join-Path $Repo 'plugins') -Directory | ForEach-Object {
    $manifest = Join-Path $_.FullName 'plugin.json'
    if (Test-Path $manifest) { (Get-Content $manifest -Raw -Encoding UTF8 | ConvertFrom-Json).main }
} | Where-Object { $_ })
$files = @('lintel.exe') + $plugins

$version = (Select-String -Path (Join-Path $Repo 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' |
    Select-Object -First 1).Matches[0].Groups[1].Value
$commit = ''
try { $commit = (& git -C $Repo rev-parse --short HEAD 2>$null) } catch {}
if ($commit) { $version = "$version+$commit" }

# --- Fechar, compilar, copiar ------------------------------------------------------------------

$stopped = @(Stop-Island)
try {
    if (-not $NoBuild) {
        Write-Step 'Compilando (cargo build --release)'
        Push-Location $Repo
        try { & cargo build --release } finally { Pop-Location }
        if ($LASTEXITCODE -ne 0) { throw "A compilação falhou (código $LASTEXITCODE)." }
    }
    $missing = @($files | Where-Object { -not (Test-Path (Join-Path $Release $_)) })
    if ($missing) { throw "Faltam em target\release: $($missing -join ', '). Rode sem -NoBuild." }

    Write-Step "Copiando para $InstallDir"
    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    foreach ($file in $files) {
        Copy-Item -LiteralPath (Join-Path $Release $file) -Destination $InstallDir -Force
    }
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'uninstall.ps1') -Destination $InstallDir -Force
    # Plugins que saíram do pacote.
    Get-ChildItem $InstallDir -Filter 'island-*.exe' | Where-Object { $files -notcontains $_.Name } |
        Remove-Item -Force
} catch {
    foreach ($path in $stopped) {
        if (Test-Path $path) { Start-Process -FilePath $path -WorkingDirectory (Split-Path $path) }
    }
    throw
}

$exe = Join-Path $InstallDir 'lintel.exe'

# --- Instalação de antes do nome Lintel ("Dynamic Island") -------------------------------------

$legacyKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\DynamicIsland'
$legacyDir = Join-Path $env:LOCALAPPDATA 'Programs\DynamicIsland'
$legacyLink = Join-Path ([Environment]::GetFolderPath('Programs')) 'Dynamic Island.lnk'
$legacyRun = (Get-ItemProperty -Path $RunKey -Name 'DynamicIsland' -ErrorAction SilentlyContinue)
$legacyInstall = Test-Path $legacyKey
$firstInstall = -not (Test-Path $UninstallKey) -and -not $legacyInstall
if ($legacyInstall -or $legacyRun -or (Test-Path $legacyDir)) {
    Write-Step 'Removendo a instalação antiga (Dynamic Island)'
    if ($legacyRun) { Remove-ItemProperty -Path $RunKey -Name 'DynamicIsland' }
    if (Test-Path $legacyLink) { Remove-Item $legacyLink -Force }
    if ($legacyInstall) { Remove-Item $legacyKey -Recurse -Force }
    if (Test-Path $legacyDir) { Remove-Item $legacyDir -Recurse -Force -ErrorAction SilentlyContinue }
}

# Os dados mudam de %APPDATA%\dynamic-island para %APPDATA%\Lintel quando o Lintel abre:
# antes, uma cópia de segurança.
$legacyData = Join-Path $env:APPDATA 'dynamic-island'
if ((Test-Path $legacyData) -and -not (Test-Path (Join-Path $env:APPDATA 'Lintel'))) {
    $backup = Join-Path $env:APPDATA ('dynamic-island-backup-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
    Write-Step "Copiando os dados antigos para $backup"
    Copy-Item -LiteralPath $legacyData -Destination $backup -Recurse
}

# --- Menu Iniciar, Aplicativos instalados, Iniciar com o Windows -------------------------------

Write-Step 'Registrando no Windows'
$shell = New-Object -ComObject WScript.Shell
$link = $shell.CreateShortcut($Shortcut)
$link.TargetPath = $exe
$link.WorkingDirectory = $InstallDir
$link.IconLocation = "$exe,0"
$link.Description = $AppName
$link.Save()

$size = [int]((Get-ChildItem $InstallDir -File | Measure-Object Length -Sum).Sum / 1KB)
New-Item -Path $UninstallKey -Force | Out-Null
$values = @{
    DisplayName     = $AppName
    DisplayVersion  = $version
    Publisher       = $AppName
    InstallLocation = $InstallDir
    DisplayIcon     = "$exe,0"
    UninstallString = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$InstallDir\uninstall.ps1`""
}
foreach ($name in $values.Keys) {
    New-ItemProperty -Path $UninstallKey -Name $name -Value $values[$name] -PropertyType String -Force | Out-Null
}
foreach ($name in 'NoModify', 'NoRepair') {
    New-ItemProperty -Path $UninstallKey -Name $name -Value 1 -PropertyType DWord -Force | Out-Null
}
New-ItemProperty -Path $UninstallKey -Name EstimatedSize -Value $size -PropertyType DWord -Force | Out-Null

# Na primeira instalação liga; depois, só corrige o caminho se estiver ligado (não religa o que
# você desligou). O valor é o mesmo que a ilha grava, para a opção aparecer marcada.
$run = (Get-ItemProperty -Path $RunKey -Name $AppId -ErrorAction SilentlyContinue)
if ($firstInstall -or $run -or $legacyRun) {
    New-ItemProperty -Path $RunKey -Name $AppId -Value "`"$exe`"" -PropertyType String -Force | Out-Null
}

# --- Abrir e ajustar os hooks do Claude Code ---------------------------------------------------

if (-not $NoStart) {
    Write-Step 'Abrindo a ilha'
    Start-Process -FilePath $exe -WorkingDirectory $InstallDir

    $hooks = (Test-Path $ClaudeSettings) -and ((Get-Content $ClaudeSettings -Raw) -match [regex]::Escape($HookMark))
    $target = ($exe -replace '\\', '/')
    if ($hooks -and -not ((Get-Content $ClaudeSettings -Raw).Contains($target))) {
        Write-Step 'Apontando os hooks do Claude Code para a ilha instalada'
        $claudeExe = Join-Path $InstallDir 'island-claude.exe'
        $deadline = (Get-Date).AddSeconds(20)
        while ((Get-Date) -lt $deadline -and
            -not (Get-Process -Name 'island-claude' -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $claudeExe })) {
            Start-Sleep -Milliseconds 300
        }
        Start-Sleep -Seconds 2
        & $exe --action=claude:install | Out-Null
        $deadline = (Get-Date).AddSeconds(10)
        while ((Get-Date) -lt $deadline -and -not (Get-Content $ClaudeSettings -Raw).Contains($target)) {
            Start-Sleep -Milliseconds 300
        }
        if ((Get-Content $ClaudeSettings -Raw).Contains($target)) {
            Write-Host '    hooks atualizados (Windows e distros do WSL com ~/.claude)'
        } else {
            Write-Warning 'Não consegui confirmar os hooks: use Configurações › Plugins › Claude Code › Instalar.'
        }
    }
}

Write-Host ''
$verb = if ($firstInstall) { 'instalado' } else { 'atualizado' }
Write-Host "$AppName $version $verb em $InstallDir" -ForegroundColor Green
