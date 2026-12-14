; Prostor's installer (from Arke's) (Inno Setup 6.7.4 or later; 6.6 brought dark mode).
;
;   iscc /DAppVersion=0.1.20 /DArch=x64 /DSourceExe=..\prostor.exe /O..\dist installer\prostor.iss
;
; `cargo xtask build` runs this when Inno Setup is installed. It installs for the current user by
; default (%LOCALAPPDATA%\Programs\Prostor, no administrator approval); the first dialog also offers
; "all users" (Program Files). Besides the files it only writes the uninstall entry Windows lists
; under Settings > Apps, and for all users Arke's COM class (see [Registry]).
;
; Arke's own updater runs a newer setup with /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
; /NOREDIRECTIONGUARD, and /LAUNCH to start Arke again when it is done (with /BACKGROUND: in the
; background, no window). Without /LAUNCH (Arke was quit) nothing starts; the next start is the new
; version.
;
; RedirectionGuard (#406): Inno Setup 6.7.0 and later turn on this Windows mitigation for Setup,
; and a process with it can't follow junctions a standard user made (Scoop's `current`: os error
; 448). 6.7.0 to 6.7.3 pass it on to the Arke started by [Run], and so does 6.7.4 when Setup didn't
; have to ask for elevation, as in a per-user install; Arke then starts itself again through the
; desktop shell (crates/app/src/platform/windows/redirection_guard.rs). An update is per-user and
; silent, so the updater turns the mitigation off for it (/NOREDIRECTIONGUARD); an install started
; by hand keeps it.
; Uninstalling runs `arke.exe --uninstall --quiet` first, which undoes what Arke changed itself
; (the search service, "Open folders in Arke", saved passwords, its data folders). Settings are
; kept or removed as asked; /KEEPSETTINGS or /REMOVESETTINGS answer for the in-app "Remove Arke".

; 6.7.0 to 6.7.3 pass RedirectionGuard on to the programs [Run] starts (see above).
; 6.7.0 to 6.7.3 pass RedirectionGuard on to the program [Run] starts, as 6.7.4 does for a
; per-user install; Prostor starts itself again through the desktop shell then (see above), so
; any 6.6 or later builds a working setup (6.6 brought the dark wizard).
#if Ver < EncodeVer(6,6,0)
  #error Inno Setup 6.6 or later is needed
#endif

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef Arch
  #define Arch "x64"
#endif
; Previews only: /DWizardMode=light or dark; releases follow Windows (dynamic).
#ifndef WizardMode
  #define WizardMode "dynamic"
#endif
#ifndef SourceExe
  #error Pass /DSourceExe=<path to prostor.exe>
#endif
#if Arch == "arm64"
  #define ArchSuffix "-arm64"
  #define ArchAllowed "arm64"
#else
  #define ArchSuffix ""
  #define ArchAllowed "x64compatible"
#endif

