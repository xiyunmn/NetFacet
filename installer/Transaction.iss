const
  AppImage = '{#AppExe}';
  ServiceImage = '{#ServiceExe}';
  LaunchImage = '{#LaunchExe}';
  ServiceQuery = $0005;
  ServiceUpdate = $0037;
  ServiceRemove = $10035;
  ServiceCreate = $10037;
  UninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{6D466C98-3DD5-408B-95FA-64E4BE6BCCCC}_is1';

type
  TProgramChange = record
    Name, Digest, NewPath, OldPath, FinalPath: String;
    MovedOld, InstalledNew: Boolean;
  end;

var
  InstallMutex, Manager, Service, OldStartType: LongWord;
  Root, Recovery, InstalledRoot: String;
  App, Backend: TProgramChange;
  Existing, WasRunning, CreatedRoot, CreatedRecovery, ServiceCreated,
  ServiceWasTouched, StartTypeChanged, TransactionCommitted: Boolean;
  OriginalUserAvailable, LaunchAvailable, LoginFailed, CleanupFailed: Boolean;

function BeginExclusiveOperation: Boolean;
var
  Code: LongWord;
begin
  InstallMutex := WinCreateMutex(0, 1, 'Global\NetFacetSetupTransaction');
  Code := DLLGetLastError;
  Result := (InstallMutex <> 0) and (Code <> 183);
  if not Result then
  begin
    Log(Format('Could not acquire the NetFacet setup mutex (%d).', [Code]));
    if InstallMutex <> 0 then
      WinCloseHandle(InstallMutex);
    InstallMutex := 0;
    if Code = 183 then
      SuppressibleMsgBox(CustomMessage('AnotherSetup'), mbError, MB_OK, IDOK)
    else
      SuppressibleMsgBox(CustomMessage('OperationFailed'), mbError, MB_OK, IDOK);
  end;
end;

procedure OpenManager(Access: LongWord);
begin
  Manager := WinOpenManager(0, 0, Access);
  if Manager = 0 then
    FailWin('OpenSCManager', DLLGetLastError);
end;

procedure CloseOperation;
begin
  if Service <> 0 then
  begin
    WinCloseService(Service);
    Service := 0;
  end;
  if Manager <> 0 then
  begin
    WinCloseService(Manager);
    Manager := 0;
  end;
end;

function InstalledDirectory: String;
var
  Previous: String;
begin
  Previous := '';
  RegQueryStringValue(HKLM64, UninstallKey, 'InstallLocation', Previous);
  Previous := RemoveBackslashUnlessRoot(Previous);
  if Service <> 0 then
  begin
    Result := RegisteredDirectory(Service, OldStartType);
    if (Previous <> '') and (CompareText(Previous, Result) <> 0) then
      FailUser('Ownership', 'Uninstall directory differs from SCM: ' + Previous + ' / ' + Result);
  end
  else
    Result := Previous;
end;

procedure CheckNewDirectory(Path: String);
begin
  try
    ValidatePath(Path);
    if AttributesOf(Path) <> InvalidAttributes then
      FailUser('UnsafeDirectory', 'New installation directory already exists: ' + Path);
  except
    RaiseException(CustomMessage('UnsafeDirectory'));
  end;
end;

procedure CheckInstalledDirectory(Path: String);
begin
  try
    ValidatePath(Path);
    RequireTrustedRoot(Path);
  except
    RaiseException(CustomMessage('Ownership'));
  end;
end;

procedure CheckRegistrationAndDirectory;
var
  Current: String;
