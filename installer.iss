; Inno Setup Script for FileMover
; Automatically creates installer with uninstaller for Windows
;
; The identity defines can be overridden on the ISCC command line with /D.
; scripts\installer-test.ps1 uses this to install a throwaway copy next to a
; real installation without touching it.

#define SourceExe "target\release\FileMover.exe"

#ifndef MyAppName
  #define MyAppName "FileMover"
#endif
#ifndef MyAppExeName
  #define MyAppExeName "FileMover.exe"
#endif
#ifndef MyAppId
  #define MyAppId "{{D8F9C7B3-4A2E-4F8D-9B7C-6E5A8F1D2C3B}"
#endif
#ifndef MyPrivileges
  #define MyPrivileges "admin"
#endif
#define MyAppVersion GetStringFileInfo(SourceExe, "ProductVersion")
#define MyAppPublisher "FileMover"
#define MyAppURL "https://github.com/1110101/FileMover"

[Setup]
; App information
AppId={#MyAppId}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}
AppUpdatesURL={#MyAppURL}
; Installation directories
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
; Output settings
OutputDir=installer_output
OutputBaseFilename={#MyAppName}-{#MyAppVersion}-Setup
; Compression
Compression=lzma
SolidCompression=yes
; Windows version requirements
MinVersion=10.0
ArchitecturesAllowed=x64compatible
; Privileges
PrivilegesRequired={#MyPrivileges}
UsePreviousAppDir=yes
UsePreviousGroup=yes
UsePreviousTasks=yes
UsePreviousLanguage=yes
CloseApplications=yes
UsedUserAreasWarning=no
; Uninstall settings
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
; Visual settings
WizardStyle=modern
SetupIconFile=assets\filemover.ico

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "german"; MessagesFile: "compiler:Languages\German.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "autostart"; Description: "Start {#MyAppName} automatically with Windows"; GroupDescription: "Startup Options:"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "{#MyAppExeName}"; Flags: ignoreversion
Source: "README.md"; DestDir: "{app}"; Flags: ignoreversion isreadme
Source: "LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{group}\{cm:UninstallProgram,{#MyAppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[Registry]
; Autostart registry entry (only if user selected the task)
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "{#MyAppName}"; ValueData: """{app}\{#MyAppExeName}"""; Flags: uninsdeletevalue; Tasks: autostart

[Code]
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  // Terminate any running instances before installation to prevent locked files
  Exec('taskkill', '/F /IM {#MyAppExeName} /T', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := '';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ResultCode: Integer;
begin
  if CurUninstallStep = usUninstall then
  begin
    // Kill any running instances
    Exec('taskkill', '/F /IM {#MyAppExeName} /T', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);

    // The autostart button of the application writes this value without the installer knowing
    RegDeleteValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', '{#MyAppName}');

    // Clean up registry configuration (ask user first).
    // A silent uninstall keeps the configuration, because nobody can answer the question.
    if SuppressibleMsgBox('Do you want to remove all FileMover configuration data (rules, settings)?', mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES then
    begin
      RegDeleteKeyIncludingSubkeys(HKEY_CURRENT_USER, 'Software\FileMover');
    end;
  end;
end;
