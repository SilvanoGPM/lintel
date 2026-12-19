<#
.SYNOPSIS
  Remove o Lintel instalado por install.ps1.

.DESCRIPTION
  Tira os hooks do Claude Code, fecha a ilha, remove o "Iniciar com o Windows", o atalho do
  Menu Iniciar, a entrada de "Aplicativos instalados" e a pasta do programa. As configurações,
  temas e dados dos plugins (%APPDATA%\Lintel) ficam, a não ser com -RemoveData.
#>
param(
    # Apaga também %APPDATA%\Lintel (configurações, temas, plugins instalados e dados).
    [switch]$RemoveData
)

$ErrorActionPreference = 'Stop'

$AppId = 'Lintel'
$AppName = 'Lintel'
# O mesmo registro que o instalador .exe (Inno Setup, AppId=Lintel) usa.
$UninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\${AppId}_is1"
$RunKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$Shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) "$AppName.lnk"
$ClaudeSettings = Join-Path $env:USERPROFILE '.claude\settings.json'

$InstallDir = (Get-ItemProperty -Path $UninstallKey -Name InstallLocation -ErrorAction SilentlyContinue).InstallLocation
if (-not $InstallDir) { $InstallDir = Join-Path $env:LOCALAPPDATA "Programs\$AppId" }
$exe = Join-Path $InstallDir 'lintel.exe'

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

# Só a ilha desta pasta (uma de desenvolvimento rodando de outro lugar fica).
function Get-InstalledHosts {
    @(Get-CimInstance Win32_Process -Filter "Name = 'lintel.exe'" |
        Where-Object { $_.ExecutablePath -eq $exe -and $_.CommandLine -notmatch '--send' })
}

function Wait-Gone([int[]]$ids, [int]$seconds) {
    $deadline = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $deadline) {
        if (-not (Get-Process -Id $ids -ErrorAction SilentlyContinue)) { return $true }
        Start-Sleep -Milliseconds 300
    }
    -not (Get-Process -Id $ids -ErrorAction SilentlyContinue)
}

# --- Hooks do Claude Code ----------------------------------------------------------------------

$claudeExe = Join-Path $InstallDir 'island-claude.exe'
if (Test-Path $claudeExe) {
    Write-Step 'Removendo os hooks do Claude Code'
    & $claudeExe --uninstall-hooks | ForEach-Object { Write-Host "    $_" }
}

# --- Fechar ------------------------------------------------------------------------------------

$hosts = Get-InstalledHosts
if ($hosts) {
    Write-Step 'Fechando a ilha'
    $ids = @($hosts | ForEach-Object { [int]$_.ProcessId })
    $children = @(Get-CimInstance Win32_Process | Where-Object { $ids -contains [int]$_.ParentProcessId } |
        ForEach-Object { [int]$_.ProcessId })
    & $exe --quit | Out-Null
    if (-not (Wait-Gone $ids 15)) {
        foreach ($id in $ids) { [void][IslandWin]::CloseIsland([uint32]$id) }
        if (-not (Wait-Gone $ids 60)) {
            Stop-Process -Id $ids -Force -ErrorAction SilentlyContinue
            [void](Wait-Gone $ids 10)
        }
    }
    if ($children -and -not (Wait-Gone $children 10)) {
        Stop-Process -Id $children -Force -ErrorAction SilentlyContinue
        [void](Wait-Gone $children 5)
    }
}

# --- Registro, atalho e pasta ------------------------------------------------------------------

Write-Step 'Removendo do Windows'
$run = (Get-ItemProperty -Path $RunKey -Name $AppId -ErrorAction SilentlyContinue)
if ($run -and $run.$AppId -like "*$InstallDir*") {
    Remove-ItemProperty -Path $RunKey -Name $AppId
}
if (Test-Path $Shortcut) { Remove-Item $Shortcut -Force }
if (Test-Path $UninstallKey) { Remove-Item $UninstallKey -Recurse -Force }

# Sai da pasta antes de apagá-la (este script pode estar dentro dela; o arquivo não fica preso).
Set-Location $env:TEMP
[Environment]::CurrentDirectory = $env:TEMP
if (Test-Path $InstallDir) {
    try {
        Remove-Item $InstallDir -Recurse -Force
    } catch {
        Write-Warning "Não consegui apagar $InstallDir por completo: $($_.Exception.Message)"
    }
}

if ($RemoveData) {
    $data = Join-Path $env:APPDATA 'Lintel'
    if (Test-Path $data) {
        Write-Step "Apagando $data"
        Remove-Item $data -Recurse -Force
    }
}

Write-Host ''
Write-Host "$AppName removido." -ForegroundColor Green
if (-not $RemoveData) {
    Write-Host "Configurações e temas continuam em $env:APPDATA\Lintel."
}
