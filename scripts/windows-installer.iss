; Windows 安装包由 tag 触发的 release workflow 构建；当前未做代码签名。
#ifndef AppVersion
  #error AppVersion must be supplied by the release workflow
#endif

[Setup]
AppId=com.shining3d.fluxdb
AppName=FluxDB
AppVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\FluxDB
DefaultGroupName=FluxDB
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=yes
RestartApplications=no
OutputDir=..\target\windows-package
OutputBaseFilename=FluxDB-{#AppVersion}-windows-x64-setup
Compression=lzma2
SolidCompression=yes
SetupIconFile=..\apps\fluxdb-desktop\assets\app-icon.ico
UninstallDisplayIcon={app}\fluxdb-desktop.exe

[Files]
Source: "..\target\x86_64-pc-windows-msvc\release\fluxdb-desktop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\apps\fluxdb-desktop\assets\*"; DestDir: "{app}\assets"; Flags: ignoreversion recursesubdirs createallsubdirs

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: checkedonce
Name: "assoc_sql"; Description: "Register FluxDB as an option for .sql files (does not change the current default)"; GroupDescription: "File associations:"; Flags: checkedonce

[Registry]
; 只登记候选打开方式（OpenWithProgids），不写 .sql 的默认值，避免覆盖用户现有默认应用。
Root: HKCU; Subkey: "Software\Classes\FluxDB.sql"; ValueType: string; ValueName: ""; ValueData: "FluxDB SQL Script"; Flags: uninsdeletekey; Tasks: assoc_sql
Root: HKCU; Subkey: "Software\Classes\FluxDB.sql\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\fluxdb-desktop.exe,0"; Tasks: assoc_sql
Root: HKCU; Subkey: "Software\Classes\FluxDB.sql\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\fluxdb-desktop.exe"" ""%1"""; Tasks: assoc_sql
Root: HKCU; Subkey: "Software\Classes\.sql\OpenWithProgids"; ValueType: string; ValueName: "FluxDB.sql"; ValueData: ""; Flags: uninsdeletevalue; Tasks: assoc_sql

[Icons]
Name: "{group}\FluxDB"; Filename: "{app}\fluxdb-desktop.exe"
Name: "{autodesktop}\FluxDB"; Filename: "{app}\fluxdb-desktop.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\fluxdb-desktop.exe"; Description: "Launch FluxDB"; Flags: nowait postinstall skipifsilent
Filename: "{app}\fluxdb-desktop.exe"; Flags: nowait runasoriginaluser; Check: IsUpdateMode

[Code]
function IsUpdateMode: Boolean;
begin
  Result := Pos('/UPDATE', Uppercase(GetCmdTail)) > 0;
end;
