; Easy-RVC Standard Windows Installer (Inno Setup 6)
; Produces a single-file Easy-RVC-Setup-<version>.exe with zero .bat files.
; Writable user data (Python runtime, caches, models) lives in %LOCALAPPDATA%\EasyRVC.

#define MyAppName "Easy-RVC"
#ifndef MyAppVersion
  #define MyAppVersion "0.2.5"
#endif
#define MyAppPublisher "Easy-RVC"
#define MyAppExeName "easy-rvc.exe"
#ifndef MyAppExeDir
  #define MyAppExeDir "..\target\release"
#endif

[Setup]
AppId={{8E92D6B4-5C14-4F0F-9D7A-2E7B3A4D6F01}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableDirPage=no
DisableProgramGroupPage=yes
ShowLanguageDialog=no
LanguageDetectionMethod=uilanguage
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=dialog
OutputDir=..\dist
OutputBaseFilename=Easy-RVC-Setup-{#MyAppVersion}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
CloseApplications=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "chinesesimplified"; MessagesFile: "ChineseSimplified.isl"
Name: "japanese"; MessagesFile: "compiler:Languages\Japanese.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
; Native Rust + GPUI client executable
Source: "{#MyAppExeDir}\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion

; Python RVC & Soundpad engine source code (excluding machine-specific .venv, caches, tests, downloaded weights)
Source: "..\engine\*"; DestDir: "{app}\engine"; Flags: ignoreversion recursesubdirs createallsubdirs; Excludes: ".venv,.venv\*,.python,.python\*,.tools,.tools\*,__pycache__,*\__pycache__\*,tests,tests\*,*.pyc,rvc\models\predictors\*,rvc\models\embedders\*"

; Starter soundboard audio clips
Source: "..\sounds\*"; DestDir: "{app}\sounds"; Flags: ignoreversion recursesubdirs createallsubdirs skipifsourcedoesntexist

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent
