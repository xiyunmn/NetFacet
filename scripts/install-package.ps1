#Requires -Version 7.0
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
try {
    $elevated = ([Security.Principal.WindowsPrincipal]::new($identity)).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
} finally { $identity.Dispose() }
if (-not $elevated) {
    # This script is launched interactively by the user. Windows presents the normal UAC prompt.
    $process = Start-Process -FilePath (Get-Command pwsh.exe).Source -Verb RunAs -Wait -PassThru -ArgumentList @('-NoLogo', '-NoProfile', '-File', ('"{0}"' -f $PSCommandPath))
    exit $process.ExitCode
}

$manager = Join-Path $PSScriptRoot 'scripts\service.ps1'
$binaries = Join-Path $PSScriptRoot 'bin'
if (-not (Test-Path -LiteralPath $manager -PathType Leaf)) { throw 'Extract the complete installation archive before running Install.ps1.' }
Write-Host 'Installing NetFacet. This registers/updates its LocalSystem service and starts network collection.'
$existing = Get-Service -Name NetFacetService -ErrorAction SilentlyContinue
if ($existing) {
    if ($existing.Status -ne 'Stopped') { & $manager -Action Stop }
    & $manager -Action Update -SourceDirectory $binaries
} else {
    & $manager -Action Install -SourceDirectory $binaries
}
if (-not $?) { throw 'Installation did not complete.' }
Set-Service -Name NetFacetService -StartupType Automatic
& $manager -Action Start

$programFiles = [Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFiles)
$programs = [Environment]::GetFolderPath([Environment+SpecialFolder]::CommonPrograms)
$shell = New-Object -ComObject WScript.Shell
try {
    $shortcut = $shell.CreateShortcut((Join-Path $programs 'NetFacet.lnk'))
    $shortcut.TargetPath = Join-Path $programFiles 'NetFacet\netfacet-app.exe'
    $shortcut.WorkingDirectory = Join-Path $programFiles 'NetFacet'
    $shortcut.Description = 'NetFacet network monitor'
    $shortcut.Save()
} finally {
    if ($shortcut) { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($shortcut) }
    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($shell)
}
Write-Host 'NetFacet is installed. Open NetFacet from the Start menu in your normal user session.'
