; Installeur Windows d'Utsushi (lot 4, docs/LOT-4-INSTALLEUR.md, decisions D1 a D7).
; Installation par utilisateur sans droits administrateur ; associations en HKCU seulement,
; jamais d'association par defaut modifiee. Compiler via scripts/build-installer.ps1.

#define AppVersion GetEnv("UTSUSHI_VERSION")
#define ReleaseDir GetEnv("UTSUSHI_RELEASE_DIR")
#define OutDir GetEnv("UTSUSHI_OUT_DIR")
#define LicenseFile GetEnv("UTSUSHI_LICENSE_FILE")
#define ReadmeFile GetEnv("UTSUSHI_README_FILE")
#define LicensesFile GetEnv("UTSUSHI_LICENSES_FILE")
#define CleanupScript GetEnv("UTSUSHI_CLEANUP_SCRIPT")
#define IconFile GetEnv("UTSUSHI_ICON_FILE")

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
#if CleanupScript == ""
  #error UTSUSHI_CLEANUP_SCRIPT manquant : utiliser scripts/build-installer.ps1
#endif
#if IconFile == ""
  #error UTSUSHI_ICON_FILE manquant : utiliser scripts/build-installer.ps1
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
; Icone de l'installeur et du desinstalleur : la meme que celle de utsushi.exe (crates/utsushi-app/build.rs).
; Chemin transmis par scripts/build-installer.ps1 (assets/icone/utsushi.ico du depot), valable quel que soit l'emplacement du .iss.
SetupIconFile={#IconFile}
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
Source: "{#CleanupScript}"; DestDir: "{app}"; DestName: "Nettoyer-Utsushi.ps1"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Utsushi"; Filename: "{app}\utsushi.exe"; Comment: "Utsushi"

[Registry]
; ProgIDs par extension lisible (FORMATS playable: true : mp4, mov, mkv, avi).
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mp4"; ValueType: string; ValueName: ""; ValueData: "Video MP4"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mp4\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\utsushi.exe,0"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mp4\shell\open"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "Utsushi"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mp4\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\utsushi.exe"" -- ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mov"; ValueType: string; ValueName: ""; ValueData: "Video MOV"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mov\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\utsushi.exe,0"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mov\shell\open"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "Utsushi"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mov\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\utsushi.exe"" -- ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mkv"; ValueType: string; ValueName: ""; ValueData: "Video MKV"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mkv\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\utsushi.exe,0"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mkv\shell\open"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "Utsushi"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.mkv\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\utsushi.exe"" -- ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.avi"; ValueType: string; ValueName: ""; ValueData: "Video AVI"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.avi\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\utsushi.exe,0"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.avi\shell\open"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "Utsushi"; Flags: uninsdeletekey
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
  CleanupTempScript: String;
  CleanupCopyFailed: Boolean;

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

function ApplyAndVerifyContainerRight(const FilePath: String; var Code: Integer): Boolean;
var
  Script: String;
  Output: TExecOutput;
begin
  Result := False;
  Code := -1;
  SetEnvironmentVariable('UTSUSHI_SETUP_ACL_FILE', FilePath);
  SetEnvironmentVariable('UTSUSHI_SETUP_ICACLS', ExpandConstant('{sys}\icacls.exe'));
  Script := 'function Get-Canon($path) { '
    + '$l=Get-Acl -LiteralPath $path; '
    + '$s=$l.GetSecurityDescriptorSddlForm(''Access''); $o=@(); '
    + 'foreach ($m in [regex]::Matches($s,''\(([^()]*)\)'')) { '
    + '$p=$m.Groups[1].Value.Split('';''); if ($p.Count -ge 6) { '
    + '$fl=($p[1] -replace ''ID'',[string]::Empty); '
    + '$r=$p[2]; if ($r -match ''^(?i)(0x1200a9|GRGX|GXGR)$'') { $r=''RX'' }; '
    + '$sid=$p[5]; if ($sid -eq ''AC'') { $sid=''S-1-15-2-1'' }; '
    + '$o += ($p[0]+''|''+$fl+''|''+$r+''|''+$p[3]+''|''+$p[4]+''|''+$sid) } }; '
    + 'return @($o | Sort-Object -Unique) }; '
    + '$before=@(Get-Canon $env:UTSUSHI_SETUP_ACL_FILE); '
    + 'if ((Get-Acl -LiteralPath $env:UTSUSHI_SETUP_ACL_FILE).AreAccessRulesProtected) { '
    + 'Write-Output (''ERR inherited before''); exit 14 }; '
    + '& $env:UTSUSHI_SETUP_ICACLS $env:UTSUSHI_SETUP_ACL_FILE ''/grant'' ''*S-1-15-2-1:(RX)'' | Out-Null; '
    + '$ic=$LASTEXITCODE; if ($ic -ne 0) { Write-Output (''ERR icacls='' + $ic); exit 20 }; '
    + '$after=@(Get-Canon $env:UTSUSHI_SETUP_ACL_FILE); '
    + 'if ((Get-Acl -LiteralPath $env:UTSUSHI_SETUP_ACL_FILE).AreAccessRulesProtected) { '
    + 'Write-Output (''ERR inherited after''); exit 15 }; '
    + '$s2=(Get-Acl -LiteralPath $env:UTSUSHI_SETUP_ACL_FILE).GetSecurityDescriptorSddlForm(''Access''); '
    + 'if ($s2 -notmatch ''\(A;;[^;]*;[^;]*;[^;]*;(AC|S-1-15-2-1)\)'') { '
    + 'Write-Output (''ERR explicit AC absent''); exit 16 }; '
    + 'if ($after.Count -ne $before.Count + 1) { '
    + 'Write-Output (''ERR rules before='' + $before.Count + '' after='' + $after.Count); exit 10 }; '
    + '$rem=New-Object System.Collections.ArrayList; '
    + 'foreach ($x in $before) { [void]$rem.Add($x) }; $added=@(); '
    + 'foreach ($x in $after) { $idx=$rem.IndexOf($x); if ($idx -ge 0) { $rem.RemoveAt($idx) } else { $added += $x } }; '
    + 'if ($rem.Count -ne 0) { Write-Output (''ERR removed='' + ($rem -join ''||'')); exit 11 }; '
    + 'if ($added.Count -ne 1) { Write-Output (''ERR added='' + ($added -join ''||'')); exit 12 }; '
    + 'if ($added[0] -ne ''A||RX|||S-1-15-2-1'') { Write-Output (''ERR got='' + $added[0]); exit 13 }; '
    + 'exit 0';
  try
    if not RunPowerShellCapture('-NoProfile -NonInteractive -Command "' + Script + '"',
      Code, Output) then
      Exit;
    if Code <> 0 then begin
      Log('Utsushi: pose/verification ACL echouee (code ' + IntToStr(Code) + ') '
        + FirstOutputLine(Output.StdOut) + ' ' + FirstOutputLine(Output.StdErr));
      Exit;
    end;
    Result := True;
  finally
    SetEnvironmentVariable('UTSUSHI_SETUP_ACL_FILE', '');
    SetEnvironmentVariable('UTSUSHI_SETUP_ICACLS', '');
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
  Dir, FilePath, Err: String;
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
    if not IsRegularFile(FilePath) then begin
      ContainerFailure := 'Echec de securisation : fichier absent ou invalide (' + DeliverableName(I) + ').';
      Exit;
    end;
    ContainerChangedMask := ContainerChangedMask or (1 shl I);
    if not ApplyAndVerifyContainerRight(FilePath, Code) then begin
      ContainerFailure := 'Echec de la pose ou de la verification de l''ACE (RX) S-1-15-2-1 sur '
        + DeliverableName(I) + ' (code ' + IntToStr(Code) + ').';
      Exit;
    end;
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
    DeleteFile(Dir + '\Nettoyer-Utsushi.ps1');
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

function AskRunCleanup: Boolean;
var
  Form: TSetupForm;
  Label1, Label2: TNewStaticText;
  CheckBox: TNewCheckBox;
  OkButton, CancelButton: TNewButton;
  W: Integer;
begin
  Result := False;
  Form := CreateCustomForm(ScaleX(470), ScaleY(210), False, True);
  try
    Form.Caption := 'Desinstallation d''Utsushi';
    Label1 := TNewStaticText.Create(Form);
    Label1.Parent := Form;
    Label1.Left := ScaleX(16);
    Label1.Top := ScaleY(16);
    Label1.Width := Form.ClientWidth - ScaleX(32);
    Label1.Caption := 'Utsushi est desinstalle. Les donnees locales et les cles restantes sont conservees par defaut.';
    Label2 := TNewStaticText.Create(Form);
    Label2.Parent := Form;
    Label2.Left := ScaleX(16);
    Label2.Top := ScaleY(44);
    Label2.Width := Form.ClientWidth - ScaleX(32);
    Label2.Height := ScaleY(32);
    Label2.Caption := 'Le nettoyage complet est optionnel. Le script n''est pas signe :' + #13#10 +
      'PowerShell est lance avec -ExecutionPolicy Bypass pour ce seul processus.';
    CheckBox := TNewCheckBox.Create(Form);
    CheckBox.Parent := Form;
    CheckBox.Left := ScaleX(16);
    CheckBox.Top := ScaleY(86);
    CheckBox.Width := Form.ClientWidth - ScaleX(32);
    CheckBox.Height := ScaleY(40);
    CheckBox.Caption := 'Lancer Nettoyer-Utsushi.ps1 pour retirer les donnees locales,' + #13#10 +
      'profils et cles restantes (une confirmation sera demandee)';
    CheckBox.Checked := False;
    OkButton := TNewButton.Create(Form);
    OkButton.Parent := Form;
    OkButton.Caption := 'Continuer';
    OkButton.ModalResult := mrOk;
    OkButton.Default := True;
    CancelButton := TNewButton.Create(Form);
    CancelButton.Parent := Form;
    CancelButton.Caption := 'Annuler';
    CancelButton.ModalResult := mrCancel;
    CancelButton.Cancel := True;
    W := Form.CalculateButtonWidth([OkButton.Caption, CancelButton.Caption]);
    OkButton.Width := W;
    CancelButton.Width := W;
    OkButton.Height := ScaleY(23);
    CancelButton.Height := ScaleY(23);
    OkButton.Top := Form.ClientHeight - ScaleY(23 + 12);
    CancelButton.Top := OkButton.Top;
    CancelButton.Left := Form.ClientWidth - ScaleX(10 + W);
    OkButton.Left := CancelButton.Left - ScaleX(8 + W);
    Form.ActiveControl := OkButton;
    if Form.ShowModal() = mrOk then
      Result := CheckBox.Checked;
  finally
    Form.Free();
  end;
end;

procedure RunCleanupScript;
var
  PowerShell, Params: String;
  Code: Integer;
begin
  PowerShell := ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe');
  if not FileExists(PowerShell) then
    PowerShell := ExpandConstant('{sysnative}\WindowsPowerShell\v1.0\powershell.exe');
  if not FileExists(PowerShell) then
    PowerShell := ExpandConstant('{win}\System32\WindowsPowerShell\v1.0\powershell.exe');
  if (not FileExists(PowerShell)) or (not FileExists(CleanupTempScript)) then begin
    SuppressibleMsgBox('Impossible de lancer Nettoyer-Utsushi.ps1.', mbError, MB_OK, IDOK);
    Exit;
  end;
  Params := '-NoProfile -ExecutionPolicy Bypass -File "' + CleanupTempScript + '"';
  if not Exec(PowerShell, Params, '', SW_SHOWNORMAL, ewWaitUntilTerminated, Code) then
    SuppressibleMsgBox('Impossible de lancer Nettoyer-Utsushi.ps1.', mbError, MB_OK, IDOK)
  else if Code <> 0 then
    SuppressibleMsgBox('Le nettoyage n''a pas ete mene a son terme (code ' + IntToStr(Code) + ').', mbInformation, MB_OK, IDOK);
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
  if CurUninstallStep = usUninstall then begin
    RemoveContainerRightsFromInstalledFiles;
    CleanupCopyFailed := False;
    CleanupTempScript := '';
    if not UninstallSilent then begin
      CleanupTempScript := ExpandConstant('{tmp}\Nettoyer-Utsushi.ps1');
      DeleteFile(CleanupTempScript);
      if not CopyFile(ExpandConstant('{app}\Nettoyer-Utsushi.ps1'), CleanupTempScript, False) then begin
        CleanupCopyFailed := True;
        CleanupTempScript := '';
      end;
    end;
  end;
  if CurUninstallStep = usPostUninstall then begin
    CleanEmptyUtsushiKeys;
    NotifyAssociations;
    if not UninstallSilent then begin
      if CleanupCopyFailed then
        SuppressibleMsgBox('La copie temporaire de Nettoyer-Utsushi.ps1 n''a pas pu etre preparee.', mbError, MB_OK, IDOK)
      else if CleanupTempScript <> '' then begin
        if AskRunCleanup then
          RunCleanupScript;
        DeleteFile(CleanupTempScript);
        CleanupTempScript := '';
      end;
    end;
  end;
end;
