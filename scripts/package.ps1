#Requires -Version 7.0
[CmdletBinding()]
param([switch] $SkipBuild)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Set-StrictMode -Version Latest
$projectRoot = Split-Path -Parent $PSScriptRoot
$innoVersion = '6.7.4'
$innoTag = 'is-6_7_4'
$innoDigest = 'A549929319F9120716677C685535CA4671E4B937B5FDC87E2585F32D8EB30E8C'
$chineseDigest = '7D544B9BB1D142CFA11F2E5D3CC8ABE2E55F8E066C5124E3772675AA236E1278'

function Get-VerifiedFile([string] $Uri, [string] $Path, [string] $SHA256) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        $download = "$Path.$([Guid]::NewGuid().ToString('N')).download"
        try {
            Invoke-WebRequest -Uri $Uri -OutFile $download -TimeoutSec 90
            if ((Get-FileHash -LiteralPath $download -Algorithm SHA256).Hash -ne $SHA256) {
                throw "Download hash mismatch: $Uri"
            }
            Move-Item -LiteralPath $download -Destination $Path -Force
        } finally {
            if (Test-Path -LiteralPath $download -PathType Leaf) {
                Remove-Item -LiteralPath $download -Force
            }
        }
    }
    if ((Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -ne $SHA256) {
        throw "Cached file hash mismatch: $Path"
    }
}

function Assert-InnoSignature([string] $Path) {
    $signature = Get-AuthenticodeSignature -LiteralPath $Path
    if ($signature.Status -ne 'Valid' -or
        $signature.SignerCertificate.GetNameInfo('SimpleName', $false) -ne 'Pyrsys B.V.') {
        throw "Untrusted Inno Setup publisher: $Path"
    }
}

function Get-InnoCompiler([string] $TargetDirectory) {
    $toolsRoot = Join-Path $TargetDirectory "tools\inno-$innoVersion"
    $compilerRoot = Join-Path $toolsRoot 'compiler'
    $iscc = Join-Path $compilerRoot 'ISCC.exe'
    New-Item -ItemType Directory -Path $toolsRoot -Force | Out-Null
    if (-not (Test-Path -LiteralPath $iscc -PathType Leaf)) {
        $name = "innosetup-$innoVersion.exe"
        $download = Join-Path $toolsRoot $name
        Get-VerifiedFile "https://github.com/jrsoftware/issrc/releases/download/$innoTag/$name" $download $innoDigest
        Assert-InnoSignature $download
        $log = Join-Path $toolsRoot 'portable.log'
        $arguments = @('/PORTABLE=1', '/CURRENTUSER', '/VERYSILENT', '/SUPPRESSMSGBOXES',
            '/NORESTART', '/NOICONS', '/MERGETASKS=!desktopicon,!fileassoc', ('/DIR="' + $compilerRoot + '"'), ('/LOG="' + $log + '"'))
        $process = Start-Process -FilePath $download -ArgumentList $arguments -Wait -PassThru -WindowStyle Hidden
        if ($process.ExitCode -ne 0) { throw "Portable Inno Setup initialization failed. See $log" }
    }
    Assert-InnoSignature $iscc

    $languages = Join-Path $compilerRoot 'Languages'
    New-Item -ItemType Directory -Path $languages -Force | Out-Null
    $chinese = Join-Path $languages 'ChineseSimplified.isl'
    $translation = "https://raw.githubusercontent.com/jrsoftware/issrc/$innoTag/Files/Languages/Unofficial/ChineseSimplified.isl"
    Get-VerifiedFile $translation $chinese $chineseDigest
    @{ Compiler = $iscc; ChineseMessages = $chinese }
}

function Assert-WindowsBinary([string] $Path, [int] $Machine, [int] $Subsystem = 0) {
    $stream = [IO.File]::OpenRead($Path)
    try {
        $reader = [IO.BinaryReader]::new($stream)
        if ($reader.ReadUInt16() -ne 0x5a4d) { throw "Expected a Windows executable: $Path" }
        $stream.Position = 0x3c
        $pe = $reader.ReadUInt32()
        $stream.Position = $pe
        if ($reader.ReadUInt32() -ne 0x00004550 -or $reader.ReadUInt16() -ne $Machine) {
            throw "Unexpected Windows executable architecture: $Path"
        }
        if ($Subsystem) {
            $stream.Position = $pe + 24 + 68
            if ($reader.ReadUInt16() -ne $Subsystem) { throw "Expected a Windows GUI executable: $Path" }
        }
    } finally { $stream.Dispose() }
}

function Build-Launcher([string] $Staging) {
    $vswhere = Join-Path ([Environment]::GetEnvironmentVariable('ProgramFiles(x86)')) 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path -LiteralPath $vswhere -PathType Leaf)) { throw 'Visual Studio Build Tools with MSVC x64 are required.' }
    $install = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if ($LASTEXITCODE -ne 0 -or -not $install) { throw 'Visual Studio Build Tools with MSVC x64 are required.' }
    $env:PATH = "$(Split-Path -Parent $vswhere);$env:PATH"
    Import-Module (Join-Path $install 'Common7\Tools\Microsoft.VisualStudio.DevShell.dll')
    Enter-VsDevShell -VsInstallPath $install -SkipAutomaticLocation -DevCmdArguments '-arch=x64 -host_arch=x64' | Out-Null

    $source = Join-Path $projectRoot 'installer\launch.c'
    $launch = Join-Path $Staging 'netfacet-setup-launch.exe'
    $object = Join-Path $Staging 'launch.obj'
    $arguments = @('/nologo', '/std:c17', '/W4', '/WX', '/utf-8', '/O2', '/MT', "/Fo$object", "/Fe$launch",
        $source, '/link', '/SUBSYSTEM:WINDOWS', '/MANIFESTUAC:NO', 'advapi32.lib', 'user32.lib')
    & cl.exe @arguments | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'Setup launcher build failed.' }
    Assert-WindowsBinary $launch 0x8664 2
}

