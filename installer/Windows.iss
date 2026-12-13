const
  ServiceName = 'NetFacetService';
  ServiceStopped = 1;
  ServiceStartPending = 2;
  ServiceStopPending = 3;
  ServiceRunning = 4;
  ServiceOwnProcess = $10;
  ServiceAutoStart = 2;
  ServiceNoChange = $FFFFFFFF;
  InvalidAttributes = $FFFFFFFF;
  DirectoryAttribute = $10;
  ReparseAttribute = $400;
  ErrorFileNotFound = 2;
  ErrorPathNotFound = 3;
  ErrorServiceMissing = 1060;
  OwnerAndDacl = 5;
  ReplaceAccess = $500D0040;

  // SDDL used by scripts/service.ps1, including Windows' normalized RX masks.
  InstallDirectorySD = 'O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;BU)';
  ProtectedDirectoryAcl = '(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)';
  InheritedImageSD = 'O:BAD:AI(A;ID;FA;;;SY)(A;ID;FA;;;BA)(A;ID;0x1200a9;;;BU)';
  ProgramImageSD = 'O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;0x1200a9;;;BU)';

type
  // Inno Setup 6 uses a 32-bit runtime, even in 64-bit installation mode.
  TSecurityAttributes = record
    Size, Descriptor, InheritHandle: LongWord;
  end;

  TServiceConfig = record
    ServiceType, StartType, ErrorControl, BinaryPath, LoadOrderGroup,
    TagId, Dependencies, Account, DisplayName: LongWord;
  end;

  TServiceStatus = record
    ServiceType, CurrentState, ControlsAccepted, Win32ExitCode,
    ServiceSpecificExitCode, CheckPoint, WaitHint: LongWord;
  end;

  TAclSize = record
    AceCount, BytesInUse, BytesFree: LongWord;
  end;

  TAceHeader = record
    AceType, Flags: Byte;
    Size: Word;
    Mask: LongWord;
  end;

  TAttributeTag = record
    Attributes, ReparseTag: LongWord;
  end;

function WinAttributes(Path: String): LongWord;
  external 'GetFileAttributesW@kernel32.dll stdcall';
function WinOpenFile(Path: String; DesiredAccess, ShareMode, Security,
  Disposition, Flags, TemplateFile: LongWord): LongWord;
  external 'CreateFileW@kernel32.dll stdcall';
function WinDriveType(Path: String): LongWord;
  external 'GetDriveTypeW@kernel32.dll stdcall';
function WinFinalPath(Handle: LongWord; Path: String; Count, Flags: LongWord): LongWord;
  external 'GetFinalPathNameByHandleW@kernel32.dll stdcall';
function WinGetAttributeTag(Handle, InfoClass: LongWord; var Info: TAttributeTag;
  Size: LongWord): Boolean;
  external 'GetFileInformationByHandleEx@kernel32.dll stdcall';
function WinCreateDir(Path: String; var Attributes: TSecurityAttributes): Boolean;
  external 'CreateDirectoryW@kernel32.dll stdcall';
function WinCloseHandle(Handle: LongWord): Boolean;
  external 'CloseHandle@kernel32.dll stdcall';
function WinCreateMutex(Attributes, Owned: LongWord; Name: String): LongWord;
  external 'CreateMutexW@kernel32.dll stdcall';
function WinShellWindow: LongWord;
  external 'GetShellWindow@user32.dll stdcall';
function WinWindowProcess(Window: LongWord; var ProcessId: LongWord): LongWord;
  external 'GetWindowThreadProcessId@user32.dll stdcall';
function WinOpenProcess(Access, InheritHandle, ProcessId: LongWord): LongWord;
  external 'OpenProcess@kernel32.dll stdcall';
function WinOpenToken(Process, Access: LongWord; var Token: LongWord): Boolean;
  external 'OpenProcessToken@advapi32.dll stdcall';
function WinTokenInfo(Token, InfoClass: LongWord; Buffer: AnsiString;
  Size: LongWord; var Required: LongWord): Boolean;
  external 'GetTokenInformation@advapi32.dll stdcall';
function WinSidToText(Sid: LongWord; var SidText: LongWord): Boolean;
  external 'ConvertSidToStringSidW@advapi32.dll stdcall';
