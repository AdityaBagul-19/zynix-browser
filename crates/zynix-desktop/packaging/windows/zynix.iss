; Inno Setup script for Zynix Browser Windows installer
; Build with: "C:\Program Files (x86)\Inno Setup 6\ISCC.exe" zynix.iss

[Setup]
; Basic installer information
AppName=Zynix Browser
AppVersion=1.0
AppPublisher=AdityaBagul-19
AppCopyright=Copyright © 2026 AdityaBagul-19
DefaultDirName={pf}\Zynix Browser
DefaultGroupName=Zynix Browser
Uninstallable=yes
SolidCompression=best
PrivilegeEstimation=low

; --- File sections ---
[Files]
; Core binary
Source: "target\release\zynix.exe"; DestDir: "{app}"; Flags: ignorearchives
; WebView2 loader DLL (required by zynix.exe at runtime)
Source: "target\release\WebView2Loader.dll"; DestDir: "{app}"; Flags: ignorearchives
; Assets
Source: "assets\*.ico"; DestDir: "{app}"; Flags: ignorearchives
Source: "assets\*.png"; DestDir: "{app}"; Flags: ignorearchives
Source: "assets\*.svg"; DestDir: "{app}"; Flags: ignorearchives
Source: "LICENSE"; DestDir: "{app}"; Flags: ignorearchives
Source: "PRIVACY.md"; DestDir: "{app}"; Flags: ignorearchives
Source: "THIRD_PARTY.md"; DestDir: "{app}"; Flags: ignorearchives
Source: "README.md"; DestDir: "{app}"; Flags: ignorearchives
Source: "RELEASE_CHECKLIST.md"; DestDir: "{app}"; Flags: ignorearchives
Source: "ARCHITECTURE.md"; DestDir: "{app}"; Flags: ignorearchives
Source: "BUILD.md"; DestDir: "{app}"; Flags: ignorearchives
Source: "CONTRIBUTING.md"; DestDir: "{app}"; Flags: ignorearchives
; User data folder (optional, never writes to %LOCALAPPDATA% when portable flag is set)
Source: "portable"; DestDir: "{app}"; Flags: ignorearchives subdir; the "portable" file marker

; --- Icons ---
[Icons]
Name: "{group}\Zynix Browser"; Filename: "{app}zynix.exe"
Name: "{group}\Zynix Browser (Portable)"; Filename: "{app}zynix.exe"; Flags: bold

; --- Custom messages ---
[Messages]
WelcomeDescription=Welcome to the Zynix Browser installer!
ReadyDescription=Zynix Browser has been successfully installed!

; --- Sections ---
[Icons] Section

; --- Portable mode handling ---
[Code]
function InitializeSetup(): Boolean;
var
  portableroot: string;
begin
  ; Check if the portable marker file exists next to the executable
  portableroot := ExpandConstant('{app}');
  if not FileExists(ExpandConstant('{app}') + 'portable') then
  begin
    ; Install user data folder under %LOCALAPPDATA%
    {#appdata}\Zynix Browser
    {#localappdata}\Zynix Browser
  end;
  Result := True;
end;

function GetUserDataDir: string;
var
  appdata: string;
begin
  appdata := GetEnv('LOCALAPPDATA');
  if (appdata <> '') and not FileExists(ExpandConstant('{app}') + 'portable') then
    begin
      Result := appdata + '\Zynix Browser';
      exit;
    end;
  ; Portable mode: use app-local folder
  Result := ExpandConstant('{app}') + 'Profile';
end;

procedure CurStepChanged(CurStep: Integer);
begin
  if CurStep = ssNext then
    begin
      ; User clicked Next - we'll handle the data dir in CurPageChanged
    end;
end;

function CurPageChanged(CurPage: Integer): Boolean;
begin
  Result := True;
  if CurPage = wpWelcome then
    begin
      ; Just proceed
    end
  else if CurPage = wpReady then
    begin
      ; Final setup - the data directory is already set in InitializeSetup
    end;
end;