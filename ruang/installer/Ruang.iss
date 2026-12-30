; Builds the Windows installer from the files the package job gathered in
; ..\dist\Ruang. Run through ISCC with /DAppVersion=<version>.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
AppId={{7C3F5D1E-2A4B-4C6D-9E8F-1A2B3C4D5E6F}
AppName=Ruang
AppVersion={#AppVersion}
AppPublisher=AchmadAF
DefaultDirName={localappdata}\Programs\Ruang
DefaultGroupName=Ruang
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputDir=..\dist
OutputBaseFilename=Ruang-Setup-x64
Compression=lzma2
SolidCompression=yes
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
WizardStyle=modern
SetupLogging=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "..\dist\Ruang\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\Ruang"; Filename: "{app}\ruang.exe"
Name: "{autodesktop}\Ruang"; Filename: "{app}\ruang.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\ruang.exe"; Description: "{cm:LaunchProgram,Ruang}"; Flags: nowait postinstall skipifsilent
