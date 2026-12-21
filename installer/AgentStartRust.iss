; Inno Setup script - Agent Start, the Rust build (per-user install, no admin/UAC prompt). build_rust.bat compiles it.
; The same product as AgentStart.iss (the Python build, built by build.bat): same AppId, folder, Start menu entry,
; installer name, agentstart:// protocol and "Start with Windows" value; %APPDATA%\AgentStart (config.json,
; state.json, usage.json, logs) is never touched. So it installs over the Python version, and the in-app updater of
; either version can install it. AppVersion comes from version.iss (xtask sync-version, from agent-start\Cargo.toml).
#include "version.iss"
#define AppName "Agent Start"
; The Rust exe is installed under the Python exe's name: the "Start with Windows" command the app wrote
; ("<app>\AgentStart.exe" --tray), pinned shortcuts and the protocol keep pointing at a file that exists.
#define AppExe "AgentStart.exe"
#define AppIcon "app.ico"

[Setup]
AppId={{6E1B3C2A-4F7D-4C1E-9B8A-2D5F7A9C1E40}
AppName={#AppName}
AppVersion={#AppVersion}
VersionInfoVersion={#AppVersion}
AppPublisher=warrenjbg
DefaultDirName={localappdata}\Programs\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
UsePreviousAppDir=no
UsePreviousGroup=no
; Must stay per-user (and without PrivilegesRequiredOverridesAllowed), as in AgentStart.iss: the in-app update
; starts this installer from %LOCALAPPDATA%\AgentStart\updates, and Inno's setup.tmp reopens it by path afterwards.
PrivilegesRequired=lowest
; dist\rust, so a Rust build never overwrites the Python build's installer of the same version in dist. The name is
; the one the updater and tools\sign_release.py require.
OutputDir=..\dist\rust
OutputBaseFilename=AgentStart-Setup-{#AppVersion}
SetupIconFile=..\assets\app.ico
UninstallDisplayIcon={app}\{#AppIcon}
UninstallDisplayName={#AppName}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Over the Python version: its window answers WM_CLOSE with a 'Stop Strata?' prompt, so Setup does not close it; it
; waits on the Python app's mutex (the user closes it). Nothing is stopped by name.
AppMutex=AgentStart.Singleton,HermesController.Singleton
CloseApplications=no

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Shortcuts:"; Flags: unchecked

[Files]
Source: "..\dist\AgentStartRust\agent-start.exe"; DestDir: "{app}"; DestName: "{#AppExe}"; Flags: ignoreversion
Source: "..\dist\AgentStartRust\{#AppIcon}"; DestDir: "{app}"; Flags: ignoreversion

[InstallDelete]
; Over the Python version (same folder): its exe is replaced by [Files]; the PyInstaller one-folder build's private
; _internal\ folder (its code, DLLs and bundled data files; settings and logs were in %APPDATA%) goes, as nothing
; uses it any more, and only when it is that folder (PyInstaller's base_library.zip in it). Nothing else in {app}
; is removed.
Type: filesandordirs; Name: "{app}\_internal"; Check: IsPythonBuildFolder
; The old "Hermes Controller" install (same AppId, v1.0-1.4.x), as in AgentStart.iss: only what its installer put
; there, the folders only when that leaves them empty.
Type: files; Name: "{localappdata}\Programs\Hermes Controller\HermesController.exe"
Type: filesandordirs; Name: "{localappdata}\Programs\Hermes Controller\_internal"
Type: files; Name: "{localappdata}\Programs\Hermes Controller\unins???.exe"
Type: files; Name: "{localappdata}\Programs\Hermes Controller\unins???.dat"
Type: dirifempty; Name: "{localappdata}\Programs\Hermes Controller"
Type: files; Name: "{userprograms}\Hermes Controller\Hermes Controller.lnk"
Type: files; Name: "{userprograms}\Hermes Controller\Uninstall Hermes Controller.lnk"
Type: dirifempty; Name: "{userprograms}\Hermes Controller"
Type: files; Name: "{autodesktop}\Hermes Controller.lnk"

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"; IconFilename: "{app}\{#AppIcon}"; AppUserModelID: "warrenjbg.AgentStart"
Name: "{group}\Uninstall {#AppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; IconFilename: "{app}\{#AppIcon}"; Tasks: desktopicon; AppUserModelID: "warrenjbg.AgentStart"

[Registry]
; agentstart://, as the Python build registers it (per-user, removed on uninstall). The Rust app takes its toast
; buttons itself; the protocol stays for what the Python app's toasts still point at.
Root: HKCU; Subkey: "Software\Classes\agentstart"; ValueType: string; ValueName: ""; ValueData: "URL:Agent Start"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\agentstart"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\agentstart\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\{#AppIcon}"
Root: HKCU; Subkey: "Software\Classes\agentstart\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExe}"" ""%1"""

[Run]
; The app is opened by Explorer, never by Setup itself. Setup runs under Windows' RedirectionGuard (on by default in
; Inno Setup), every process it starts inherits that, and so does every engine the app starts later: a junction made
; without admin rights cannot be followed, uv's Python is reached through one, and Basalt stopped with "uv trampoline
; failed to spawn Python child process". The guard stays on for Setup.
; Inno's help says child processes do not inherit it; measured with Inno 6.7.3, they do. RedirectionGuard=no is not
; enough: an app that already has the guard passes it to the Setup it starts for an in-app update.
; In-app update (the updater passes /RELAUNCH=1): start the new version when the silent install ends.
Filename: "{win}\explorer.exe"; Parameters: """{app}\{#AppExe}"""; Flags: nowait; Check: ShouldRelaunch
Filename: "{win}\explorer.exe"; Parameters: """{app}\{#AppExe}"""; Description: "Launch {#AppName}"; Flags: nowait postinstall skipifsilent

; Settings, usage history and logs live in %APPDATA%\AgentStart and are kept on install, upgrade and uninstall.

[Code]
function ShouldRelaunch: Boolean;
begin
  Result := ExpandConstant('{param:RELAUNCH|0}') = '1';
end;

{ The Python build's private folder: _internal next to the exe, holding PyInstaller's base_library.zip. }
function IsPythonBuildFolder: Boolean;
begin
  Result := FileExists(ExpandConstant('{app}\_internal\base_library.zip'));
end;

{ In-app update: the app starts this installer with /WAITPID=<its pid> and exits. Wait here, before any file is
  touched, for that process to be gone. If it is still running after 30 s, stop cleanly with an error (logged via
  /LOG) instead of overwriting files in use. Same as AgentStart.iss. }
const
  SYNCHRONIZE = $00100000;
  WAIT_TIMEOUT = $00000102;

function OpenProcess(dwDesiredAccess: Cardinal; bInheritHandle: Boolean; dwProcessId: Cardinal): THandle;
  external 'OpenProcess@kernel32.dll stdcall';
function WaitForSingleObject(hHandle: THandle; dwMilliseconds: Cardinal): Cardinal;
  external 'WaitForSingleObject@kernel32.dll stdcall';
function CloseHandle(hObject: THandle): Boolean;
  external 'CloseHandle@kernel32.dll stdcall';

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Pid: Cardinal;
  H: THandle;
begin
  Result := '';
  Pid := StrToIntDef(ExpandConstant('{param:WAITPID|0}'), 0);
  if Pid = 0 then
    Exit;
  H := OpenProcess(SYNCHRONIZE, False, Pid);
  if H = 0 then
    Exit;                                   { already gone }
  try
    if WaitForSingleObject(H, 30000) = WAIT_TIMEOUT then
      Result := 'Agent Start did not close within 30 seconds. Close it and run the update again.';
  finally
    CloseHandle(H);
  end;
end;

{ Uninstall: remove "Start with Windows" (written by the app, not by Setup, so Setup does not know about it). }
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
  begin
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'Agent Start');
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run', 'Agent Start');
  end;
end;
