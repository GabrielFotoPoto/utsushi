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
Root: HKCU; Subkey: "Software\Classes\.mp4\OpenWithProgids"; ValueType: string; ValueName: "Utsushi.Media.mp4"; ValueData: ""; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKCU; Subkey: "Software\Classes\.mov\OpenWithProgids"; ValueType: string; ValueName: "Utsushi.Media.mov"; ValueData: ""; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKCU; Subkey: "Software\Classes\.mkv\OpenWithProgids"; ValueType: string; ValueName: "Utsushi.Media.mkv"; ValueData: ""; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKCU; Subkey: "Software\Classes\.avi\OpenWithProgids"; ValueType: string; ValueName: "Utsushi.Media.avi"; ValueData: ""; Flags: uninsdeletevalue uninsdeletekeyifempty

; Capacites pour les applications par defaut (candidat seulement, choix par l'utilisateur).
Root: HKCU; Subkey: "Software\Utsushi\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "Utsushi"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Utsushi\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "Lecteur video Utsushi"
Root: HKCU; Subkey: "Software\Utsushi\Capabilities\FileAssociations"; ValueType: string; ValueName: ".mp4"; ValueData: "Utsushi.Media.mp4"
Root: HKCU; Subkey: "Software\Utsushi\Capabilities\FileAssociations"; ValueType: string; ValueName: ".mov"; ValueData: "Utsushi.Media.mov"
Root: HKCU; Subkey: "Software\Utsushi\Capabilities\FileAssociations"; ValueType: string; ValueName: ".mkv"; ValueData: "Utsushi.Media.mkv"
Root: HKCU; Subkey: "Software\Utsushi\Capabilities\FileAssociations"; ValueType: string; ValueName: ".avi"; ValueData: "Utsushi.Media.avi"
Root: HKCU; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "Utsushi"; ValueData: "Software\Utsushi\Capabilities"; Flags: uninsdeletevalue

[Code]
procedure SHChangeNotify(wEventId, uFlags: Longint; dwItem1, dwItem2: Longint);
  external 'SHChangeNotify@shell32.dll stdcall';

procedure NotifyAssociations;
begin
  SHChangeNotify($08000000, $1000, 0, 0);
end;

procedure CleanEmptyAssociationKeys;
begin
  RegDeleteKeyIfEmpty(HKCU, 'Software\Classes\.mp4\OpenWithProgids');
  RegDeleteKeyIfEmpty(HKCU, 'Software\Classes\.mov\OpenWithProgids');
  RegDeleteKeyIfEmpty(HKCU, 'Software\Classes\.mkv\OpenWithProgids');
  RegDeleteKeyIfEmpty(HKCU, 'Software\Classes\.avi\OpenWithProgids');
  RegDeleteKeyIfEmpty(HKCU, 'Software\Classes\.mp4');
  RegDeleteKeyIfEmpty(HKCU, 'Software\Classes\.mov');
  RegDeleteKeyIfEmpty(HKCU, 'Software\Classes\.mkv');
  RegDeleteKeyIfEmpty(HKCU, 'Software\Classes\.avi');
  RegDeleteKeyIfEmpty(HKCU, 'Software\Utsushi\Capabilities\FileAssociations');
  RegDeleteKeyIfEmpty(HKCU, 'Software\Utsushi\Capabilities');
  RegDeleteKeyIfEmpty(HKCU, 'Software\Utsushi');
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    NotifyAssociations;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then begin
    CleanEmptyAssociationKeys;
    NotifyAssociations;
  end;
end;
