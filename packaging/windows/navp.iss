; Inno Setup script for the NAVP installer.
; Built by scripts/package-windows.ps1, which passes /DAppVersion and /DSourceDir.

#ifndef AppVersion
  #define AppVersion "0.2.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\..\dist\NAVP"
#endif

[Setup]
AppId={{5520F97A-0D2D-4705-BC87-828641EF371F}
AppName=Not Another Video Player
AppVersion={#AppVersion}
AppPublisher=NAVP contributors
AppPublisherURL=https://github.com/mbaksa/NotAnotherVideoPlayer
AppSupportURL=https://github.com/mbaksa/NotAnotherVideoPlayer/issues
DefaultDirName={autopf}\NAVP
DefaultGroupName=NAVP
DisableProgramGroupPage=yes
LicenseFile=..\..\LICENSE
OutputDir=..\..\dist
OutputBaseFilename=NAVP-{#AppVersion}-windows-x64-setup
SetupIconFile=navp.ico
UninstallDisplayIcon={app}\navp.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequiredOverridesAllowed=dialog
ChangesAssociations=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "associate"; Description: "Add Not Another Video Player to ""Open with"" for video and audio files"; GroupDescription: "File types:"

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\Not Another Video Player"; Filename: "{app}\navp.exe"
Name: "{autodesktop}\Not Another Video Player"; Filename: "{app}\navp.exe"; Tasks: desktopicon

[Registry]
; Registered application + "Open with" entries (does not steal existing defaults).
Root: HKA; Subkey: "Software\Classes\Applications\navp.exe"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "Not Another Video Player"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Applications\navp.exe\shell\open\command"; ValueType: string; ValueData: """{app}\navp.exe"" ""%1"""; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\NAVP.Media"; ValueType: string; ValueData: "Media file"; Flags: uninsdeletekey; Tasks: associate
Root: HKA; Subkey: "Software\Classes\NAVP.Media\DefaultIcon"; ValueType: string; ValueData: "{app}\navp.exe,0"; Tasks: associate
Root: HKA; Subkey: "Software\Classes\NAVP.Media\shell\open\command"; ValueType: string; ValueData: """{app}\navp.exe"" ""%1"""; Tasks: associate
#define Assoc(str ext) 'Root: HKA; Subkey: "Software\Classes\' + ext + '\OpenWithProgids"; ValueType: string; ValueName: "NAVP.Media"; ValueData: ""; Flags: uninsdeletevalue; Tasks: associate'
#emit Assoc(".mkv")
#emit Assoc(".mp4")
#emit Assoc(".m4v")
#emit Assoc(".mov")
#emit Assoc(".avi")
#emit Assoc(".webm")
#emit Assoc(".wmv")
#emit Assoc(".flv")
#emit Assoc(".ts")
#emit Assoc(".m2ts")
#emit Assoc(".mpg")
#emit Assoc(".mpeg")
#emit Assoc(".vob")
#emit Assoc(".ogv")
#emit Assoc(".3gp")
#emit Assoc(".mp3")
#emit Assoc(".flac")
#emit Assoc(".ogg")
#emit Assoc(".opus")
#emit Assoc(".m4a")
#emit Assoc(".aac")
#emit Assoc(".wav")
#emit Assoc(".wma")
#emit Assoc(".ac3")
#emit Assoc(".m3u")
#emit Assoc(".m3u8")
#emit Assoc(".pls")

[Run]
Filename: "{app}\navp.exe"; Description: "{cm:LaunchProgram,Not Another Video Player}"; Flags: nowait postinstall skipifsilent