function WinFree(Pointer: LongWord): LongWord;
  external 'LocalFree@kernel32.dll stdcall';
function WinWideLength(Pointer: LongWord): Integer;
  external 'lstrlenW@kernel32.dll stdcall';
function WinCopyWide(Dest: String; Source: LongWord; MaxChars: Integer): LongWord;
  external 'lstrcpynW@kernel32.dll stdcall';
function WinGetSecurity(Handle, ObjectType, Info, Owner, Group, Dacl, Sacl: LongWord;
  var Descriptor: LongWord): LongWord;
  external 'GetSecurityInfo@advapi32.dll stdcall';
function WinGetOwner(Descriptor: LongWord; var Owner, Defaulted: LongWord): Boolean;
  external 'GetSecurityDescriptorOwner@advapi32.dll stdcall';
function WinGetDacl(Descriptor: LongWord; var Present, Dacl, Defaulted: LongWord): Boolean;
  external 'GetSecurityDescriptorDacl@advapi32.dll stdcall';
function WinGetAclSize(Dacl: LongWord; var Info: TAclSize; Size, InfoClass: LongWord): Boolean;
  external 'GetAclInformation@advapi32.dll stdcall';
function WinGetAce(Dacl, Index: LongWord; var Ace: LongWord): Boolean;
  external 'GetAce@advapi32.dll stdcall';
procedure WinReadAce(var Header: TAceHeader; Ace, Size: LongWord);
  external 'RtlMoveMemory@kernel32.dll stdcall';
function WinSecurityToText(Descriptor, Revision, Info: LongWord;
  var Sddl: LongWord; Length: LongWord): Boolean;
  external 'ConvertSecurityDescriptorToStringSecurityDescriptorW@advapi32.dll stdcall';
function WinTextToSecurity(Sddl: String; Revision: LongWord;
  var Descriptor: LongWord; Size: LongWord): Boolean;
  external 'ConvertStringSecurityDescriptorToSecurityDescriptorW@advapi32.dll stdcall';
function WinSetSecurity(Path: String; Info, Descriptor: LongWord): Boolean;
  external 'SetFileSecurityW@advapi32.dll stdcall';

function WinOpenManager(Machine, Database, Access: LongWord): LongWord;
  external 'OpenSCManagerW@advapi32.dll stdcall';
function WinOpenService(Manager: LongWord; Name: String; Access: LongWord): LongWord;
  external 'OpenServiceW@advapi32.dll stdcall';
function WinCloseService(Handle: LongWord): Boolean;
  external 'CloseServiceHandle@advapi32.dll stdcall';
function WinQueryConfig(Service: LongWord; var Config: TServiceConfig;
  Size: LongWord; var Required: LongWord): Boolean;
  external 'QueryServiceConfigW@advapi32.dll stdcall';
function WinQueryConfigBuffer(Service: LongWord; Buffer: AnsiString;
  Size: LongWord; var Required: LongWord): Boolean;
  external 'QueryServiceConfigW@advapi32.dll stdcall';
procedure WinReadConfig(var Config: TServiceConfig; Buffer: AnsiString; Size: LongWord);
  external 'RtlMoveMemory@kernel32.dll stdcall';
procedure WinReadPointer(var Value: LongWord; Buffer: AnsiString; Size: LongWord);
  external 'RtlMoveMemory@kernel32.dll stdcall';
function WinQueryStatus(Service: LongWord; var Status: TServiceStatus): Boolean;
  external 'QueryServiceStatus@advapi32.dll stdcall';
function WinStopService(Service, Control: LongWord; var Status: TServiceStatus): Boolean;
  external 'ControlService@advapi32.dll stdcall';
function WinStartService(Service, ArgCount, Args: LongWord): Boolean;
  external 'StartServiceW@advapi32.dll stdcall';
function WinChangeService(Service, TypeValue, StartType, ErrorControl, BinaryPath,
  LoadOrderGroup, TagId, Dependencies, Account, Password, DisplayName: LongWord): Boolean;
  external 'ChangeServiceConfigW@advapi32.dll stdcall';
function WinCreateService(Manager: LongWord; Name, DisplayName: String;
  Access, TypeValue, StartType, ErrorControl: LongWord; BinaryPath: String;
  LoadOrderGroup, TagId, Dependencies, Account, Password: LongWord): LongWord;
  external 'CreateServiceW@advapi32.dll stdcall';
