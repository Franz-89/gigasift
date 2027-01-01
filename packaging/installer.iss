; The installer of Gigasift. packaging/build.ps1 builds it and gives Version, Numbers and Stage.

#define Name "Gigasift"
#define Page "https://github.com/Franz-89/gigasift"

[Setup]
AppId={{46CEE850-7B11-4E3A-AA7D-FE16319C65C1}
AppName={#Name}
AppVersion={#Version}
AppVerName={#Name} {#Version}
AppPublisher=Franz-89
AppPublisherURL={#Page}
AppSupportURL={#Page}/issues
AppUpdatesURL={#Page}/releases
VersionInfoVersion={#Numbers}
OutputBaseFilename={#Name}-{#Version}-setup
; The program restarts itself as administrator: it must be where no other program can replace it.
PrivilegesRequired=admin
DefaultDirName={autopf}\{#Name}
DisableDirPage=yes
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible or arm64
ArchitecturesInstallIn64BitMode=x64compatible or arm64
MinVersion=10.0
; Both programs hold it. Nothing closes them by force: they may be removing files.
AppMutex=Global\Gigasift.Running
CloseApplications=no
ChangesEnvironment=yes
SetupIconFile=..\assets\gigasift.ico
UninstallDisplayIcon={app}\gigasift-ui.exe
WizardStyle=modern
ShowLanguageDialog=no
Compression=lzma2/max
SolidCompression=yes

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "it"; MessagesFile: "compiler:Languages\Italian.isl"

[CustomMessages]
en.PathTask=Use Gigasift from the terminal too, with the command "gigasift"
it.PathTask=Usa Gigasift anche dal terminale con il comando "gigasift"
en.DesktopTask=Create a desktop shortcut
it.DesktopTask=Crea un collegamento sul desktop
en.RemoveData=Do you also want to remove the saved scans and the settings?%n%nThe log that says what was removed from your disks stays in:%n%1
it.RemoveData=Vuoi rimuovere anche le scansioni salvate e le impostazioni?%n%nIl registro che indica cosa è stato rimosso dai dischi rimane in:%n%1

[Tasks]
Name: "path"; Description: "{cm:PathTask}"
Name: "desktop"; Description: "{cm:DesktopTask}"; Flags: unchecked

[Files]
Source: "{#Stage}\x64\*.exe"; DestDir: "{app}"; Flags: ignoreversion; Check: not IsArm64
Source: "{#Stage}\arm64\*.exe"; DestDir: "{app}"; Flags: ignoreversion; Check: IsArm64
Source: "{#Stage}\common\*"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#Name}"; Filename: "{app}\gigasift-ui.exe"
Name: "{autodesktop}\{#Name}"; Filename: "{app}\gigasift-ui.exe"; Tasks: desktop

[Run]
Filename: "{app}\gigasift-ui.exe"; Description: "{cm:LaunchProgram,{#Name}}"; Flags: nowait postinstall skipifsilent

[Code]
const
  EnvironmentKey = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';
  ReparsePoint = $400;

function GetFileAttributes(Name: String): DWORD;
  external 'GetFileAttributesW@kernel32.dll stdcall';

{ The same list without this folder. The other entries keep every character. }
function Without(const List, Folder: String): String;
var
  Rest, Entry: String;
  Place: Integer;
  Last, First: Boolean;
begin
  Result := '';
  Rest := List;
  First := True;
  repeat
    Place := Pos(';', Rest);
    Last := Place = 0;
    if Last then
      Entry := Rest
    else
    begin
      Entry := Copy(Rest, 1, Place - 1);
      Delete(Rest, 1, Place);
    end;
    if CompareText(RemoveBackslashUnlessRoot(Entry), Folder) <> 0 then
    begin
      if not First then
        Result := Result + ';';
      Result := Result + Entry;
      First := False;
    end;
  until Last;
end;

procedure SetPath(const Wanted: Boolean);
var
  Old, New, Folder: String;
begin
  Folder := ExpandConstant('{app}');
  if not RegQueryStringValue(HKLM, EnvironmentKey, 'Path', Old) then
  begin
    { One that cannot be read is left alone. }
    Log('PATH was not read.');
    Exit;
  end;
  New := Without(Old, Folder);
  if Wanted then
  begin
    if (New <> '') and (New[Length(New)] <> ';') then
      New := New + ';';
    New := New + Folder;
  end;
  if (New <> Old) and not RegWriteExpandStringValue(HKLM, EnvironmentKey, 'Path', New) then
    Log('PATH was not written.');
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    SetPath(WizardIsTaskSelected('path'));
end;

function HasParameter(const Name: String): Boolean;
var
  Index: Integer;
begin
  Result := False;
  for Index := 1 to ParamCount do
    if CompareText(ParamStr(Index), Name) = 0 then
      Result := True;
end;

{ Of this user only. What is in the journal says what was removed: it always stays. }
procedure RemoveData;
var
  Data: String;
  Wanted: Boolean;
begin
  Data := ExpandConstant('{localappdata}\{#Name}');
  { A link would lead the removal elsewhere. }
  if not DirExists(Data) or (GetFileAttributes(Data) and ReparsePoint <> 0) then
    Exit;
  Wanted := HasParameter('/REMOVEDATA');
  if not Wanted and not UninstallSilent then
    Wanted := MsgBox(FmtMessage(CustomMessage('RemoveData'), [Data + '\journal']),
      mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES;
  if Wanted then
  begin
    DelTree(Data + '\scans', True, True, True);
    DelTree(Data + '\fingerprints', True, True, True);
    DelTree(Data + '\settings', True, True, True);
    { Only if it is empty. }
    RemoveDir(Data);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    SetPath(False);
  if CurUninstallStep = usPostUninstall then
    RemoveData;
end;
