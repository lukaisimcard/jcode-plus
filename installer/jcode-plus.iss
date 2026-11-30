; jcode+ Windows installer (Inno Setup 6). Built by scripts\package.ps1:
;   iscc /DAppVersion=0.1.0 /DSourceDir=dist\jcode-plus /DOutputDir=dist installer\jcode-plus.iss
; Installs per user by default (no admin prompt); "Install for all users" is offered.
; Installed copies keep settings in %APPDATA%\jcode+ (only the portable zip uses .jcode-plus\).

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\dist\jcode-plus"
#endif
#ifndef OutputDir
  #define OutputDir "..\dist"
#endif

[Setup]
AppId={{6F1D3C2A-8B4E-4F3A-9C1D-2E7A5B9C0D41}
AppName=jcode+
AppVersion={#AppVersion}
AppVerName=jcode+ {#AppVersion}
AppPublisher=jcode+ contributors
AppPublisherURL=https://github.com/lukaisimcard/jcode-plus
AppSupportURL=https://github.com/lukaisimcard/jcode-plus/issues
AppUpdatesURL=https://github.com/lukaisimcard/jcode-plus/releases
DefaultDirName={autopf}\jcode+
DefaultGroupName=jcode+
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputDir={#OutputDir}
OutputBaseFilename=jcode-plus-{#AppVersion}-setup-x64
SetupIconFile=..\alacritty\windows\jcode-plus.ico
UninstallDisplayIcon={app}\jcode-plus.exe
UninstallDisplayName=jcode+
LicenseFile=..\LICENSE-APACHE
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Shortcuts:"
Name: "addtopath"; Description: "Add jcode-plus to &PATH"; GroupDescription: "Other:"; Flags: unchecked

[Files]
Source: "{#SourceDir}\jcode-plus.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\conpty.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\OpenConsole.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion isreadme
Source: "{#SourceDir}\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\CONPTY-NOTICE.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\jcode+"; Filename: "{app}\jcode-plus.exe"
Name: "{autodesktop}\jcode+"; Filename: "{app}\jcode-plus.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Check: NeedsAddPath(ExpandConstant('{app}')); Tasks: addtopath; Flags: preservestringtype

[Run]
Filename: "{app}\jcode-plus.exe"; Description: "Launch jcode+"; Flags: nowait postinstall skipifsilent

[Code]
function NeedsAddPath(Dir: string): Boolean;
var
  Paths: string;
begin
  if not RegQueryStringValue(HKCU, 'Environment', 'Path', Paths) then
  begin
    Result := True;
    exit;
  end;
  Result := Pos(';' + Uppercase(Dir) + ';', ';' + Uppercase(Paths) + ';') = 0;
end;

function JcodeOnPath(): Boolean;
var
  ResultCode: Integer;
begin
  Result := Exec(ExpandConstant('{cmd}'), '/C where jcode >nul 2>nul', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) and (ResultCode = 0);
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if (CurPageID = wpFinished) and not WizardSilent() and not JcodeOnPath() then
    MsgBox('jcode+ runs the jcode coding agent in every pane, and jcode was not found on your PATH.' + #13#10#13#10 +
      'Install it from https://github.com/1jehuang/jcode before launching jcode+ (or put jcode.exe next to jcode-plus.exe).',
      mbInformation, MB_OK);
end;
