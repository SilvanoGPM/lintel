; Instalador do Lintel (Inno Setup 6). Gerado por scripts\package.ps1:
;   ISCC.exe /DAppVersion=0.1.0 /DBinDir=<pasta com os .exe> /DOutputDir=<saída> installer\lintel.iss
; Instala só para o usuário (sem administrador) em %LOCALAPPDATA%\Programs\Lintel.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef BinDir
  #define BinDir "..\target\release"
#endif
#ifndef OutputDir
  #define OutputDir "..\dist"
#endif

[Setup]
; O mesmo id que o scripts\install.ps1 usa: as duas formas de instalar se reconhecem.
AppId=Lintel
AppName=Lintel
AppVersion={#AppVersion}
AppVerName=Lintel {#AppVersion}
AppPublisher=Lintel
AppPublisherURL=https://github.com/SilvanoGPM/lintel
AppSupportURL=https://github.com/SilvanoGPM/lintel/issues
AppUpdatesURL=https://github.com/SilvanoGPM/lintel/releases
DefaultDirName={localappdata}\Programs\Lintel
DisableDirPage=yes
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename=Lintel-Setup-{#AppVersion}
SetupIconFile=..\assets\lintel.ico
UninstallDisplayIcon={app}\lintel.exe
UninstallDisplayName=Lintel
LicenseFile=..\LICENSE
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "ptbr"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
ptbr.Autostart=Iniciar o Lintel com o Windows
en.Autostart=Start Lintel with Windows
ptbr.Open=Abrir o Lintel
en.Open=Open Lintel

[Tasks]
; Numa atualização a opção não aparece: vale o que estiver nas configurações do Lintel.
Name: "autostart"; Description: "{cm:Autostart}"; Check: not IsUpgrade
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#BinDir}\lintel.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\island-*.exe"; DestDir: "{app}"; Flags: ignoreversion

[InstallDelete]
; Plugins que saíram do pacote.
Type: files; Name: "{app}\island-*.exe"

[Icons]
Name: "{autoprograms}\Lintel"; Filename: "{app}\lintel.exe"; WorkingDir: "{app}"
Name: "{autodesktop}\Lintel"; Filename: "{app}\lintel.exe"; WorkingDir: "{app}"; Tasks: desktopicon

[Registry]
; O mesmo valor que a opção "Iniciar com o Windows" do Lintel grava.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Lintel"; ValueData: """{app}\lintel.exe"""; Tasks: autostart; Flags: uninsdeletevalue

[Run]
Filename: "{app}\lintel.exe"; Description: "{cm:Open}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Tira os hooks do Claude Code que apontam para este Lintel (Windows e WSL).
Filename: "{app}\island-claude.exe"; Parameters: "--uninstall-hooks"; Flags: runhidden waituntilterminated; RunOnceId: "ClaudeHooks"

[UninstallDelete]
Type: files; Name: "{app}\uninstall.ps1"

[Code]
const
  AppMutex = 'Local\DynamicIsland-default';

{ Fecha o Lintel como o "Sair" da bandeja (salva e encerra os plugins) e espera ele sair. }
procedure QuitLintel();
var
  Exe: String;
  Code, I: Integer;
begin
  Exe := ExpandConstant('{app}\lintel.exe');
  if FileExists(Exe) and CheckForMutexes(AppMutex) then
  begin
    Exec(Exe, '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
    I := 0;
    while CheckForMutexes(AppMutex) and (I < 75) do
    begin
      Sleep(200);
      I := I + 1;
    end;
    { Os plugins fecham junto com o Lintel (Job Object). }
    Sleep(500);
  end;
end;

{ Já instalado (por este instalador ou pelo scripts\install.ps1, que usa o mesmo registro). }
function IsUpgrade(): Boolean;
begin
  Result := RegKeyExists(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Uninstall\Lintel_is1');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  QuitLintel();
  Result := '';
end;

function InitializeUninstall(): Boolean;
begin
  QuitLintel();
  Result := True;
end;
