#Requires -Version 7.0
[CmdletBinding(SupportsShouldProcess)]
param(
    [ValidateSet('Status', 'Install', 'Update', 'Start', 'Stop', 'Uninstall')]
    [string] $Action = 'Status',
    [ValidateSet('debug', 'release')]
    [string] $Configuration = 'debug',
    [string] $SourceDirectory,
    [string] $InstallDirectory
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$serviceName = 'NetFacetService'
$projectRoot = Split-Path -Parent $PSScriptRoot
$programFiles = [Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFiles)
if (-not $programFiles) { throw 'Windows Program Files path is unavailable.' }
$defaultRoot = Join-Path $programFiles 'NetFacet'
$installSddl = 'O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;BU)'
$imageSddl = 'O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;0x1200a9;;;BU)'
$privilegedSids = @('S-1-5-18', 'S-1-5-32-544', 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')

function Assert-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    try {
        $principal = [Security.Principal.WindowsPrincipal]::new($identity)
        if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
            throw 'Run this operation in an elevated PowerShell 7 window.'
        }
    } finally { $identity.Dispose() }
}

function Assert-NoReparsePoint([string] $Path) {
    $current = [IO.Path]::GetFullPath($Path)
    while ($current) {
        if (Test-Path -LiteralPath $current) {
            $item = Get-Item -LiteralPath $current -Force
            if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "Refusing a junction or symbolic link: $current"
            }
        }
        $current = Split-Path -Parent $current
    }
}