function Write-Notices($Metadata, [string] $Path) {
    $resolved = [Collections.Generic.HashSet[string]]::new([string[]]@($Metadata.resolve.nodes.id))
    $dependencies = $Metadata.packages |
        Where-Object { $_.id -notin $Metadata.workspace_members -and $resolved.Contains($_.id) } |
        Sort-Object name, version
    $writer = [IO.StreamWriter]::new($Path, $false, [Text.UTF8Encoding]::new($true))
    try {
        $writer.WriteLine('NetFacet third-party notices')
        foreach ($dependency in $dependencies) {
            $writer.WriteLine()
            $writer.WriteLine("===== $($dependency.name) $($dependency.version) =====")
            $writer.WriteLine("License: $($dependency.license)")
            if ($dependency.repository) { $writer.WriteLine("Repository: $($dependency.repository)") }
            $directory = Split-Path -Parent $dependency.manifest_path
            $notices = Get-ChildItem -LiteralPath $directory -File |
                Where-Object Name -Match '^(LICENSE|LICENCE|COPYING|NOTICE)([._-].*)?$' |
                Sort-Object Name
            foreach ($notice in $notices) {
                $writer.WriteLine()
                $writer.WriteLine("--- $($notice.Name) ---")
                $writer.WriteLine([IO.File]::ReadAllText($notice.FullName))
            }
        }
    } finally { $writer.Dispose() }
}

$cargoCommand = Get-Command cargo.exe -ErrorAction SilentlyContinue
$cargo = if ($cargoCommand) { $cargoCommand.Source } else { Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe' }
if (-not (Test-Path -LiteralPath $cargo -PathType Leaf)) { throw 'Cargo was not found.' }

Push-Location $projectRoot
try {
    $metadataText = & $cargo metadata --format-version 1 --filter-platform x86_64-pc-windows-msvc --locked
    if ($LASTEXITCODE -ne 0) { throw 'Cargo metadata failed.' }
    $metadata = ($metadataText -join [Environment]::NewLine) | ConvertFrom-Json
    $version = ($metadata.packages | Where-Object name -eq 'netfacet-app' | Select-Object -First 1).version
    if (-not $SkipBuild) {
        & $cargo build --release -p netfacet-app -p netfacet-service --locked
        if ($LASTEXITCODE -ne 0) { throw 'Release build failed.' }
    }

    $binaries = Join-Path $metadata.target_directory 'release'
    $outputRoot = Join-Path $metadata.target_directory 'packages'
    $stagingRoot = Join-Path $metadata.target_directory 'package-staging'
    $staging = Join-Path $stagingRoot ([Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $outputRoot, $staging -Force | Out-Null
    try {
        $hashes = @{}
        foreach ($name in @('netfacet-app.exe', 'netfacet-service.exe')) {
            $source = Join-Path $binaries $name
            $destination = Join-Path $staging $name
            Copy-Item -LiteralPath $source -Destination $destination
            $subsystem = if ($name -eq 'netfacet-app.exe') { 2 } else { 0 }
            Assert-WindowsBinary $destination 0x8664 $subsystem
            $hashes[$name] = (Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash
        }
        Build-Launcher $staging
        Write-Notices $metadata (Join-Path $staging 'Third-Party Notices.txt')
        $inno = Get-InnoCompiler $metadata.target_directory
        $setup = Join-Path $projectRoot 'installer\NetFacet.iss'
        $arguments = @('/Qp', "/O$staging", "/DAppVersion=$version", "/DPayloadDir=$staging",
            "/DChineseMessages=$($inno.ChineseMessages)", "/DAppDigest=$($hashes['netfacet-app.exe'])",
            "/DServiceDigest=$($hashes['netfacet-service.exe'])", $setup)
        & $inno.Compiler @arguments | Out-Host
        if ($LASTEXITCODE -ne 0) { throw 'Inno Setup compilation failed.' }

        $name = "NetFacet-$version-setup-x64.exe"
        $compiled = Join-Path $staging $name
        # Inno Setup 6 uses an x86 GUI bootstrapper to install the x64 payload.
        Assert-WindowsBinary $compiled 0x014c 2
        $installer = Join-Path $outputRoot $name
        Move-Item -LiteralPath $compiled -Destination $installer -Force
        [pscustomobject]@{
            Installer = $installer
            SHA256 = (Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash
            AppSHA256 = $hashes['netfacet-app.exe']
            ServiceSHA256 = $hashes['netfacet-service.exe']
        }
    } finally {
        # Delete only the unique staging directory created by this invocation.
        $resolved = [IO.Path]::GetFullPath($staging)
        $parent = [IO.Path]::GetFullPath($stagingRoot) + [IO.Path]::DirectorySeparatorChar
        if (-not $resolved.StartsWith($parent, [StringComparison]::OrdinalIgnoreCase)) {
            throw 'Refusing staging cleanup outside its root.'
        }
        if (Test-Path -LiteralPath $resolved) {
            if (((Get-Item -LiteralPath $resolved -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw 'Refusing reparse staging directory.'
            }
            Remove-Item -LiteralPath $resolved -Recurse -Force
        }
    }
} finally { Pop-Location }
