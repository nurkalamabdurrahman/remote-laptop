#define MyAppName "REMOTE.LAPTOP"
#define MyAppVersion "1.8.2"
#define MyAppPublisher "REMOTE.LAPTOP"
#define MyAppExeName "remote-laptop.exe"

[Setup]
AppId={{9B4E2B14-6D2C-4F5F-9A41-2C68F0E81620}}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\RemoteLaptop
DefaultGroupName={#MyAppName}
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=RemoteLaptop-Setup-{#MyAppVersion}
SetupIconFile=..\host-agent\assets\app.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
AppMutex=Local\RemoteLaptopHost_Port_8080
CloseApplications=force
DisableProgramGroupPage=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Buat shortcut di Desktop"; GroupDescription: "Shortcut:"
Name: "firewall"; Description: "Izinkan Windows Firewall untuk Wi-Fi Lokal / LAN (TCP 8080/8443 + UDP 8081)"; GroupDescription: "Jaringan:"; Check: IsAdminInstallMode
Name: "autostart"; Description: "Jalankan otomatis di System Tray saat login Windows"; GroupDescription: "Startup:"; Flags: unchecked

[Files]
Source: "..\host-agent\target\release\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autoprograms}\{#MyAppName}\Uninstall {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""remote-laptop"""; Flags: runhidden; Tasks: firewall
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""RemoteLaptop-8080"""; Flags: runhidden; Tasks: firewall
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""RemoteLaptop-8443"""; Flags: runhidden; Tasks: firewall
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""RemoteLaptop-UDP-8081"""; Flags: runhidden; Tasks: firewall
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""RemoteLaptop-App"""; Flags: runhidden; Tasks: firewall
Filename: "netsh"; Parameters: "advfirewall firewall add rule name=""RemoteLaptop-8080"" dir=in action=allow protocol=TCP localport=8080 profile=any"; Flags: runhidden; Tasks: firewall
Filename: "netsh"; Parameters: "advfirewall firewall add rule name=""RemoteLaptop-8443"" dir=in action=allow protocol=TCP localport=8443 profile=any"; Flags: runhidden; Tasks: firewall
Filename: "netsh"; Parameters: "advfirewall firewall add rule name=""RemoteLaptop-UDP-8081"" dir=in action=allow protocol=UDP localport=8081 profile=any"; Flags: runhidden; Tasks: firewall
Filename: "netsh"; Parameters: "advfirewall firewall add rule name=""RemoteLaptop-App"" dir=in action=allow program=""{app}\{#MyAppExeName}"" profile=any"; Flags: runhidden; Tasks: firewall
Filename: "schtasks"; Parameters: "/Create /TN ""RemoteLaptopAutoStart"" /SC ONLOGON /TR ""\""{app}\{#MyAppExeName}\"" --mode=both --tray --no-open"" /F"; Flags: runhidden; Tasks: autostart
Filename: "{app}\{#MyAppExeName}"; Description: "Jalankan {#MyAppName} sekarang"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "taskkill"; Parameters: "/F /IM {#MyAppExeName}"; Flags: runhidden; RunOnceId: "StopApp"
Filename: "schtasks"; Parameters: "/Delete /TN ""RemoteLaptopAutoStart"" /F"; Flags: runhidden; RunOnceId: "DelAutoStart"
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""RemoteLaptop-8080"""; Flags: runhidden; RunOnceId: "DelFw8080"
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""RemoteLaptop-8443"""; Flags: runhidden; RunOnceId: "DelFw8443"
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""RemoteLaptop-UDP-8081"""; Flags: runhidden; RunOnceId: "DelFw8081"
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""RemoteLaptop-App"""; Flags: runhidden; RunOnceId: "DelFwApp"