function WinDeleteService(Service: LongWord): Boolean;
  external 'DeleteService@advapi32.dll stdcall';
function WinTickCount: Int64;
  external 'GetTickCount64@kernel32.dll stdcall';

procedure FailUser(MessageId, Detail: String);
begin
  Log(Detail);
  RaiseException(CustomMessage(MessageId));
end;

procedure FailWin(Operation: String; Code: LongWord);
begin
  FailUser('OperationFailed', Format('%s (%d): %s', [Operation, Code, SysErrorMessage(Code)]));
end;

function ReadWide(Pointer: LongWord): String;
var
  Length: Integer;
begin
  Result := '';
  if Pointer <> 0 then
  begin
    Length := WinWideLength(Pointer);
    SetLength(Result, Length);
    if Length > 0 then
      WinCopyWide(Result, Pointer, Length + 1);
  end;
end;

function InteractiveUserSid: String;
var
  Window, ProcessId, Process, Token, Required, Sid, SidText: LongWord;
  Buffer: AnsiString;
begin
  Result := '';
  Window := WinShellWindow;
  if (Window = 0) or (WinWindowProcess(Window, ProcessId) = 0) then
    Exit;
  Process := WinOpenProcess($1000, 0, ProcessId);
  if Process = 0 then
    Exit;
  try
    if not WinOpenToken(Process, 8, Token) then
      Exit;
    try
      Buffer := '';
      WinTokenInfo(Token, 1, Buffer, 0, Required);
      if Required = 0 then
        Exit;
      SetLength(Buffer, Required);
      if not WinTokenInfo(Token, 1, Buffer, Required, Required) then
        Exit;
      WinReadPointer(Sid, Buffer, 4);
      if WinSidToText(Sid, SidText) then
      begin
        try
          Result := ReadWide(SidText);
        finally
          WinFree(SidText);
        end;
      end;
    finally
      WinCloseHandle(Token);
    end;
  finally
    WinCloseHandle(Process);
  end;
end;

function ReadProtection(Path: String): LongWord;
var
  Handle, Code: LongWord;
  Info: TAttributeTag;
begin
  // Read the ACL on the exact object opened without following a reparse point.
  Handle := WinOpenFile(Path, $20080, 7, 0, 3, $02200000, 0);
  if Handle = InvalidAttributes then
    FailWin('Open security descriptor: ' + Path, DLLGetLastError);
  try
    if not WinGetAttributeTag(Handle, 9, Info, 8) then
      FailWin('GetFileInformationByHandleEx: ' + Path, DLLGetLastError);
    if (Info.Attributes and ReparseAttribute) <> 0 then
      FailUser('Ownership', 'Reparse point: ' + Path);
    Code := WinGetSecurity(Handle, 1, OwnerAndDacl, 0, 0, 0, 0, Result);
    if Code <> 0 then
      FailWin('GetSecurityInfo: ' + Path, Code);
  finally
    WinCloseHandle(Handle);
  end;
end;

function ReadSecurity(Path: String): String;
var
  Descriptor, Sddl: LongWord;
begin
  Descriptor := ReadProtection(Path);
  try
    if not WinSecurityToText(Descriptor, 1, OwnerAndDacl, Sddl, 0) then
      FailWin(Path, DLLGetLastError);
    try
      Result := ReadWide(Sddl);
      // Windows may also mark a protected DACL as auto-inherited.
      if Copy(Result, 1, 9) = 'O:BAD:PAI' then
        Delete(Result, 8, 2);
    finally
      WinFree(Sddl);
    end;
  finally
    WinFree(Descriptor);
  end;
end;

function PrivilegedSid(Sid: LongWord): Boolean;
var
  SidText: LongWord;
  Value: String;
