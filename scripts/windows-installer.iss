; Inno Setup 6 installer script for Retty (Windows x86_64 / ARM64)
; Build via: scripts\build-windows-installer.ps1

#ifndef MyAppVersion
  #define MyAppVersion "0.1.24"
#endif
#ifndef MyAppArch
  #define MyAppArch "x86_64"
#endif
#ifndef MyInnoArch
  #if MyAppArch == "arm64"
    #define MyInnoArch "arm64"
  #else
    #define MyInnoArch "x64compatible"
  #endif
#endif
#ifndef MyOutputBase
  #define MyOutputBase "Retty-windows-x86_64-setup"
#endif
#ifndef MySourceDir
  #define MySourceDir "..\target\release"
#endif
#ifndef MyAssetsDir
  #define MyAssetsDir "..\assets"
#endif
#ifndef MyOutputDir
  #define MyOutputDir "..\dist"
#endif

[Setup]
AppId={{7B64C548-6F2E-4A9E-8F1B-2E31A4E59C10}
AppName=Retty
AppVersion={#MyAppVersion}
AppVerName=Retty {#MyAppVersion}
AppPublisher=Retty
AppPublisherURL=https://github.com/qiudaomao/Retty
AppSupportURL=https://github.com/qiudaomao/Retty/issues
DefaultDirName={autopf}\Retty
DefaultGroupName=Retty
DisableProgramGroupPage=yes
; Per-user install under %LOCALAPPDATA%\Programs\Retty by default (no UAC needed, enables seamless in-app OTA!)
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed={#MyInnoArch}
ArchitecturesInstallIn64BitMode={#MyInnoArch}
OutputDir={#MyOutputDir}
OutputBaseFilename={#MyOutputBase}
SetupIconFile={#MyAssetsDir}\Retty.ico
UninstallDisplayIcon={app}\Retty.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=force
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#MySourceDir}\Retty.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MySourceDir}\ghostty-vt.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#MyAssetsDir}\Retty.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Retty"; Filename: "{app}\Retty.exe"; IconFilename: "{app}\Retty.ico"
Name: "{autodesktop}\Retty"; Filename: "{app}\Retty.exe"; IconFilename: "{app}\Retty.ico"; Tasks: desktopicon

[Run]
Filename: "{app}\Retty.exe"; Description: "{cm:LaunchProgram,Retty}"; Flags: nowait postinstall skipifsilent
