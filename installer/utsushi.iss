; Installeur Windows d'Utsushi (lot 4, docs/LOT-4-INSTALLEUR.md, decisions D1 a D7).
; Installation par utilisateur sans droits administrateur ; associations en HKCU seulement,
; jamais d'association par defaut modifiee. Compiler via scripts/build-installer.ps1.

#define AppVersion GetEnv("UTSUSHI_VERSION")
#define ReleaseDir GetEnv("UTSUSHI_RELEASE_DIR")
#define OutDir GetEnv("UTSUSHI_OUT_DIR")
#define LicenseFile GetEnv("UTSUSHI_LICENSE_FILE")
#define ReadmeFile GetEnv("UTSUSHI_README_FILE")
#define LicensesFile GetEnv("UTSUSHI_LICENSES_FILE")

#if AppVersion == ""
  #error UTSUSHI_VERSION manquant : utiliser scripts/build-installer.ps1
#endif
#if ReleaseDir == ""
  #error UTSUSHI_RELEASE_DIR manquant : utiliser scripts/build-installer.ps1
#endif
#if OutDir == ""
  #error UTSUSHI_OUT_DIR manquant : utiliser scripts/build-installer.ps1
#endif
#if LicenseFile == ""
  #error UTSUSHI_LICENSE_FILE manquant : utiliser scripts/build-installer.ps1
#endif
#if ReadmeFile == ""
  #error UTSUSHI_README_FILE manquant : utiliser scripts/build-installer.ps1
#endif
#if LicensesFile == ""
  #error UTSUSHI_LICENSES_FILE manquant : utiliser scripts/build-installer.ps1
#endif

