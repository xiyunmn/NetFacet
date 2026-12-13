#define AppExe "netfacet-app.exe"
#define ServiceExe "netfacet-service.exe"
#define LaunchExe "netfacet-setup-launch.exe"

[Setup]
AppId={{6D466C98-3DD5-408B-95FA-64E4BE6BCCCC}
AppName=NetFacet
AppPublisher=NetFacet contributors
AppVersion={#AppVersion}
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
MinVersion=10.0
PrivilegesRequired=admin
DefaultDirName={code:DefaultInstallDirectory}
DisableDirPage=no
UsePreviousAppDir=no
DisableProgramGroupPage=yes
DisableReadyPage=yes
DefaultGroupName=NetFacet
UsePreviousTasks=no
WizardStyle=modern
ShowLanguageDialog=no
SetupIconFile=..\crates\netfacet-app\assets\NetFacet.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallLogging=yes
SetupLogging=yes
OutputBaseFilename=NetFacet-{#AppVersion}-setup-x64
Compression=lzma2
SolidCompression=yes
CloseApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "chinesesimplified"; MessagesFile: "{#ChineseMessages}"

[CustomMessages]
english.LoginTray=Start in the tray at sign-in
english.LoginFailed=Sign-in startup could not be enabled. Retry in NetFacet Settings.
english.AppOpen=Exit NetFacet from the tray in every session where it is open, then retry.
english.UnsafeDirectory=Choose a new folder under a protected local location, such as Program Files. Its parent folder must already exist.
english.MoveInstallation=To change the location, uninstall NetFacet, then install it in the new folder.
english.Ownership=Setup cannot verify the existing NetFacet installation. Check the setup log.
english.OperationFailed=Setup could not complete the operation. Check the setup log and retry.
english.AnotherSetup=Another NetFacet installation or removal is in progress.
english.RollbackExists=Recovery files from an earlier installation remain. Check the setup log before retrying.
english.RollbackFailed=Setup could not restore the previous installation. Check the setup log for the recovery location.
english.CleanupFailed=Installation completed. Check the setup log for the location of leftover recovery files.
chinesesimplified.LoginTray=登录时在托盘启动
chinesesimplified.LoginFailed=未能启用登录时启动，请在 NetFacet 设置中重试。
chinesesimplified.AppOpen=请在所有打开 NetFacet 的会话中从托盘退出，再重试。
chinesesimplified.UnsafeDirectory=请选择受保护的本地位置（如 Program Files），并使用已有父目录下的新文件夹。
chinesesimplified.MoveInstallation=如需更改位置，请先卸载 NetFacet，再安装到新目录。
chinesesimplified.Ownership=无法确认现有 NetFacet 安装，请查看安装日志。
chinesesimplified.OperationFailed=操作未完成，请查看安装日志后重试。
chinesesimplified.AnotherSetup=另一个 NetFacet 安装或卸载操作正在进行。
chinesesimplified.RollbackExists=上次安装留有恢复文件，请查看安装日志后重试。
chinesesimplified.RollbackFailed=无法恢复上次安装，请查看安装日志中的恢复位置。
chinesesimplified.CleanupFailed=安装已完成。残留恢复文件的位置见安装日志。

[Messages]
english.ExitSetupMessage=Exit NetFacet Setup?
chinesesimplified.ExitSetupMessage=退出 NetFacet 安装向导？
english.FinishedLabel=Open NetFacet from the Start menu.
chinesesimplified.FinishedLabel=可从开始菜单打开 NetFacet。
english.ConfirmUninstall=Remove %1 and its service? History, preferences and firewall rules will be kept.
chinesesimplified.ConfirmUninstall=是否卸载 %1 及其服务？流量历史、偏好和防火墙规则会保留。

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked
Name: "logintray"; Description: "{cm:LoginTray}"; Flags: unchecked; Check: CanConfigureLogin

[Files]
; Keep the early original-user probe first in the solid archive.
Source: "{#PayloadDir}\{#LaunchExe}"; DestDir: "{app}"; Flags: deleteafterinstall; Check: not WizardSilent
; The two program images belong to the SCM transaction below. Keep Inno's rollback
; from deleting an image while Windows is still running the corresponding service.
Source: "{#PayloadDir}\{#AppExe}"; Flags: dontcopy
Source: "{#PayloadDir}\{#ServiceExe}"; Flags: dontcopy
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "{#PayloadDir}\Third-Party Notices.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\crates\netfacet-app\assets\NetFacet.ico"; DestDir: "{app}"; Flags: ignoreversion

[Dirs]
Name: "{app}"; Flags: uninsalwaysuninstall

[Icons]
Name: "{commonprograms}\NetFacet"; Filename: "{app}\{#AppExe}"; WorkingDir: "{app}"; IconFilename: "{app}\NetFacet.ico"
Name: "{commondesktop}\NetFacet"; Filename: "{app}\{#AppExe}"; WorkingDir: "{app}"; IconFilename: "{app}\NetFacet.ico"; Tasks: desktopicon

[Run]
Filename: "{app}\{#LaunchExe}"; Parameters: "open"; WorkingDir: "{app}"; Description: "{cm:LaunchProgram,NetFacet}"; Flags: postinstall skipifsilent runasoriginaluser; Check: CanLaunch

[UninstallDelete]
Type: files; Name: "{app}\{#AppExe}"
Type: files; Name: "{app}\{#ServiceExe}"

[Code]
#include "Windows.iss"
#include "Transaction.iss"