begin
  Current := InstalledDirectory;
  if Current <> '' then
  begin
    if CompareText(Root, Current) <> 0 then
      FailUser('MoveInstallation', 'Upgrade directory differs from the installed location: ' + Root + ' / ' + Current);
    CheckInstalledDirectory(Root);
  end
  else
    CheckNewDirectory(Root);
  if AttributesOf(Recovery) <> InvalidAttributes then
    FailUser('RollbackExists', 'Recovery files already exist: ' + Recovery);
  CheckProgramUnlocked(Root + '\' + AppImage, True);
  ProgramExists(Root + '\' + ServiceImage);
  // Reserve the launcher's transient path. Retain unrelated files.
  if AttributesOf(Root + '\' + LaunchImage) <> InvalidAttributes then
    FailUser('OperationFailed', 'Reserved launcher path already exists: ' + Root + '\' + LaunchImage);
  AttributesOf(Root + '\LICENSE.txt');
  AttributesOf(Root + '\Third-Party Notices.txt');
end;

procedure InitProgram(var Change: TProgramChange; Name, Digest: String);
begin
  Change.Name := Name;
  Change.Digest := Digest;
  Change.NewPath := Recovery + '\new-' + Name;
  Change.OldPath := Recovery + '\previous-' + Name;
  Change.FinalPath := Root + '\' + Name;
end;

procedure StageProgram(var Change: TProgramChange);
begin
  ExtractTemporaryFile(Change.Name);
  if not CopyFile(ExpandConstant('{tmp}\') + Change.Name, Change.NewPath, True) then
    FailUser('OperationFailed', 'Could not stage: ' + Change.NewPath);
  ProtectProgram(Change.NewPath);
  if CompareText(GetSHA256OfFile(Change.NewPath), Change.Digest) <> 0 then
    FailUser('OperationFailed', 'SHA-256 mismatch: ' + Change.NewPath);
end;

procedure MoveProgram(Source, Destination: String);
begin
  if not RenameFile(Source, Destination) then
    FailUser('OperationFailed', 'Could not move: ' + Source + ' -> ' + Destination);
end;

procedure PutProgram(var Change: TProgramChange);
begin
  if ProgramExists(Change.FinalPath) then
  begin
    MoveProgram(Change.FinalPath, Change.OldPath);
    Change.MovedOld := True;
  end;
  MoveProgram(Change.NewPath, Change.FinalPath);
  Change.InstalledNew := True;
end;

procedure RemoveFileIfPresent(Path: String);
begin
  if (AttributesOf(Path) <> InvalidAttributes) and not DeleteFile(Path) then
    FailUser('OperationFailed', 'Could not delete: ' + Path);
end;

procedure DiscardRecovery;
begin
  if not CreatedRecovery then
    Exit;
  RemoveFileIfPresent(App.NewPath);
  RemoveFileIfPresent(Backend.NewPath);
  RemoveFileIfPresent(App.OldPath);
  RemoveFileIfPresent(Backend.OldPath);
  if not RemoveDir(Recovery) then
    FailUser('OperationFailed', 'Could not remove recovery directory: ' + Recovery);
  CreatedRecovery := False;
end;

procedure RestoreProgram(var Change: TProgramChange);
begin
  if Change.InstalledNew then
    RemoveFileIfPresent(Change.FinalPath);
  if Change.MovedOld then
    MoveProgram(Change.OldPath, Change.FinalPath);
end;

procedure RestoreProgramsAndService;
begin
  if ServiceCreated or (Existing and Backend.InstalledNew) then
  begin
    StopOwnedService(Service);
    CheckProgramUnlocked(Backend.FinalPath, False);
  end;
  if ServiceCreated then
  begin
    if not WinDeleteService(Service) then
      FailWin('DeleteService', DLLGetLastError);
    WinCloseService(Service);
    Service := 0;
  end;
  RestoreProgram(Backend);
  RestoreProgram(App);
  if StartTypeChanged then
    SetStartType(Service, OldStartType);
  if Existing and ServiceWasTouched and WasRunning then
    StartOwnedService(Service);
  DiscardRecovery;
  if CreatedRoot and DirExists(Root) and not RemoveDir(Root) then
    Log('Retained a nonempty installation directory: ' + Root);
  Log('Restored the preceding program files and service state.');
end;

function InitializeSetup: Boolean;
begin
  Result := BeginExclusiveOperation;
  if not Result then
    Exit;
  try
    OpenManager(1);
    Service := ExistingService(Manager, ServiceQuery);
    InstalledRoot := InstalledDirectory;
  except
    Log(GetExceptionMessage);
    SuppressibleMsgBox(GetExceptionMessage, mbError, MB_OK, IDOK);
    Result := False;
  end;
  CloseOperation;
  if not Result then
  begin
    WinCloseHandle(InstallMutex);
    InstallMutex := 0;
  end;
end;

function DefaultInstallDirectory(Param: String): String;
begin
  Result := InstalledRoot;
  if Result = '' then
    Result := ExpandConstant('{commonpf64}\NetFacet');
end;

procedure InitializeWizard;
var
  ProbePath: String;
  ExitCode: Integer;
begin
  if WizardSilent then
    Exit;
  try
    ExtractTemporaryFile(LaunchImage);
    ProbePath := ExpandConstant('{tmp}');
    ExitCode := 0;
    OriginalUserAvailable := ExecAsOriginalUser(ProbePath + '\' + LaunchImage, 'probe', ProbePath,
      SW_HIDE, ewWaitUntilTerminated, ExitCode) and (ExitCode = 0);
    if not OriginalUserAvailable then
      Log(Format('Original-user sign-in option unavailable (%d).', [ExitCode]));
  except
    Log('Original-user sign-in option unavailable: ' + GetExceptionMessage);
  end;
end;

function CanConfigureLogin: Boolean;
begin
  Result := OriginalUserAvailable;
end;

function ShouldSkipPage(PageId: Integer): Boolean;
begin
  Result := (PageId = wpSelectDir) and (InstalledRoot <> '');
end;

function NextButtonClick(PageId: Integer): Boolean;
begin
  Result := True;
  if (PageId = wpSelectDir) and (InstalledRoot = '') then
  begin
    try
      CheckNewDirectory(WizardDirValue);
    except
      SuppressibleMsgBox(GetExceptionMessage, mbError, MB_OK, IDOK);
      Result := False;
    end;
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Root := ExpandConstant('{app}');
  Recovery := Root + '\.setup-rollback';
  Result := '';
  try
    OpenManager(1);
    Service := ExistingService(Manager, ServiceQuery);
    CheckRegistrationAndDirectory;
  except
    Result := GetExceptionMessage;
  end;
  CloseOperation;
end;

procedure InstallProgramsAndService;
begin
  OpenManager(3);
  Service := ExistingService(Manager, ServiceUpdate);
  CheckRegistrationAndDirectory;
  Existing := Service <> 0;
  if AttributesOf(Root) = InvalidAttributes then
  begin
    CreateProtectedDirectory(Root);
    CreatedRoot := True;
  end;
  InitProgram(App, AppImage, '{#AppDigest}');
  InitProgram(Backend, ServiceImage, '{#ServiceDigest}');
  CreateProtectedDirectory(Recovery);
  CreatedRecovery := True;
  StageProgram(App);
  StageProgram(Backend);
  if Existing then
  begin
    WasRunning := IsRunning(Service);
    ServiceWasTouched := True;
    StopOwnedService(Service);
  end;
  CheckProgramUnlocked(App.FinalPath, True);
  CheckProgramUnlocked(Backend.FinalPath, False);
  PutProgram(App);
  PutProgram(Backend);
  if not Existing then
  begin
    Service := WinCreateService(Manager, ServiceName, 'NetFacet Service', ServiceCreate,
      ServiceOwnProcess, ServiceAutoStart, 1, '"' + Backend.FinalPath + '"',
      0, 0, 0, 0, 0);
    if Service = 0 then
      FailWin('CreateService', DLLGetLastError);
    ServiceCreated := True;
  end
  else if OldStartType <> ServiceAutoStart then
  begin
    SetStartType(Service, ServiceAutoStart);
    StartTypeChanged := True;
  end;
  StartOwnedService(Service);
end;

function CanLaunch: Boolean;
begin
  Result := LaunchAvailable;
end;

procedure CurPageChanged(PageId: Integer);
begin
  if PageId <> wpFinished then
    Exit;
  if LoginFailed then
    WizardForm.FinishedLabel.Caption := CustomMessage('LoginFailed')
  else if CleanupFailed then
    WizardForm.FinishedLabel.Caption := CustomMessage('CleanupFailed')
  else if LaunchAvailable then
    WizardForm.FinishedLabel.Caption := '';
end;

procedure UpdateInteractiveUserAutostart;
var
  Sid, RunKey, Command, LegacyCommand, LoginCommand: String;
begin
  // HKCU after UAC may address the account that supplied admin credentials.
  Sid := InteractiveUserSid;
  if Sid = '' then
  begin
    Log('No interactive desktop user identified for sign-in entry maintenance.');
    Exit;
  end;
  RunKey := Sid + '\Software\Microsoft\Windows\CurrentVersion\Run';
  if not RegQueryStringValue(HKU64, RunKey, 'NetFacet', Command) then
    Exit;
  LegacyCommand := '"' + Root + '\' + AppImage + '"';
  LoginCommand := LegacyCommand + ' --autostart';
  if IsUninstaller then
  begin
    if (CompareText(Command, LegacyCommand) = 0) or (CompareText(Command, LoginCommand) = 0) then
      if not RegDeleteValue(HKU64, RunKey, 'NetFacet') then
        Log('Could not remove the interactive user''s NetFacet sign-in entry.');
  end
  else if CompareText(Command, LegacyCommand) = 0 then
  begin
    if not RegWriteStringValue(HKU64, RunKey, 'NetFacet', LoginCommand) then
    begin
      LoginFailed := True;
      Log('Could not upgrade the interactive user''s NetFacet sign-in entry.');
    end;
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  MessageText: String;
  ExitCode: Integer;
begin
  if CurStep = ssInstall then
  begin
    try
      InstallProgramsAndService;
    except
      MessageText := GetExceptionMessage;
      if CreatedRoot or CreatedRecovery then
      begin
        try
          RestoreProgramsAndService;
        except
          Log('Recovery failed in ' + Recovery + ': ' + GetExceptionMessage);
          MessageText := CustomMessage('RollbackFailed');
        end;
        // This failure already attempted recovery. DeinitializeSetup handles later Inno failures.
        CreatedRoot := False;
        CreatedRecovery := False;
      end;
      RaiseException(MessageText);
    end;
  end
  else if CurStep = ssPostInstall then
  begin
    TransactionCommitted := True;
    try
      DiscardRecovery;
    except
      Log('Recovery cleanup failed in ' + Recovery + ': ' + GetExceptionMessage);
      CleanupFailed := True;
    end;
    if Existing then
      UpdateInteractiveUserAutostart;
    if not WizardSilent then
    begin
      try
        ExitCode := 0;
        LaunchAvailable := ExecAsOriginalUser(Root + '\' + LaunchImage, 'probe', Root,
          SW_HIDE, ewWaitUntilTerminated, ExitCode) and (ExitCode = 0);
        if not LaunchAvailable then
          Log(Format('Normal-user launch unavailable (%d).', [ExitCode]));
      except
        Log('Normal-user launch unavailable: ' + GetExceptionMessage);
      end;
      if OriginalUserAvailable and WizardIsTaskSelected('logintray') then
      begin
        LoginFailed := True;
        if LaunchAvailable then
        begin
          try
            ExitCode := 0;
            LoginFailed := not ExecAsOriginalUser(Root + '\' + LaunchImage, 'register', Root,
              SW_HIDE, ewWaitUntilTerminated, ExitCode) or (ExitCode <> 0);
            if LoginFailed then
              Log(Format('Could not enable sign-in startup (%d).', [ExitCode]));
          except
            Log('Could not enable sign-in startup: ' + GetExceptionMessage);
          end;
        end;
      end;
    end;
  end;
end;

procedure DeinitializeSetup;
begin
  if not TransactionCommitted and (CreatedRoot or CreatedRecovery) then
  begin
    try
      RestoreProgramsAndService;
    except
      Log('Recovery failed in ' + Recovery + ': ' + GetExceptionMessage);
      SuppressibleMsgBox(CustomMessage('RollbackFailed'), mbError, MB_OK, IDOK);
    end;
  end;
  CloseOperation;
  if InstallMutex <> 0 then
    WinCloseHandle(InstallMutex);
end;

function InitializeUninstall: Boolean;
begin
  Result := BeginExclusiveOperation;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Current, MessageText: String;
begin
  if CurUninstallStep = usPostUninstall then
    UpdateInteractiveUserAutostart;
  if CurUninstallStep <> usUninstall then
    Exit;
  Root := ExpandConstant('{app}');
  CheckInstalledDirectory(Root);
  CheckProgramUnlocked(Root + '\' + AppImage, True);
  ProgramExists(Root + '\' + ServiceImage);

  OpenManager(1);
  Service := ExistingService(Manager, ServiceRemove);
  if Service = 0 then
    Exit;
  Current := RegisteredDirectory(Service, OldStartType);
  if CompareText(Root, Current) <> 0 then
    FailUser('Ownership', 'Uninstall directory differs from SCM: ' + Root + ' / ' + Current);
  WasRunning := IsRunning(Service);
  try
    StopOwnedService(Service);
    CheckProgramUnlocked(Root + '\' + ServiceImage, False);
    if not WinDeleteService(Service) then
      FailWin('DeleteService', DLLGetLastError);
  except
    MessageText := GetExceptionMessage;
    if WasRunning then
    begin
      try
        StartOwnedService(Service);
      except
        Log('Could not restore service state: ' + GetExceptionMessage);
        MessageText := CustomMessage('RollbackFailed');
      end;
    end;
    RaiseException(MessageText);
  end;
  CloseOperation;
end;

procedure DeinitializeUninstall;
begin
  CloseOperation;
  if InstallMutex <> 0 then
    WinCloseHandle(InstallMutex);
end;