begin
  Result := False;
  if (Sid = 0) or not WinSidToText(Sid, SidText) then
    Exit;
  try
    Value := ReadWide(SidText);
    Result := (Value = 'S-1-5-18') or (Value = 'S-1-5-32-544') or
      (Value = 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464');
  finally
    WinFree(SidText);
  end;
end;

function ProtectedAncestor(Path: String): Boolean;
var
  Descriptor, Owner, Defaulted, Present, Dacl, Ace, Index, Forbidden: LongWord;
  Info: TAclSize;
  Header: TAceHeader;
begin
  Result := False;
  Forbidden := ReplaceAccess;
  // ValidatePath accepts canonical DOS paths only. The filesystem cannot rename its root.
  if Length(Path) = 3 then
    Forbidden := Forbidden and not $10000;
  Descriptor := ReadProtection(Path);
  try
    if not WinGetOwner(Descriptor, Owner, Defaulted) or not PrivilegedSid(Owner) or
      not WinGetDacl(Descriptor, Present, Dacl, Defaulted) or (Present = 0) or (Dacl = 0) then
      Exit;
    if not WinGetAclSize(Dacl, Info, 12, 2) then
      FailWin('GetAclInformation: ' + Path, DLLGetLastError);
    Index := 0;
    while Index < Info.AceCount do
    begin
      if not WinGetAce(Dacl, Index, Ace) then
        FailWin('GetAce: ' + Path, DLLGetLastError);
      WinReadAce(Header, Ace, 8);
      // Match security.rs. Inherit-only templates grant no access to this directory.
      if (Header.Flags and 8) = 0 then
      begin
        if (Header.AceType = 5) or (Header.AceType = 9) or (Header.AceType = 11) then
          Exit;
        if (Header.AceType = 0) and ((Header.Mask and Forbidden) <> 0) and
          not PrivilegedSid(Ace + 8) then
          Exit;
      end;
      Index := Index + 1;
    end;
    Result := True;
  finally
    WinFree(Descriptor);
  end;
end;

function AttributesOf(Path: String): LongWord;
var
  Code: LongWord;
begin
  Result := WinAttributes(Path);
  if Result = InvalidAttributes then
  begin
    Code := DLLGetLastError;
    if (Code <> ErrorFileNotFound) and (Code <> ErrorPathNotFound) then
      FailWin(Path, Code);
  end
  else if (Result and ReparseAttribute) <> 0 then
    FailUser('Ownership', 'Reparse point: ' + Path);
end;

procedure RequireTrustedRoot(Root: String);
var
  Security, Acl: String;
  Attributes: LongWord;
begin
  Attributes := AttributesOf(Root);
  if (Attributes = InvalidAttributes) or ((Attributes and DirectoryAttribute) = 0) then
    FailUser('Ownership', 'Missing or invalid installation directory: ' + Root);
  Security := ReadSecurity(Root);
  // The ACL must be protected and have the expected ACEs.
  Acl := Copy(Security, 8, Length(Security));
  if (Copy(Security, 1, 7) <> 'O:BAD:P') or
    ((Acl <> ProtectedDirectoryAcl + '(A;OICI;0x1200a9;;;BU)') and
     (Acl <> ProtectedDirectoryAcl + '(A;;0x1200a9;;;BU)(A;OICIIO;GXGR;;;BU)')) then
    FailUser('Ownership', 'Unexpected installation directory ACL: ' + Root + ' ' + Security);
end;

function AbsoluteLocalDirectory(Path: String): Boolean;
var
  I: Integer;
begin
  Result := False;
  if (Length(Path) <= 3) or (Copy(Path, 2, 2) <> ':\') or
    (Pos(Uppercase(Copy(Path, 1, 1)), 'ABCDEFGHIJKLMNOPQRSTUVWXYZ') = 0) then
    Exit;
  for I := 4 to Length(Path) do
  begin
    if (Path[I] < #32) or (Pos(Path[I], ':/*?<>|"') > 0) then
      Exit;
    if (Path[I - 1] = '\') and (Path[I] = '\') then
      Exit;
    if ((Path[I] = ' ') or (Path[I] = '.')) and
      ((I = Length(Path)) or (Path[I + 1] = '\')) then
      Exit;
  end;
  Result := Path[Length(Path)] <> '\';
end;

procedure RequireCanonicalDirectory(Path: String);
var
  Handle, Count: LongWord;
  FinalPath: String;
begin
  Handle := WinOpenFile(Path, $80, 7, 0, 3, $02000000, 0);
  if Handle = InvalidAttributes then
    FailWin('CreateFile: ' + Path, DLLGetLastError);
  try
    SetLength(FinalPath, 32768);
    Count := WinFinalPath(Handle, FinalPath, Length(FinalPath), 0);
    if Count = 0 then
      FailWin('GetFinalPathNameByHandle: ' + Path, DLLGetLastError);
    if Count >= Length(FinalPath) then
      FailUser('UnsafeDirectory', 'Resolved path exceeds Windows path limit: ' + Path);
    SetLength(FinalPath, Count);
    if CompareText(FinalPath, '\\?\' + Path) <> 0 then
      FailUser('UnsafeDirectory', 'Directory alias: ' + Path + ' resolves to ' + FinalPath);
  finally
    WinCloseHandle(Handle);
  end;
end;

procedure ValidateAncestors(Path: String);
var
  Attributes: LongWord;
begin
  // Check top-down so each subsequent pathname is reached through trusted ancestors.
  if Length(Path) > 3 then
    ValidateAncestors(ExtractFileDir(Path));
  Attributes := AttributesOf(Path);
  if (Attributes = InvalidAttributes) or ((Attributes and DirectoryAttribute) = 0) then
    FailUser('UnsafeDirectory', 'Parent directory is missing: ' + Path);
  if not ProtectedAncestor(Path) then
    FailUser('UnsafeDirectory', 'Parent ownership or ACL allows replacement: ' + Path);
end;

procedure ValidatePath(Root: String);
var
  Parent: String;
begin
  if not AbsoluteLocalDirectory(Root) or (WinDriveType(Copy(Root, 1, 3)) <> 3) then
    FailUser('UnsafeDirectory', 'Expected a directory on a local fixed drive: ' + Root);
  Parent := ExtractFileDir(Root);
  ValidateAncestors(Parent);
  RequireCanonicalDirectory(Parent);
  if AttributesOf(Root) <> InvalidAttributes then
    RequireCanonicalDirectory(Root);
end;

function ProgramExists(Path: String): Boolean;
var
  Attributes: LongWord;
  Security: String;
begin
  Attributes := AttributesOf(Path);
  Result := Attributes <> InvalidAttributes;
  if Result then
  begin
    if (Attributes and DirectoryAttribute) <> 0 then
      FailUser('Ownership', 'Expected a program file: ' + Path);
    Security := ReadSecurity(Path);
    if (Security <> InheritedImageSD) and (Security <> ProgramImageSD) then
      FailUser('Ownership', 'Unexpected program ACL: ' + Path + ' ' + Security);
  end;
end;

procedure CheckProgramUnlocked(Path: String; App: Boolean);
var
  Handle, ErrorCode: LongWord;
  Deadline: Int64;
begin
  if not ProgramExists(Path) then
    Exit;
  Deadline := WinTickCount + 5000;
  repeat
    // Request write access without writing. Windows denies this for a mapped EXE.
    Handle := WinOpenFile(Path, $40000000, 0, 0, 3, 0, 0);
    if Handle <> InvalidAttributes then
    begin
      WinCloseHandle(Handle);
      Exit;
    end;
    ErrorCode := DLLGetLastError;
    if (ErrorCode <> 32) and (ErrorCode <> 1224) then
      Break;
    // The desktop image can remain mapped briefly after exit, as can the service image.
    Sleep(100);
  until WinTickCount >= Deadline;
  if App and ((ErrorCode = 32) or (ErrorCode = 1224)) then
    FailUser('AppOpen', Format('App file is in use: %s (%d)', [Path, ErrorCode]))
  else
    FailWin('Open program: ' + Path, ErrorCode);
end;

procedure CreateProtectedDirectory(Path: String);
var
  Attributes: TSecurityAttributes;
begin
  Attributes.Size := 12;
  Attributes.InheritHandle := 0;
  if not WinTextToSecurity(InstallDirectorySD, 1, Attributes.Descriptor, 0) then
    FailWin(Path, DLLGetLastError);
  try
    if not WinCreateDir(Path, Attributes) then
      FailWin(Path, DLLGetLastError);
  finally
    WinFree(Attributes.Descriptor);
  end;
end;

procedure ProtectProgram(Path: String);
var
  Descriptor: LongWord;
begin
  if not WinTextToSecurity(ProgramImageSD, 1, Descriptor, 0) then
    FailWin(Path, DLLGetLastError);
  try
    if not WinSetSecurity(Path, OwnerAndDacl or $80000000, Descriptor) then
      FailWin(Path, DLLGetLastError);
  finally
    WinFree(Descriptor);
  end;
end;

function ExistingService(Manager: LongWord; Access: LongWord): LongWord;
var
  Code: LongWord;
begin
  Result := WinOpenService(Manager, ServiceName, Access);
  if Result = 0 then
  begin
    Code := DLLGetLastError;
    if Code <> ErrorServiceMissing then
      FailWin('OpenService', Code);
  end;
end;

function RegisteredDirectory(Service: LongWord; var StartType: LongWord): String;
var
  Config: TServiceConfig;
  Buffer: AnsiString;
  Required: LongWord;
  Command, Path: String;
begin
  if WinQueryConfig(Service, Config, 36, Required) or (DLLGetLastError <> 122) then
    FailWin('QueryServiceConfig size', DLLGetLastError);
  SetLength(Buffer, Required);
  if not WinQueryConfigBuffer(Service, Buffer, Required, Required) then
    FailWin('QueryServiceConfig', DLLGetLastError);
  WinReadConfig(Config, Buffer, 36);
  Command := ReadWide(Config.BinaryPath);
  Path := Copy(Command, 2, Length(Command) - 2);
  Result := ExtractFileDir(Path);
  if (Config.ServiceType <> ServiceOwnProcess) or
    (CompareText(ReadWide(Config.Account), 'LocalSystem') <> 0) or
    not AbsoluteLocalDirectory(Result) or
    (CompareText(Command, '"' + Result + '\{#ServiceExe}"') <> 0) then
    FailUser('Ownership', 'Unexpected SCM registration: ' + Command + ' [' +
      ReadWide(Config.Account) + ', ' + IntToStr(Config.ServiceType) + ']');
  StartType := Config.StartType;
end;

function CurrentState(Service: LongWord): LongWord;
var
  Status: TServiceStatus;
begin
  if not WinQueryStatus(Service, Status) then
    FailWin('QueryServiceStatus', DLLGetLastError);
  Result := Status.CurrentState;
end;

function WaitForService(Service, PendingA, PendingB: LongWord): LongWord;
var
  Started: Int64;
begin
  Started := WinTickCount;
  Result := CurrentState(Service);
  while (Result = PendingA) or (Result = PendingB) do
  begin
    if WinTickCount - Started >= 30000 then
      FailWin(ServiceName, 1053);
    Sleep(200);
    Result := CurrentState(Service);
  end;
end;

function IsRunning(Service: LongWord): Boolean;
var
  State: LongWord;
begin
  State := WaitForService(Service, ServiceStartPending, ServiceStopPending);
  if (State <> ServiceRunning) and (State <> ServiceStopped) then
    FailWin(ServiceName, 1061);
  Result := State = ServiceRunning;
end;

procedure StopOwnedService(Service: LongWord);
var
  Status: TServiceStatus;
begin
  if IsRunning(Service) then
  begin
    if not WinStopService(Service, 1, Status) then
      FailWin('ControlService (stop)', DLLGetLastError);
    if WaitForService(Service, ServiceRunning, ServiceStopPending) <> ServiceStopped then
      FailWin(ServiceName, 1061);
  end;
end;

procedure StartOwnedService(Service: LongWord);
var
  Status: TServiceStatus;
begin
  if not IsRunning(Service) then
  begin
    if not WinStartService(Service, 0, 0) then
      FailWin('StartService', DLLGetLastError);
    if WaitForService(Service, ServiceStartPending, ServiceStopPending) <> ServiceRunning then
    begin
      if not WinQueryStatus(Service, Status) then
        FailWin('QueryServiceStatus', DLLGetLastError);
      if Status.Win32ExitCode = 0 then
        FailWin('StartService', 1067);
      FailWin('StartService', Status.Win32ExitCode);
    end;
  end;
end;

procedure SetStartType(Service, StartType: LongWord);
begin
  if not WinChangeService(Service, ServiceNoChange, StartType, ServiceNoChange,
    0, 0, 0, 0, 0, 0, 0) then
    FailWin('ChangeServiceConfig', DLLGetLastError);
end;
