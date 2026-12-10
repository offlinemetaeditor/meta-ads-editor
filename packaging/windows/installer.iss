; Windows installer for the editor (Inno Setup 6). Built by package.ps1:
;   ISCC /DAppVersion=1.0.0 packaging\windows\installer.iss
; Installs mae-gui.exe and mae.exe, a Start menu entry, an optional desktop icon and,
; optionally, puts mae.exe on the PATH. Your accounts and settings live in
; %LOCALAPPDATA%\meta-ads-editor and are never touched by the installer or the uninstaller.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#define AppName "Meta Ads Offline Editor"

[Setup]
AppId={{6F1D2B7A-4C3E-4B8F-9E21-0A5D7C3B9E44}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=Offline Meta Editor
AppPublisherURL=https://offlinemetaeditor.github.io/
AppSupportURL=https://offlinemetaeditor.github.io/
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
; Everyone or only me: the person installing chooses (only me needs no administrator).
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
SetupIconFile=..\..\assets\mae.ico
UninstallDisplayIcon={app}\mae-gui.exe
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
ChangesEnvironment=yes
CloseApplications=yes
OutputDir=..\..\dist
OutputBaseFilename=meta-ads-editor-{#AppVersion}-windows-x86_64-setup
LicenseFile=..\..\LICENSE

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "addtopath"; Description: "Add the command line (mae) to the PATH"; GroupDescription: "Command line:"; Flags: unchecked

[Files]
Source: "..\..\target\release\mae-gui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\release\mae.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\mae-gui.exe"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\mae-gui.exe"; Tasks: desktopicon

[Registry]
Root: HKA; Subkey: "{code:EnvKey}"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Tasks: addtopath; Check: NotOnPath(ExpandConstant('{app}'))

[Run]
Filename: "{app}\mae-gui.exe"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

[Code]
function EnvKey(Param: String): String;
begin
  if IsAdminInstallMode then
    Result := 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment'
  else
    Result := 'Environment';
end;

function EnvRoot: Integer;
begin
  if IsAdminInstallMode then
    Result := HKEY_LOCAL_MACHINE
  else
    Result := HKEY_CURRENT_USER;
end;

function NotOnPath(Dir: String): Boolean;
var
  Path: String;
begin
  if not RegQueryStringValue(EnvRoot, EnvKey(''), 'Path', Path) then
    Path := '';
  Result := Pos(';' + Uppercase(Dir) + ';', ';' + Uppercase(Path) + ';') = 0;
end;

// The uninstaller takes the program's folder back out of the PATH.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Path, Dir: String;
  P: Integer;
begin
  if CurUninstallStep <> usPostUninstall then
    Exit;
  if not RegQueryStringValue(EnvRoot, EnvKey(''), 'Path', Path) then
    Exit;
  Dir := ExpandConstant('{app}');
  P := Pos(';' + Uppercase(Dir), Uppercase(Path));
  if P > 0 then
  begin
    Delete(Path, P, Length(Dir) + 1);
    RegWriteExpandStringValue(EnvRoot, EnvKey(''), 'Path', Path);
  end;
end;