[Setup]
AppId={{CE1CED47-0BA7-4B5A-95B5-8FEDBD83AFE2}
AppName=Prostor
AppVersion={#AppVersion}
AppVerName=Prostor {#AppVersion}
AppPublisher=Artur and Claude
AppPublisherURL=https://github.com/skin4ik123/Arke/tree/claude/shell
AppSupportURL=https://github.com/skin4ik123/Arke/tree/claude/shell
VersionInfoVersion={#Copy(AppVersion, 1, Pos("-", AppVersion + "-") - 1)}
VersionInfoProductName=Prostor
VersionInfoDescription=Prostor setup
DefaultDirName={autopf}\Prostor
DisableProgramGroupPage=yes
DisableReadyPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed={#ArchAllowed}
ArchitecturesInstallIn64BitMode={#ArchAllowed}
MinVersion=10.0.17763
OutputBaseFilename=prostor-{#AppVersion}{#ArchSuffix}-setup
SetupIconFile=..\crates\app\assets\brand\prostor.ico
UninstallDisplayIcon={app}\prostor.exe
UninstallDisplayName=Prostor
WizardStyle=modern {#WizardMode}
WizardSizePercent=100
WizardImageFile=wizard-100.bmp,wizard-125.bmp,wizard-150.bmp,wizard-175.bmp,wizard-200.bmp
WizardSmallImageFile=wizard-small-100.bmp,wizard-small-125.bmp,wizard-small-150.bmp,wizard-small-175.bmp,wizard-small-200.bmp
; Dynamic mode takes separate images for dark; the transparent ones work on both backgrounds.
WizardImageFileDynamicDark=wizard-100.bmp,wizard-125.bmp,wizard-150.bmp,wizard-175.bmp,wizard-200.bmp
WizardSmallImageFileDynamicDark=wizard-small-100.bmp,wizard-small-125.bmp,wizard-small-150.bmp,wizard-small-175.bmp,wizard-small-200.bmp
WizardImageAlphaFormat=defined
WizardImageStretch=no
WizardImageBackColor=$fbfbfb
WizardImageBackColorDynamicDark=$272727
Compression=lzma2/max
SolidCompression=yes
; Arke is asked to quit first (PrepareToInstall); whatever is left is closed by Windows.
CloseApplications=force
CloseApplicationsFilter=prostor.exe
RestartApplications=no

; Traditional and Simplified Chinese when this Inno Setup has them (they ship as unofficial
; translations in some versions).
#define ZhTw FileExists(CompilerPath + "Languages\ChineseTraditional.isl")
#define ZhCn FileExists(CompilerPath + "Languages\ChineseSimplified.isl")

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "ru"; MessagesFile: "compiler:Languages\Russian.isl"
#if ZhTw
Name: "zhtw"; MessagesFile: "compiler:Languages\ChineseTraditional.isl"
#endif
#if ZhCn
Name: "zhcn"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
#endif

[Messages]
; The tasks page starts the install (no Ready page), and its button says so.
en.SelectTasksLabel2=Select the additional tasks you would like Setup to perform while installing [name], then click Install.
ru.SelectTasksLabel2=Выберите дополнительные задачи, которые нужно выполнить при установке [name], и нажмите «Установить».

[CustomMessages]
en.KeepSettings=Keep your Prostor settings, pinned folders and workspaces for next time?
ru.KeepSettings=Сохранить настройки Простора, закреплённые папки и рабочие области на будущее?
en.ShortcutName=Prostor
ru.ShortcutName=Простор
#if ZhTw
zhtw.KeepSettings=要保留 Prostor 的設定、釘選的資料夾和工作區，下次安裝時繼續使用嗎？
#endif
#if ZhCn
zhcn.KeepSettings=要保留 Prostor 的设置、固定的文件夹和工作区，下次安装时继续使用吗？
#endif

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "prostor.exe"; Flags: ignoreversion
#ifdef UnrarExe
; UnRAR beside it (installer/unrar/README.md): RAR opens with nothing installed first. A program
; of its own, under its own license, which lets any package carry it.
Source: "{#UnrarExe}"; DestDir: "{app}"; DestName: "unrar.exe"; Flags: ignoreversion
Source: "unrar\license.txt"; DestDir: "{app}"; DestName: "unrar-license.txt"; Flags: ignoreversion
#endif

[Icons]
; The installed copy's AppUserModelID (`crates/platform/src/windows/app_id.rs`): pinned from
; these, Arke shares the taskbar button of its windows (#589).
Name: "{autoprograms}\{cm:ShortcutName}"; Filename: "{app}\prostor.exe"; AppUserModelID: "ArturAndClaude.Prostor"
Name: "{autodesktop}\{cm:ShortcutName}"; Filename: "{app}\prostor.exe"; AppUserModelID: "ArturAndClaude.Prostor"; Tasks: desktopicon

[Registry]
; All users only (#451): "Open folders in Arke" points folders at Arke's COM class from HKCU, but a
; program running as administrator doesn't read per-user COM classes, so it got "Class not
; registered". The class in HKLM lets it reach Arke; RunAs "Interactive User" makes COM start
; arke.exe as the signed-in user, never as administrator. On its own (the setting off) nothing uses
; it. Uninstalling deletes both keys.
Root: HKLM; Subkey: "Software\Classes\CLSID\{{681A8A85-5893-4FFC-8138-9DF50482B318}"; ValueType: string; ValueName: ""; ValueData: "Prostor"; Flags: uninsdeletekey; Check: IsAdminInstallMode
Root: HKLM; Subkey: "Software\Classes\CLSID\{{681A8A85-5893-4FFC-8138-9DF50482B318}"; ValueType: string; ValueName: "AppID"; ValueData: "{{681A8A85-5893-4FFC-8138-9DF50482B318}"; Check: IsAdminInstallMode
Root: HKLM; Subkey: "Software\Classes\CLSID\{{681A8A85-5893-4FFC-8138-9DF50482B318}\LocalServer32"; ValueType: string; ValueName: ""; ValueData: """{app}\prostor.exe"""; Check: IsAdminInstallMode
Root: HKLM; Subkey: "Software\Classes\AppID\{{681A8A85-5893-4FFC-8138-9DF50482B318}"; ValueType: string; ValueName: "RunAs"; ValueData: "Interactive User"; Flags: uninsdeletekey; Check: IsAdminInstallMode

[Run]
; Each Arke started here says so (`--from-setup`, and 0 in `--after-update 0`): it starts itself
; again through the desktop shell, or the programs it opens stay tied to Setup (#414).
Filename: "{app}\prostor.exe"; Parameters: "--from-setup"; Description: "{cm:LaunchProgram,Prostor}"; Flags: nowait postinstall skipifsilent runasoriginaluser
; After an update Arke reopens the tabs that were open (`--after-update`; 0: the old process is
; already gone, there is nothing to wait for).
Filename: "{app}\prostor.exe"; Parameters: "--after-update 0"; Check: LaunchAfterUpdate; Flags: nowait runasoriginaluser
; Updated while Arke ran in the background with no window open: back in the background.
Filename: "{app}\prostor.exe"; Parameters: "--from-setup --background"; Check: LaunchInBackground; Flags: nowait runasoriginaluser
; Updated silently by hand (no /LAUNCH) while it ran: started again in the background, or the
; desktop and taskbar would be Windows' until the next sign-in.
Filename: "{app}\prostor.exe"; Parameters: "--from-setup --background"; Check: RestartAfterUpdate; Flags: nowait runasoriginaluser

[Code]
var
  KeepSettings: Boolean;
  { Prostor ran when the update closed it. }
  WasRunning: Boolean;

function HasParam(Name: String): Boolean;
begin
  Result := Pos(Uppercase(Name), Uppercase(GetCmdTail)) > 0;
end;

{ Arke's updater passes /LAUNCH so the new version starts when the silent update is done. }
function LaunchAfterUpdate: Boolean;
begin
  Result := WizardSilent and HasParam('/LAUNCH') and not HasParam('/BACKGROUND');
end;

{ /LAUNCH /BACKGROUND: Arke ran in the background with no window, and goes back to that. }
function LaunchInBackground: Boolean;
begin
  Result := WizardSilent and HasParam('/LAUNCH') and HasParam('/BACKGROUND');
end;

{ A silent update without /LAUNCH closed a running Prostor: start it again in the background. }
function RestartAfterUpdate: Boolean;
begin
  Result := WasRunning and WizardSilent and not HasParam('/LAUNCH');
end;

{ Without the Ready page, the page before it starts the install: say so on its button. }
procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = wpSelectTasks then
    WizardForm.NextButton.Caption := SetupMessage(msgButtonInstall);
end;

{ Ask a running Arke to quit before its exe is replaced. Nothing happens when none is running. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  Result := '';
  if FileExists(ExpandConstant('{app}\prostor.exe')) then
  begin
    { Whether it runs, asked before it quits (find exits with 0 when the name is listed). }
    WasRunning := Exec(ExpandConstant('{cmd}'), '/C tasklist /FI "IMAGENAME eq prostor.exe" /NH | find /I "prostor.exe"', '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 0);
    { Returns once Arke is gone (up to 30 s: its desktop puts the icons back first); whatever is
      left is closed by Windows. }
    Exec(ExpandConstant('{app}\prostor.exe'), '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Params: String;
  Code, I: Integer;
begin
  if CurUninstallStep = usUninstall then
  begin
    if HasParam('/KEEPSETTINGS') then
      KeepSettings := True
    else if HasParam('/REMOVESETTINGS') then
      KeepSettings := False
    else if UninstallSilent then
      KeepSettings := True
    else
      KeepSettings := MsgBox(CustomMessage('KeepSettings'), mbConfirmation, MB_YESNO) = IDYES;
    Params := '--uninstall --quiet';
    if KeepSettings then
      Params := Params + ' --keep-settings';
    Exec(ExpandConstant('{app}\prostor.exe'), Params, '', SW_HIDE, ewWaitUntilTerminated, Code);
    { Arke has quit, but Windows may hold its exe a moment longer: wait until it can go. }
    for I := 1 to 30 do
    begin
      if not FileExists(ExpandConstant('{app}\prostor.exe')) then
        Break;
      if DeleteFile(ExpandConstant('{app}\prostor.exe')) then
        Break;
      Sleep(500);
    end;
  end;
end;