[Setup]
; GUID fixe de l'application (identite de desinstallation, jamais deux entrees).
AppId={{B7F3C2A1-5D4E-4A6B-9C8D-1E2F3A4B5C6D}
AppName=Utsushi
AppVersion={#AppVersion}
AppVerName=Utsushi {#AppVersion}
AppPublisher=Utsushi
AppSupportURL=https://github.com/GabrielFotoPoto/utsushi
DefaultDirName={autopf}\Utsushi
DefaultGroupName=Utsushi
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutDir}
OutputBaseFilename=utsushi-{#AppVersion}-windows-x64-setup
Compression=lzma2
SolidCompression=yes
UninstallDisplayIcon={app}\utsushi.exe
CloseApplications=yes
RestartApplications=no
DisableWelcomePage=no
ShowLanguageDialog=auto

[Languages]
Name: "french"; MessagesFile: "compiler:Languages\French.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Files]
Source: "{#ReleaseDir}\utsushi.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#ReleaseDir}\utsushi-decode.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#ReleaseDir}\utsushi-analyze-child.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#ReleaseDir}\utsushi-audio.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#LicenseFile}"; DestDir: "{app}"; DestName: "LICENSE"; Flags: ignoreversion
Source: "{#ReadmeFile}"; DestDir: "{app}"; DestName: "README-PREVERSION.md"; Flags: ignoreversion
Source: "{#LicensesFile}"; DestDir: "{app}"; DestName: "THIRD-PARTY-LICENSES"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Utsushi"; Filename: "{app}\utsushi.exe"; Comment: "Utsushi"

[Registry]
; ProgIDs par extension lisible (FORMATS playable: true : mp4, mov, mkv, avi).
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mp4"; ValueType: string; ValueName: ""; ValueData: "Video MP4"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mp4\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\utsushi.exe,0"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mp4\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\utsushi.exe"" -- ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mov"; ValueType: string; ValueName: ""; ValueData: "Video MOV"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mov\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\utsushi.exe,0"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mov\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\utsushi.exe"" -- ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mkv"; ValueType: string; ValueName: ""; ValueData: "Video MKV"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mkv\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\utsushi.exe,0"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mkv\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\utsushi.exe"" -- ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.avi"; ValueType: string; ValueName: ""; ValueData: "Video AVI"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.avi\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\utsushi.exe,0"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.avi\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\utsushi.exe"" -- ""%1"""; Flags: uninsdeletekey

; Candidat « Ouvrir avec » additif, sans toucher au defaut ni a UserChoice.
Root: HKCU; Subkey: "Software\Classes\.mp4\OpenWithProgids"; ValueType: string; ValueName: "Utsushi.Media.mp4"; ValueData: ""; Flags: uninsdeletevalue
Root: HKCU; Subkey: "Software\Classes\.mov\OpenWithProgids"; ValueType: string; ValueName: "Utsushi.Media.mov"; ValueData: ""; Flags: uninsdeletevalue
Root: HKCU; Subkey: "Software\Classes\.mkv\OpenWithProgids"; ValueType: string; ValueName: "Utsushi.Media.mkv"; ValueData: ""; Flags: uninsdeletevalue
Root: HKCU; Subkey: "Software\Classes\.avi\OpenWithProgids"; ValueType: string; ValueName: "Utsushi.Media.avi"; ValueData: ""; Flags: uninsdeletevalue

; Capacites pour les applications par defaut (candidat seulement, choix par l'utilisateur).
Root: HKCU; Subkey: "Software\Utsushi\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "Utsushi"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Utsushi\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "Lecteur video Utsushi"
Root: HKCU; Subkey: "Software\Utsushi\Capabilities\FileAssociations"; ValueType: string; ValueName: ".mp4"; ValueData: "Utsushi.Media.mp4"
Root: HKCU; Subkey: "Software\Utsushi\Capabilities\FileAssociations"; ValueType: string; ValueName: ".mov"; ValueData: "Utsushi.Media.mov"
Root: HKCU; Subkey: "Software\Utsushi\Capabilities\FileAssociations"; ValueType: string; ValueName: ".mkv"; ValueData: "Utsushi.Media.mkv"
Root: HKCU; Subkey: "Software\Utsushi\Capabilities\FileAssociations"; ValueType: string; ValueName: ".avi"; ValueData: "Utsushi.Media.avi"
Root: HKCU; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "Utsushi"; ValueData: "Software\Utsushi\Capabilities"; Flags: uninsdeletevalue

[Code]
var
  ContainerChangedMask: Integer;
  ContainerFailure: String;
  HadPreviousInstall: Boolean;

procedure SHChangeNotify(wEventId, uFlags: Longint; dwItem1, dwItem2: Longint);
  external 'SHChangeNotify@shell32.dll stdcall';
function GetFileAttributesW(lpFileName: String): LongInt;
  external 'GetFileAttributesW@kernel32.dll stdcall';
function GetDriveTypeW(lpRootPathName: String): Cardinal;
  external 'GetDriveTypeW@kernel32.dll stdcall';
procedure ExitProcess(uExitCode: Cardinal);
  external 'ExitProcess@kernel32.dll stdcall';
function SetEnvironmentVariable(lpName, lpValue: String): Boolean;
  external 'SetEnvironmentVariableW@kernel32.dll stdcall';

procedure NotifyAssociations;
begin
  SHChangeNotify($08000000, $1000, 0, 0);
end;

function DeliverableName(Index: Integer): String;
begin
  case Index of
    0: Result := 'utsushi.exe';
    1: Result := 'utsushi-decode.exe';
    2: Result := 'utsushi-analyze-child.exe';
    3: Result := 'utsushi-audio.exe';
  else
    Result := '';
  end;
end;

function ValidateInstallLocation(const Dir: String): String;
var
  S, Root, Prefix, Component: String;
  I, J: Integer;
  Attrs: LongInt;
  DriveType: Cardinal;
begin
  Result := '';
  S := Dir;
  while (Length(S) > 3) and (S[Length(S)] = '\') do
    S := Copy(S, 1, Length(S) - 1);
  if (Length(S) < 3) or (S[2] <> ':') or (S[3] <> '\') then begin
    Result := 'Refus : le chemin d''installation doit etre un chemin local absolu.';
    Exit;
  end;
  if (Pos('\\', S) > 0) or (Pos('/', S) > 0) or (Pos(':', Copy(S, 3, Length(S))) > 0) then begin
    Result := 'Refus : chemin d''installation invalide.';
    Exit;
  end;
  Root := Copy(S, 1, 3);
  DriveType := GetDriveTypeW(Root);
  if DriveType <> 3 then begin
    Result := 'Refus : le dossier d''installation doit etre sur un disque local fixe.';
    Exit;
  end;
  Prefix := Root;
  I := 4;
  while I <= Length(S) do begin
    J := I;
    while (J <= Length(S)) and (S[J] <> '\') do
      Inc(J);
    Component := Copy(S, I, J - I);
    if (Component = '') or (Component = '.') or (Component = '..') then begin
      Result := 'Refus : chemin d''installation invalide.';
      Exit;
    end;
    if Prefix[Length(Prefix)] <> '\' then
      Prefix := Prefix + '\';
    Prefix := Prefix + Component;
    Attrs := GetFileAttributesW(Prefix);
    if Attrs <> -1 then begin
      if (Attrs and FILE_ATTRIBUTE_REPARSE_POINT) <> 0 then begin
        Result := 'Refus : le dossier d''installation ou un parent est un point d''analyse (jonction ou lien symbolique).';
        Exit;
      end;
      if (Attrs and FILE_ATTRIBUTE_DIRECTORY) = 0 then begin
        Result := 'Refus : un element du chemin d''installation n''est pas un dossier.';
        Exit;
      end;
    end else begin
      if FileExists(Prefix) then begin
        Result := 'Refus : un element du chemin d''installation n''est pas un dossier.';
        Exit;
      end;
      if not DirExists(Prefix) then
        Break;
      Result := 'Refus : impossible de verifier le chemin d''installation.';
      Exit;
    end;
    I := J + 1;
  end;
end;

function IsRegularFile(const FilePath: String): Boolean;
var
  Attrs: LongInt;
begin
  Attrs := GetFileAttributesW(FilePath);
  Result := (Attrs <> -1) and ((Attrs and FILE_ATTRIBUTE_REPARSE_POINT) = 0)
    and ((Attrs and FILE_ATTRIBUTE_DIRECTORY) = 0);
end;

function RunIcacls(const Params: String; var Code: Integer): Boolean;
var
  Icacls: String;
begin
  Result := False;
  Code := -1;
  Icacls := ExpandConstant('{sys}\icacls.exe');
  if not FileExists(Icacls) then
    Exit;
  if not Exec(Icacls, Params, '', SW_HIDE, ewWaitUntilTerminated, Code) then
    Exit;
  Result := (Code = 0);
end;

function FirstOutputLine(const Lines: TArrayOfString): String;
begin
  if GetArrayLength(Lines) > 0 then
    Result := Lines[0]
  else
    Result := '';
end;

function TryPowerShellCapture(const ExePath, Params: String; var Code: Integer;
  var Output: TExecOutput): Boolean;
begin
  Result := False;
  Code := -1;
  if (ExePath = '') or (not FileExists(ExePath)) then
    Exit;
  try
    Result := ExecAndCaptureOutput(ExePath, Params, '', SW_SHOWNORMAL,
      ewWaitUntilTerminated, Code, Output);
  except
    Log('Utsushi: ExecAndCaptureOutput ' + ExePath + ': ' + GetExceptionMessage);
    Result := False;
  end;
end;

function RunPowerShellCapture(const Params: String; var Code: Integer;
  var Output: TExecOutput): Boolean;
var
  ExePath: String;
begin
  Result := False;
  SetEnvironmentVariable('PSModulePath',
    ExpandConstant('{win}\System32\WindowsPowerShell\v1.0\Modules'));
  ExePath := ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe');
  if TryPowerShellCapture(ExePath, Params, Code, Output) then begin
    Result := True;
    Exit;
  end;
  ExePath := ExpandConstant('{sysnative}\WindowsPowerShell\v1.0\powershell.exe');
  if TryPowerShellCapture(ExePath, Params, Code, Output) then begin
    Result := True;
    Exit;
  end;
  ExePath := ExpandConstant('{win}\System32\WindowsPowerShell\v1.0\powershell.exe');
  if TryPowerShellCapture(ExePath, Params, Code, Output) then begin
    Result := True;
    Exit;
  end;
end;

function CanonicalAclScript: String;
begin
  Result := '$l=Get-Acl -LiteralPath $env:UTSUSHI_SETUP_ACL_FILE; '
    + '$s=$l.GetSecurityDescriptorSddlForm(''Access''); $o=@(); '
    + 'foreach ($m in [regex]::Matches($s,''\(([^()]*)\)'')) { '
    + '$p=$m.Groups[1].Value.Split('';''); if ($p.Count -ge 6) { '
    + '$r=$p[2]; if ($r -match ''^(?i)(0x1200a9|GRGX|GXGR)$'') { $r=''RX'' }; '
    + '$sid=$p[5]; if ($sid -eq ''AC'') { $sid=''S-1-15-2-1'' }; '
    + '$o += ($p[0]+''|''+$p[1]+''|''+$r+''|''+$p[3]+''|''+$p[4]+''|''+$sid) } }; ';
end;

function CaptureContainerAcl(const FilePath, BeforeFile: String; var Code: Integer): Boolean;
var
  Script, Snapshot: String;
  Output: TExecOutput;
  I: Integer;
begin
  Result := False;
  Code := -1;
  SetEnvironmentVariable('UTSUSHI_SETUP_ACL_FILE', FilePath);
  Script := CanonicalAclScript
    + '$o=@($o | Sort-Object); foreach ($x in $o) { Write-Output $x }; exit 0';
  try
    if not RunPowerShellCapture('-NoProfile -NonInteractive -Command "' + Script + '"',
      Code, Output) then
      Exit;
    if Code <> 0 then begin
      Log('Utsushi: lecture ACL avant pose echouee (code ' + IntToStr(Code) + ') '
        + FirstOutputLine(Output.StdErr));
      Exit;
    end;
    Snapshot := '';
    for I := 0 to GetArrayLength(Output.StdOut) - 1 do
      if Output.StdOut[I] <> '' then
        Snapshot := Snapshot + Output.StdOut[I] + #13#10;
    Result := SaveStringToFile(BeforeFile, Snapshot, False);
  finally
    SetEnvironmentVariable('UTSUSHI_SETUP_ACL_FILE', '');
  end;
end;

function VerifyContainerRight(const FilePath, BeforeFile: String; var Code: Integer): Boolean;
var
  Script: String;
  Output: TExecOutput;
begin
  Result := False;
  Code := -1;
  SetEnvironmentVariable('UTSUSHI_SETUP_ACL_FILE', FilePath);
  SetEnvironmentVariable('UTSUSHI_SETUP_ACL_BEFORE', BeforeFile);
  Script := CanonicalAclScript
    + '$b=@(); if (-not (Test-Path -LiteralPath $env:UTSUSHI_SETUP_ACL_BEFORE)) { exit 8 }; '
    + '$b=@(Get-Content -LiteralPath $env:UTSUSHI_SETUP_ACL_BEFORE | Where-Object { $_ -ne '''' }); '
    + '$o=@($o | Sort-Object); $b=@($b | Sort-Object); '
    + 'if ($o.Count -ne $b.Count + 1) { exit 10 }; '
    + '$rem=New-Object System.Collections.ArrayList; '
    + 'foreach ($x in $b) { [void]$rem.Add($x) }; $added=@(); '
    + 'foreach ($x in $o) { $idx=$rem.IndexOf($x); if ($idx -ge 0) { $rem.RemoveAt($idx) } else { $added += $x } }; '
    + 'if ($rem.Count -ne 0) { exit 11 }; '
    + 'if ($added.Count -ne 1) { exit 12 }; '
    + 'if ($added[0] -ne ''A||RX|||S-1-15-2-1'') { exit 13 }; '
    + 'exit 0';
  try
    if not RunPowerShellCapture('-NoProfile -NonInteractive -Command "' + Script + '"',
      Code, Output) then
      Exit;
    if Code <> 0 then begin
      Log('Utsushi: verification ACL apres pose echouee (code ' + IntToStr(Code) + ') '
        + FirstOutputLine(Output.StdErr));
      Exit;
    end;
    Result := True;
  finally
    SetEnvironmentVariable('UTSUSHI_SETUP_ACL_FILE', '');
    SetEnvironmentVariable('UTSUSHI_SETUP_ACL_BEFORE', '');
  end;
end;

function RemoveContainerRight(const FilePath: String; var Code: Integer): Boolean;
begin
  Result := RunIcacls('"' + FilePath + '" /remove "*S-1-15-2-1"', Code);
end;

function RollbackContainerRights: Boolean;
var
  I, Code: Integer;
  FilePath: String;
begin
  Result := True;
  for I := 0 to 3 do begin
    if (ContainerChangedMask and (1 shl I)) <> 0 then begin
      FilePath := ExpandConstant('{app}') + '\' + DeliverableName(I);
      if IsRegularFile(FilePath) then begin
        if not RemoveContainerRight(FilePath, Code) then
          Result := False;
      end;
    end;
  end;
  ContainerChangedMask := 0;
end;

function ApplyContainerRights: Boolean;
var
  I, Code: Integer;
  Dir, FilePath, BeforeFile, Err: String;
begin
  Result := False;
  ContainerFailure := '';
  ContainerChangedMask := 0;
  Dir := ExpandConstant('{app}');
  Err := ValidateInstallLocation(Dir);
  if Err <> '' then begin
    ContainerFailure := Err;
    Exit;
  end;
  for I := 0 to 3 do begin
    FilePath := Dir + '\' + DeliverableName(I);
    BeforeFile := ExpandConstant('{tmp}\utsushi-acl-before-' + IntToStr(I) + '.txt');
    DeleteFile(BeforeFile);
    if not IsRegularFile(FilePath) then begin
      ContainerFailure := 'Echec de securisation : fichier absent ou invalide (' + DeliverableName(I) + ').';
      Exit;
    end;
    if not CaptureContainerAcl(FilePath, BeforeFile, Code) then begin
      DeleteFile(BeforeFile);
      ContainerFailure := 'Echec de la lecture de l''ACL avant pose sur '
        + DeliverableName(I) + ' (code ' + IntToStr(Code) + ').';
      Exit;
    end;
    if not RunIcacls('"' + FilePath + '" /grant "*S-1-15-2-1:(RX)"', Code) then begin
      ContainerChangedMask := ContainerChangedMask or (1 shl I);
      DeleteFile(BeforeFile);
      ContainerFailure := 'Echec de l''ajout du droit de lecture et d''execution au conteneur sur '
        + DeliverableName(I) + ' (code icacls ' + IntToStr(Code) + ').';
      Exit;
    end;
    ContainerChangedMask := ContainerChangedMask or (1 shl I);
    if not VerifyContainerRight(FilePath, BeforeFile, Code) then begin
      DeleteFile(BeforeFile);
      ContainerFailure := 'Echec de la verification de l''ACE (RX) S-1-15-2-1 sur '
        + DeliverableName(I) + ' (code ' + IntToStr(Code) + ').';
      Exit;
    end;
    DeleteFile(BeforeFile);
  end;
  Result := True;
end;

procedure RollbackFailedInstall;
var
  Dir, Shortcut: String;
begin
  RollbackContainerRights;
  if not HadPreviousInstall then begin
    Dir := ExpandConstant('{app}');
    DeleteFile(Dir + '\utsushi.exe');
    DeleteFile(Dir + '\utsushi-decode.exe');
    DeleteFile(Dir + '\utsushi-analyze-child.exe');
    DeleteFile(Dir + '\utsushi-audio.exe');
    DeleteFile(Dir + '\LICENSE');
    DeleteFile(Dir + '\README-PREVERSION.md');
    DeleteFile(Dir + '\THIRD-PARTY-LICENSES');
    DeleteFile(Dir + '\unins000.exe');
    DeleteFile(Dir + '\unins000.dat');
    DeleteFile(Dir + '\unins000.msg');
    RemoveDir(Dir);
    Shortcut := ExpandConstant('{autoprograms}\Utsushi.lnk');
    DeleteFile(Shortcut);
    RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\Utsushi.Media.mp4');
    RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\Utsushi.Media.mov');
    RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\Utsushi.Media.mkv');
    RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\Utsushi.Media.avi');
    RegDeleteValue(HKCU, 'Software\Classes\.mp4\OpenWithProgids', 'Utsushi.Media.mp4');
    RegDeleteValue(HKCU, 'Software\Classes\.mov\OpenWithProgids', 'Utsushi.Media.mov');
    RegDeleteValue(HKCU, 'Software\Classes\.mkv\OpenWithProgids', 'Utsushi.Media.mkv');
    RegDeleteValue(HKCU, 'Software\Classes\.avi\OpenWithProgids', 'Utsushi.Media.avi');
    RegDeleteValue(HKCU, 'Software\RegisteredApplications', 'Utsushi');
    RegDeleteValue(HKCU, 'Software\Utsushi\Capabilities\FileAssociations', '.mp4');
    RegDeleteValue(HKCU, 'Software\Utsushi\Capabilities\FileAssociations', '.mov');
    RegDeleteValue(HKCU, 'Software\Utsushi\Capabilities\FileAssociations', '.mkv');
    RegDeleteValue(HKCU, 'Software\Utsushi\Capabilities\FileAssociations', '.avi');
    RegDeleteValue(HKCU, 'Software\Utsushi\Capabilities', 'ApplicationName');
    RegDeleteValue(HKCU, 'Software\Utsushi\Capabilities', 'ApplicationDescription');
    RegDeleteKeyIfEmpty(HKCU, 'Software\Utsushi\Capabilities\FileAssociations');
    RegDeleteKeyIfEmpty(HKCU, 'Software\Utsushi\Capabilities');
    RegDeleteKeyIfEmpty(HKCU, 'Software\Utsushi');
    RegDeleteKeyIncludingSubkeys(HKCU,
      'Software\Microsoft\Windows\CurrentVersion\Uninstall\{B7F3C2A1-5D4E-4A6B-9C8D-1E2F3A4B5C6D}_is1');
    NotifyAssociations;
  end;
end;

procedure RemoveContainerRightsFromInstalledFiles;
var
  I, Code: Integer;
  Dir, FilePath, Err: String;
begin
  Dir := ExpandConstant('{app}');
  Err := ValidateInstallLocation(Dir);
  if Err <> '' then
    Exit;
  for I := 0 to 3 do begin
    FilePath := Dir + '\' + DeliverableName(I);
    if IsRegularFile(FilePath) then
      RemoveContainerRight(FilePath, Code);
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  HadPreviousInstall := RegKeyExists(HKCU,
    'Software\Microsoft\Windows\CurrentVersion\Uninstall\{B7F3C2A1-5D4E-4A6B-9C8D-1E2F3A4B5C6D}_is1');
  Result := ValidateInstallLocation(ExpandConstant('{app}'));
end;

procedure CleanEmptyUtsushiKeys;
begin
  // Uniquement les cles privees d'Utsushi : jamais .ext ni OpenWithProgids, meme vides.
  RegDeleteKeyIfEmpty(HKCU, 'Software\Utsushi\Capabilities\FileAssociations');
  RegDeleteKeyIfEmpty(HKCU, 'Software\Utsushi\Capabilities');
  RegDeleteKeyIfEmpty(HKCU, 'Software\Utsushi');
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then begin
    if not ApplyContainerRights then begin
      Log('Utsushi: ' + ContainerFailure);
      RollbackFailedInstall;
      SuppressibleMsgBox(ContainerFailure, mbError, MB_OK, IDOK);
      // Inno Setup absorbe les exceptions de CurStepChanged(ssPostInstall) et
      // ignorerait le code de retour d'une entree de la section Run : on termine apres nettoyage.
      ExitProcess(1);
    end;
    NotifyAssociations;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    RemoveContainerRightsFromInstalledFiles;
  if CurUninstallStep = usPostUninstall then begin
    CleanEmptyUtsushiKeys;
    NotifyAssociations;
  end;
end;
