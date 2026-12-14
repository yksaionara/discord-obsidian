; Discord-Setup.exe: installs the app (rustcord.exe, built for Windows) as
; "Discord Obsidian" for the current user, without administrator rights, in
; %LOCALAPPDATA%\Programs\Discord Obsidian.
;
; It is the installer Discord Obsidian always had, with the same AppId, folder
; and program name, so Discord Obsidian's own updater (which runs a newer
; Discord-Setup.exe from yksaionara/discord-obsidian's releases with
; /VERYSILENT) installs this app over it, and this app's updater
; (apps/rustcord/src/updater.rs) updates it the same way: it closes the app,
; installs over it with the choices made the first time, and starts it
; again, with the arguments given as /LAUNCH=.
;
; Build it with packaging/windows/build-installer, or by hand on Windows:
;   "C:\Program Files (x86)\Inno Setup 6\ISCC.exe" /DAppVersion=0.6.10 /DSrc=target\release packaging\windows\Discord-Setup.iss
; The output goes to dist\.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef Src
  #define Src "..\..\target\x86_64-pc-windows-msvc\release"
#endif

[Setup]
; Discord Obsidian's AppId (and Yapfast's before it), so this replaces it.
AppId={{19FF8D53-8D7E-4E66-91BB-E2F5BE307E9A}
AppName=Discord Obsidian
AppVersion={#AppVersion}
AppVerName=Discord Obsidian {#AppVersion}
AppPublisher=Discord Obsidian
AppPublisherURL=https://github.com/yksaionara/discord-obsidian
AppUpdatesURL=https://github.com/yksaionara/discord-obsidian/releases
VersionInfoVersion={#AppVersion}
VersionInfoProductName=Discord Obsidian
VersionInfoDescription=Discord Obsidian Setup
PrivilegesRequired=lowest
DefaultDirName={autopf}\Discord Obsidian
UsePreviousAppDir=no
DisableProgramGroupPage=yes
DisableDirPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir=..\..\dist
OutputBaseFilename=Discord-Setup
SetupIconFile=discord.ico
UninstallDisplayIcon={app}\Discord Obsidian.exe
UninstallDisplayName=Discord Obsidian
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
; Closes the running app (Discord Obsidian before this one, or this one
; updating itself) so its program can be replaced.
CloseApplications=force
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Desktop shortcut"; GroupDescription: "{cm:AdditionalIcons}"
Name: "startonsignin"; Description: "Start automatically when Windows starts"; GroupDescription: "Startup:"

[Files]
Source: "{#Src}\rustcord.exe"; DestDir: "{app}"; DestName: "Discord Obsidian.exe"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Discord Obsidian"; Filename: "{app}\Discord Obsidian.exe"
Name: "{autodesktop}\Discord Obsidian"; Filename: "{app}\Discord Obsidian.exe"; Tasks: desktopicon

[InstallDelete]
; The Start menu folder the name before Discord Obsidian used.
Type: filesandordirs; Name: "{autoprograms}\Yapfast"

[Registry]
; Started at sign-in into the notification area, as Discord Obsidian was.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Discord Obsidian"; ValueData: """{app}\Discord Obsidian.exe"" --background"; Tasks: startonsignin
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"; ValueType: none; ValueName: "Discord Obsidian"; Flags: deletevalue dontcreatekey; Tasks: startonsignin
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "Discord Obsidian"; Flags: uninsdeletevalue dontcreatekey
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"; ValueType: none; ValueName: "Discord Obsidian"; Flags: uninsdeletevalue dontcreatekey
; Discord Obsidian's obsidian:// links, which this app doesn't open.
Root: HKCU; Subkey: "Software\Classes\obsidian"; ValueType: none; Flags: deletekey dontcreatekey
; What the name before Discord Obsidian registered.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "Yapfast"; Flags: deletevalue dontcreatekey
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"; ValueType: none; ValueName: "Yapfast"; Flags: deletevalue dontcreatekey
Root: HKCU; Subkey: "Software\Classes\yapfast"; ValueType: none; Flags: deletekey dontcreatekey

[Run]
Filename: "{app}\Discord Obsidian.exe"; Description: "Open Discord Obsidian now"; Flags: nowait postinstall skipifsilent
; A silent update starts the app again, as it was running.
Filename: "{app}\Discord Obsidian.exe"; Parameters: "{param:launch|}"; Flags: nowait; Check: WizardSilent

[Code]
// An install under the name before Discord Obsidian: its folder, removed.
function OldFolder(): String;
begin
  Result := ExpandConstant('{localappdata}\Programs\Yapfast');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  if DirExists(OldFolder()) then
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM yapfast.exe', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and DirExists(OldFolder()) then
    DelTree(OldFolder(), True, True, True);
end;