function Initialize-DirectoryApi {
    if ('NetFacetInstallDirectory' -as [type]) { return }
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

public static class NetFacetInstallDirectory
{
    [StructLayout(LayoutKind.Sequential)]
    private struct SecurityAttributes
    {
        public int Size;
        public IntPtr SecurityDescriptor;
        public int InheritHandle;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct AttributeTag
    {
        public uint Attributes;
        public uint ReparseTag;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CreateDirectory(string path, ref SecurityAttributes attributes);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern SafeFileHandle CreateFile(string path, uint access, uint share,
        IntPtr security, uint disposition, uint flags, IntPtr template);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern uint GetFinalPathNameByHandle(SafeFileHandle handle, StringBuilder path,
        uint capacity, uint flags);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetFileInformationByHandleEx(SafeFileHandle handle, int infoClass,
        out AttributeTag tag, int size);

    [DllImport("advapi32.dll")]
    private static extern uint GetSecurityInfo(SafeFileHandle handle, int objectType, int info,
        IntPtr owner, IntPtr group, IntPtr dacl, IntPtr sacl, out IntPtr descriptor);

    [DllImport("advapi32.dll")]
    private static extern int GetSecurityDescriptorLength(IntPtr descriptor);

    [DllImport("kernel32.dll")]
    private static extern IntPtr LocalFree(IntPtr pointer);

    public static string FinalPath(string path)
    {
        using var handle = CreateFile(path, 0x80, 7, IntPtr.Zero, 3, 0x02000000, IntPtr.Zero);
        if (handle.IsInvalid) throw new Win32Exception();
        var result = new StringBuilder(32768);
        uint count = GetFinalPathNameByHandle(handle, result, (uint)result.Capacity, 0);
        if (count == 0) throw new Win32Exception();
        if (count >= result.Capacity) throw new Win32Exception(122);
        return result.ToString();
    }

    public static void Create(string path, byte[] descriptor)
    {
        var pin = GCHandle.Alloc(descriptor, GCHandleType.Pinned);
        try
        {
            var attributes = new SecurityAttributes {
                Size = Marshal.SizeOf<SecurityAttributes>(),
                SecurityDescriptor = pin.AddrOfPinnedObject()
            };
            if (!CreateDirectory(path, ref attributes)) throw new Win32Exception();
        }
        finally { pin.Free(); }
    }

    public static byte[] SecurityDescriptor(string path)
    {
        // Read the ACL and the reparse flag of the same object.
        using var handle = CreateFile(path, 0x20080, 7, IntPtr.Zero, 3, 0x02200000, IntPtr.Zero);
        if (handle.IsInvalid) throw new Win32Exception();
        if (!GetFileInformationByHandleEx(handle, 9, out var tag, Marshal.SizeOf<AttributeTag>()))
            throw new Win32Exception();
        if ((tag.Attributes & 0x400) != 0)
            throw new InvalidOperationException("Refusing a reparse point: " + path);
        uint status = GetSecurityInfo(handle, 1, 5, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero,
                                      IntPtr.Zero, out var descriptor);
        if (status != 0) throw new Win32Exception((int)status);
        try
        {
            var buffer = new byte[GetSecurityDescriptorLength(descriptor)];
            Marshal.Copy(descriptor, buffer, 0, buffer.Length);
            return buffer;
        }
        finally { LocalFree(descriptor); }
    }
}
'@
}

function Get-RegisteredDirectory {
    if (-not $registration) { return }
    if ($registration.StartName -ne 'LocalSystem' -or $registration.ServiceType -ne 'Own Process' -or
        $registration.PathName -notmatch '^"([a-z]:\\[^"\r\n]+)\\netfacet-service\.exe"\z') {
        throw "Unexpected SCM registration for $serviceName`: $($registration.PathName)"
    }
    $Matches[1]
}

function Assert-ProtectedAcl([string] $Path, [bool] $Leaf) {
    $descriptor = [Security.AccessControl.RawSecurityDescriptor]::new([NetFacetInstallDirectory]::SecurityDescriptor($Path), 0)
    if ($descriptor.Owner.Value -notin $privilegedSids -or $null -eq $descriptor.DiscretionaryAcl) {
        throw "Directory or file has an untrusted owner or no ACL: $Path"
    }
    # Match the service's ownership and replacement checks.
    $forbidden = if ($Leaf) { 0x500D0156 } elseif ($Path -match '^[a-z]:\\$') {
        # The filesystem root cannot be renamed. DELETE_CHILD still permits replacing children.
        0x500C0040
    } else { 0x500D0040 }
    foreach ($ace in $descriptor.DiscretionaryAcl) {
        if ($ace.AceFlags -band [Security.AccessControl.AceFlags]::InheritOnly) { continue }
        switch ([int]$ace.AceType) {
            0 {
                if (($ace.AccessMask -band $forbidden) -and $ace.SecurityIdentifier.Value -notin $privilegedSids) {
                    throw "Directory or file can be replaced by an unprivileged account: $Path"
                }
            }
            { $_ -in 5, 9, 11 } { throw "Unsupported allow entry in ACL: $Path" }
        }
    }
}

function Assert-ProtectedParent([string] $Path) {
    $parent = Split-Path -LiteralPath $Path
    if ($parent) { Assert-ProtectedParent $parent }
    if (-not (Test-Path -LiteralPath $Path -PathType Container)) {
        throw "Parent directory is missing: $Path"
    }
    Assert-ProtectedAcl $Path $false
}

function Assert-InstallPath([string] $Path, [bool] $Existing) {
    $drive = [IO.Path]::GetPathRoot($Path)
    if ($drive -notmatch '^[a-z]:\\$' -or $Path -eq $drive -or
        [IO.DriveInfo]::new($drive).DriveType -ne [IO.DriveType]::Fixed -or
        $Path.Substring(3) -match '[\x00-\x1F<>:"/|?*]|[. ](?:\\|$)' -or
        [IO.Path]::GetFullPath($Path) -ne $Path) {
        throw "Choose a dedicated directory on a local fixed drive: $Path"
    }
    Initialize-DirectoryApi
    $parent = Split-Path -LiteralPath $Path
    Assert-ProtectedParent $parent
    if ($Existing) { Assert-ProtectedAcl $Path $true }
    $checkPath = if ($Existing) { $Path } else { $parent }
    if ([NetFacetInstallDirectory]::FinalPath($checkPath) -ne ('\\?\' + $checkPath)) {
        throw "Choose a canonical directory path: $checkPath"
    }
}

function Assert-ExpectedRegistration {
    if ($null -eq $registration) { throw "$serviceName is not installed." }
    Assert-InstallPath $installRoot $true
    foreach ($path in $appExe, $serviceExe) {
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Installed program is missing: $path" }
        Assert-NoReparsePoint $path
        Assert-ProtectedAcl $path $true
    }
}

function Get-BuildSources {
    $sourceRoot = if ($SourceDirectory) {
        [IO.Path]::GetFullPath($SourceDirectory)
    } else {
        Join-Path $projectRoot "target\$Configuration"
    }
    foreach ($name in @('netfacet-service.exe', 'netfacet-app.exe')) {
        $source = Join-Path $sourceRoot $name
        if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "Build artifact is missing: $source" }
        [pscustomobject]@{ Source = $source; Target = (Join-Path $installRoot $name); Name = $name; SHA256 = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash }
    }
}

function Remove-UpdateTemporaryDirectory([string] $Directory) {
    $resolved = [IO.Path]::GetFullPath($Directory)
    if (-not $resolved.StartsWith($installRoot + '\.netfacet-update-', [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Update cleanup is outside its reserved installation subdirectory.'
    }
    Assert-NoReparsePoint $resolved
    foreach ($name in @('netfacet-service.exe', 'netfacet-app.exe')) {
        $path = Join-Path $resolved $name
        if (Test-Path -LiteralPath $path -PathType Leaf) { Remove-Item -LiteralPath $path -Force }
    }
    if (Test-Path -LiteralPath $resolved) {
        if (Get-ChildItem -LiteralPath $resolved -Force) { throw "Unexpected update files retained in $resolved" }
        Remove-Item -LiteralPath $resolved
    }
}

if ($InstallDirectory -and $Action -ne 'Install') { throw '-InstallDirectory is for a new installation.' }

$setupMutex = $null
if ($Action -ne 'Status' -and -not $WhatIfPreference) {
    $lockCreated = $false
    $setupMutex = [Threading.Mutex]::new($true, 'Global\NetFacetSetupTransaction', [ref]$lockCreated)
    if (-not $lockCreated) {
        $setupMutex.Dispose()
        throw 'Another NetFacet installation or removal is in progress.'
    }
}

try {
    $registration = Get-CimInstance Win32_Service -Filter "Name='NetFacetService'"
    $registeredRoot = if ($Action -eq 'Status') {
        try { Get-RegisteredDirectory } catch { Write-Verbose $_ }
    } elseif ($Action -ne 'Install') {
        Get-RegisteredDirectory
    }
    $installRoot = if ($registeredRoot) { $registeredRoot } elseif ($InstallDirectory) {
        [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetFullPath($InstallDirectory))
    } else { $defaultRoot }
    $serviceExe = Join-Path $installRoot 'netfacet-service.exe'
    $appExe = Join-Path $installRoot 'netfacet-app.exe'

    switch ($Action) {
        'Status' {
            [pscustomobject]@{
                Service = $serviceName
                Installed = ($null -ne $registration)
                State = if ($registration) { $registration.State } else { 'Not installed' }
                BinaryPath = if ($registration) { $registration.PathName } else { $serviceExe }
                InstallDirectory = if (-not $registration -or $registeredRoot) { $installRoot }
                InstallDirectoryExists = if (-not $registration -or $registeredRoot) { Test-Path -LiteralPath $installRoot }
                DataDirectoryExists = (Test-Path -LiteralPath 'C:\ProgramData\NetFacet')
            }
        }
        'Install' {
            if ($registration) { throw "$serviceName already exists. This script does not overwrite installations." }
            $setupKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{6D466C98-3DD5-408B-95FA-64E4BE6BCCCC}_is1'
            if (Test-Path -LiteralPath $setupKey) { throw 'Repair the existing installation with Setup, or uninstall it before installing again.' }
            if (Test-Path -LiteralPath $installRoot) { throw "Installation directory already exists: $installRoot" }
            Assert-InstallPath $installRoot $false
            $sources = @(Get-BuildSources)
            $sources | Select-Object Source, Target, SHA256
            if ($PSCmdlet.ShouldProcess($installRoot, 'Copy two binaries, protect their directory, and register a manual-start LocalSystem service (do not start it)')) {
                Assert-Administrator
                $created = $false
                $registered = $false
                try {
                    $acl = [Security.AccessControl.DirectorySecurity]::new()
                    $acl.SetSecurityDescriptorSddlForm($installSddl)
                    [NetFacetInstallDirectory]::Create($installRoot, $acl.GetSecurityDescriptorBinaryForm())
                    $created = $true
                    $imageAcl = [Security.AccessControl.FileSecurity]::new()
                    $imageAcl.SetSecurityDescriptorSddlForm($imageSddl)
                    foreach ($entry in $sources) {
                        Copy-Item -LiteralPath $entry.Source -Destination $entry.Target
                        Set-Acl -LiteralPath $entry.Target -AclObject $imageAcl
                        if ((Get-FileHash -LiteralPath $entry.Target -Algorithm SHA256).Hash -ne $entry.SHA256) {
                            throw "Artifact changed during installation: $($entry.Source)"
                        }
                    }
                    New-Service -Name $serviceName -DisplayName 'NetFacet Service' -BinaryPathName ('"' + $serviceExe + '"') -StartupType Manual -Description 'NetFacet local network monitoring service' | Out-Null
                    $registered = $true
                } catch {
                    # Only this invocation's two files and newly created empty directory are removed.
                    if ($created -and -not $registered) {
                        Assert-NoReparsePoint $installRoot
                        foreach ($entry in $sources) {
                            if (Test-Path -LiteralPath $entry.Target -PathType Leaf) { Remove-Item -LiteralPath $entry.Target -Force }
                        }
                        try { [IO.Directory]::Delete($installRoot, $false) }
                        catch [IO.IOException] { Write-Warning "Retained nonempty installation directory: $installRoot" }
                    }
                    throw
                }
                Write-Output "Installed and stopped. Start explicitly with: .\scripts\service.ps1 -Action Start"
            }
        }
        'Update' {
            Assert-ExpectedRegistration
            if ($registration.State -ne 'Stopped') { throw 'Stop the service explicitly before updating it.' }
            $sources = @(Get-BuildSources)
            $sources | Select-Object Source, Target, SHA256
            if ($PSCmdlet.ShouldProcess($installRoot, 'Replace the two stopped program binaries with staged, hash-checked files; retain all data and restore old binaries on failure')) {
                Assert-Administrator
                if ((Get-Service -Name $serviceName).Status -ne 'Stopped') { throw 'The service started during update preparation.' }
                $running = Get-CimInstance Win32_Process -Filter "Name='netfacet-app.exe'" | Where-Object {
                    $_.ExecutablePath -and [string]::Equals($_.ExecutablePath, $appExe, [StringComparison]::OrdinalIgnoreCase)
                }
                if ($running) { throw 'Close the installed NetFacet app before updating it.' }
                $suffix = [Guid]::NewGuid().ToString('N')
                $staging = Join-Path $installRoot ".netfacet-update-stage-$suffix"
                $backup = Join-Path $installRoot ".netfacet-update-backup-$suffix"
                New-Item -ItemType Directory -Path $staging | Out-Null
                New-Item -ItemType Directory -Path $backup | Out-Null
                $replaced = [Collections.Generic.List[object]]::new()
                $success = $false
                try {
                    foreach ($entry in $sources) {
                        Assert-NoReparsePoint $entry.Target
                        Copy-Item -LiteralPath $entry.Target -Destination (Join-Path $backup $entry.Name)
                        $staged = Join-Path $staging $entry.Name
                        Copy-Item -LiteralPath $entry.Source -Destination $staged
                        if ((Get-FileHash -LiteralPath $staged -Algorithm SHA256).Hash -ne $entry.SHA256) {
                            throw "Artifact changed while staging: $($entry.Source)"
                        }
                    }
                    foreach ($entry in $sources) {
                        $replaced.Add($entry)
                        Copy-Item -LiteralPath (Join-Path $staging $entry.Name) -Destination $entry.Target -Force
                        if ((Get-FileHash -LiteralPath $entry.Target -Algorithm SHA256).Hash -ne $entry.SHA256) { throw "Installed hash mismatch: $($entry.Name)" }
                    }
                    $success = $true
                } catch {
                    $originalError = $_
                    foreach ($entry in $replaced) {
                        try { Copy-Item -LiteralPath (Join-Path $backup $entry.Name) -Destination $entry.Target -Force }
                        catch { throw "Update and rollback failed. Original binaries are retained at $backup. $($_.Exception.Message)" }
                    }
                    throw $originalError
                } finally {
                    Remove-UpdateTemporaryDirectory $staging
                    if ($success) { Remove-UpdateTemporaryDirectory $backup }
                }
                Write-Output 'Updated and stopped. Database migration runs when the service is explicitly started.'
            }
        }
        'Start' {
            Assert-ExpectedRegistration
            if ($PSCmdlet.ShouldProcess($serviceName, 'Start the service; enabled collectors will begin recording')) {
                Assert-Administrator
                Start-Service -Name $serviceName
                $service = Get-Service -Name $serviceName
                try { $service.WaitForStatus('Running', [TimeSpan]::FromSeconds(30)) } finally { $service.Dispose() }
            }
        }
        'Stop' {
            Assert-ExpectedRegistration
            if ($PSCmdlet.ShouldProcess($serviceName, 'Stop collectors, drain accepted events and flush the database')) {
                Assert-Administrator
                Stop-Service -Name $serviceName -NoWait
                $service = Get-Service -Name $serviceName
                try { $service.WaitForStatus('Stopped', [TimeSpan]::FromSeconds(30)) } finally { $service.Dispose() }
            }
        }
        'Uninstall' {
            Assert-ExpectedRegistration
            if ($registration.State -ne 'Stopped') { throw 'Stop the service explicitly before uninstalling it.' }
            if ($PSCmdlet.ShouldProcess($serviceName, 'Remove only the service registration; retain program files, database, preferences and firewall rules')) {
                Assert-Administrator
                Remove-Service -Name $serviceName
            }
        }
    }
} finally {
    if ($setupMutex) {
        $setupMutex.ReleaseMutex()
        $setupMutex.Dispose()
    }
}
