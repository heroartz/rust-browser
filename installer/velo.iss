; Velo Windows x64 Installer (Inno Setup 6)
; Synchronized with workspace Cargo.toml version via `/DAppVersion=X.Y.Z` (or fallback below).

#ifndef AppVersion
  #define AppVersion "2.5.1"
#endif

#ifndef BinaryPath
  #define BinaryPath "..\target\release\velo.exe"
#endif

#ifndef OutputDirPath
  #define OutputDirPath "..\dist"
#endif

#define AppName "Velo"
#define AppPublisher "HeroArtz"
#define AppURL "https://github.com/heroartz/rust-browser"
#define AppExeName "velo.exe"

[Setup]
; Fixed GUID enables seamless in-place upgrades over previous installations.
AppId={{7D4B6A9C-3E21-4F8B-A19E-5C0D8E2F4A17}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}/issues
AppUpdatesURL={#AppURL}/releases
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
AllowNoIcons=yes
LicenseFile=
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDirPath}
OutputBaseFilename=Velo-{#AppVersion}-Setup
SetupIconFile=..\assets\velo.ico
UninstallDisplayIcon={app}\{#AppExeName}
UninstallDisplayName={#AppName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=yes
VersionInfoVersion={#AppVersion}.0
VersionInfoProductName={#AppName}
VersionInfoDescription={#AppName} Installer

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "turkish"; MessagesFile: "compiler:Languages\Turkish.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\WebView2Loader.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
; Explicitly package the browser and its runtime loader — never bundle local profile or DB files.
Source: "{#BinaryPath}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExeName}"; IconFilename: "{app}\{#AppExeName}"
Name: "{group}\Uninstall {#AppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; IconFilename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Registry]
; Register Velo in Windows "Default Apps" for http, https, .html, and .htm (per-user safe via HKA).
Root: HKA; Subkey: "Software\Clients\StartMenuInternet\Velo"; ValueType: string; ValueName: ""; ValueData: "{#AppName}"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Clients\StartMenuInternet\Velo\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "{#AppName}"
Root: HKA; Subkey: "Software\Clients\StartMenuInternet\Velo\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "Rust browser with native velo-web and optional WebView2"
Root: HKA; Subkey: "Software\Clients\StartMenuInternet\Velo\Capabilities"; ValueType: string; ValueName: "ApplicationIcon"; ValueData: "{app}\{#AppExeName},0"
Root: HKA; Subkey: "Software\Clients\StartMenuInternet\Velo\Capabilities\FileAssociations"; ValueType: string; ValueName: ".htm"; ValueData: "VeloHTML"
Root: HKA; Subkey: "Software\Clients\StartMenuInternet\Velo\Capabilities\FileAssociations"; ValueType: string; ValueName: ".html"; ValueData: "VeloHTML"
Root: HKA; Subkey: "Software\Clients\StartMenuInternet\Velo\Capabilities\URLAssociations"; ValueType: string; ValueName: "http"; ValueData: "VeloURL"
Root: HKA; Subkey: "Software\Clients\StartMenuInternet\Velo\Capabilities\URLAssociations"; ValueType: string; ValueName: "https"; ValueData: "VeloURL"
Root: HKA; Subkey: "Software\Clients\StartMenuInternet\Velo\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\{#AppExeName},0"
Root: HKA; Subkey: "Software\Clients\StartMenuInternet\Velo\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExeName}"""
Root: HKA; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "Velo"; ValueData: "Software\Clients\StartMenuInternet\Velo\Capabilities"; Flags: uninsdeletevalue

Root: HKA; Subkey: "Software\Classes\VeloHTML"; ValueType: string; ValueName: ""; ValueData: "Velo HTML Document"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\VeloHTML\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\{#AppExeName},0"
Root: HKA; Subkey: "Software\Classes\VeloHTML\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExeName}"" ""%1"""

Root: HKA; Subkey: "Software\Classes\VeloURL"; ValueType: string; ValueName: ""; ValueData: "Velo URL"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\VeloURL"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\VeloURL\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\{#AppExeName},0"
Root: HKA; Subkey: "Software\Classes\VeloURL\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExeName}"" ""%1"""

[Run]
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(AppName, '&', '&&')}}"; Flags: nowait postinstall runasoriginaluser

[Code]
const
  WebView2RegKey64 = 'SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';
  WebView2RegKey32 = 'SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';
  WebView2BootstrapperUrl = 'https://go.microsoft.com/fwlink/p/?LinkId=2124703';

function IsWebView2Installed(): Boolean;
var
  Version: String;
begin
  Result :=
    (RegQueryStringValue(HKLM, WebView2RegKey64, 'pv', Version) and (Version <> '') and (Version <> '0.0.0.0')) or
    (RegQueryStringValue(HKLM, WebView2RegKey32, 'pv', Version) and (Version <> '') and (Version <> '0.0.0.0')) or
    (RegQueryStringValue(HKCU, WebView2RegKey32, 'pv', Version) and (Version <> '') and (Version <> '0.0.0.0'));
end;

function InitializeSetup(): Boolean;
var
  ErrorCode: Integer;
begin
  Result := True;
  if not IsWebView2Installed() then
  begin
    if WizardSilent() then
    begin
      Log('Microsoft Edge WebView2 Runtime was not detected during silent install.');
    end
    else
    begin
      if MsgBox(
        'Velo draws pages with its own engine. It needs Microsoft Edge WebView2 Runtime only for DRM video and for the optional WebView2 engine, and the runtime was not detected on this PC.' + #13#10 + #13#10 +
        'Click Yes to open the official Microsoft Evergreen WebView2 Bootstrapper download page, or No to install Velo without it.',
        mbConfirmation, MB_YESNO
      ) = IDYES then
      begin
        ShellExec('open', WebView2BootstrapperUrl, '', '', SW_SHOWNORMAL, ewNoWait, ErrorCode);
      end;
    end;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  UserDataDir: String;
begin
  { Offer optional user-data cleanup ONLY during full uninstall (never during upgrades). }
  if (CurUninstallStep = usPostUninstall) and (not UninstallSilent()) then
  begin
    UserDataDir := ExpandConstant('{localappdata}\Velo');
    if DirExists(UserDataDir) then
    begin
      if MsgBox(
        'Kullanıcı verilerini ve önbelleği silmek ister misiniz?' + #13#10 +
        '(Delete Velo user profile, browsing history, bookmarks, and WebView2 cache?)' + #13#10 + #13#10 +
        UserDataDir,
        mbConfirmation, MB_YESNO or MB_DEFBUTTON2
      ) = IDYES then
      begin
        DelTree(UserDataDir, True, True, True);
      end;
    end;
  end;
end;
