; ZephBar (闪念) Inno Setup 6 安装包构建脚本
; 用法：iscc /DAppVersion=0.1.0 /DSourceExe=..\target\release\ZephBar.exe installer\ZephBar.iss

#ifndef AppVersion
  #define AppVersion "0.2.1"
#endif

#ifndef SourceExe
  #define SourceExe "..\target\release\ZephBar.exe"
#endif

[Setup]
AppId={{9F6C8A2E-4D1B-4E7A-8B5C-7E3A2D1F9C04}
AppName=ZephBar
AppVersion={#AppVersion}
AppVerName=ZephBar {#AppVersion}
AppPublisher=李剑桥 (lijianqiao)
AppPublisherURL=https://github.com/lijianqiao/ZephBar
AppSupportURL=https://github.com/lijianqiao/ZephBar/issues
AppUpdatesURL=https://github.com/lijianqiao/ZephBar/releases
DefaultDirName={autopf}\ZephBar
DefaultGroupName=ZephBar
AllowNoIcons=yes
; 默认以当前普通用户权限安装（免 UAC 弹窗），同时允许用户在对话框中切换为所有用户安装
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; 安装包自身图标、向导图标及 Windows「已安装的应用」卸载列表图标全部统一使用 zephbar.ico
SetupIconFile=..\assets\zephbar.ico
UninstallDisplayIcon={app}\ZephBar.exe
UninstallDisplayName=ZephBar (闪念)
WizardStyle=modern
Compression=lzma2/ultra64
SolidCompression=yes
CloseApplications=yes
RestartApplications=no
OutputDir=..\dist
OutputBaseFilename=ZephBar-v{#AppVersion}-windows-x64-setup

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Additional options:"
Name: "autostart"; Description: "Launch ZephBar automatically when Windows starts"; GroupDescription: "Additional options:"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\zephbar.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\ZephBar"; Filename: "{app}\ZephBar.exe"; IconFilename: "{app}\ZephBar.exe"; Comment: "ZephBar — Native Liquid Glass Launcher for Windows"
Name: "{autodesktop}\ZephBar"; Filename: "{app}\ZephBar.exe"; IconFilename: "{app}\ZephBar.exe"; Tasks: desktopicon; Comment: "ZephBar — Native Liquid Glass Launcher for Windows"

[Registry]
; 与 src/platform/autostart.rs 保持完全一致的 HKCU Run 键名
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "ZephBar"; ValueData: """{app}\ZephBar.exe"""; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\ZephBar.exe"; Description: "Launch ZephBar now (Alt + Space)"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM ZephBar.exe"; Flags: runhidden; RunOnceId: "StopZephBarOnUninstall"
