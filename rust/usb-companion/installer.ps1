#Requires -Version 7.0
# Called by package.ps1. Can also build setup from an existing verified portable ZIP.
[CmdletBinding()]
param(
    [string]$Version = (Get-Content -Raw -LiteralPath "$PSScriptRoot/../VERSION").Trim(),
    [string]$Directory = "$PSScriptRoot/../../dist",
    [string]$MakeNSIS = 'makensis.exe'
)
$ErrorActionPreference = 'Stop'
if (-not $IsWindows -or -not [Environment]::Is64BitProcess) { throw 'Use x64 PowerShell on Windows.' }
if ($Version -cnotmatch '^(\d+)\.(\d+)\.(\d+)(?:-alpha\.(?<revision>\d+)(?:\.test\.\d+)?|-beta\.(?<revision>\d+))?$') {
    throw 'Use the full AriaNX version from rust/VERSION.'
}
$numeric = [version]::new([int]$Matches[1], [int]$Matches[2], [int]$Matches[3], [int]$Matches['revision'])
$compiler = Get-Command -CommandType Application -Name $MakeNSIS -ErrorAction Stop |
    Select-Object -First 1 -ExpandProperty Source
$root = (Resolve-Path -LiteralPath $Directory).Path
$stem = "Aria-Link-$Version-Windows-x64"
$archive = Join-Path $root "$stem-portable.zip"
$name = "$stem-Setup.exe"
$output = Join-Path $root $name
if ((Test-Path -LiteralPath $output) -or (Test-Path -LiteralPath "$output.sha256")) {
    throw "Setup already exists. Use another directory to preserve the earlier installer."
}
$digest = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
if ((Get-Content -LiteralPath "$archive.sha256" -Raw).Trim() -cne "$digest  $stem-portable.zip") {
    throw 'Portable ZIP checksum mismatch.'
}
$id = [guid]::NewGuid().ToString('N')
$work = [IO.Directory]::CreateDirectory("$root/.aria-setup-$id").FullName
$payload = Join-Path $work 'payload'
$testKey = "HKCU:\Software\AriaLinkSetupTest-$id"
$files = @('aria-link.exe','aria-link-usb.exe','vcruntime140.dll','Diagnose.cmd','README.md',
    'LICENSE','Figtree-OFL.txt','Lucide-LICENSE.txt','VERSION','SHA256SUMS')

function New-AriaSetup([string]$Path, [switch]$Fixture) {
    $options = @('/V2','/WX',"/DVERSION=$Version","/DNUMERIC_VERSION=$numeric",
        "/DPAYLOAD=$payload","/DOUTPUT=$($Path.Replace('/','\'))","/DDELETE_LIST=$work\remove.nsh","/DSIZE_KB=$size")
    if ($Fixture) { $options += @("/DTEST_ROOT=$work","/DTEST_ID=$id") }
    & $compiler @options "$PSScriptRoot/installer.nsi"
    if ($LASTEXITCODE -or !(Test-Path -LiteralPath $Path)) { throw 'NSIS compilation failed.' }
}

function Invoke-AriaSetupCheck([string]$Path, [string]$Arguments, [int]$Expect = 0) {
    $info = [Diagnostics.ProcessStartInfo]::new($Path, $Arguments)
    $info.WorkingDirectory = $work
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.WindowStyle = 'Hidden'
    $process = [Diagnostics.Process]::Start($info)
    try {
        if (!$process.WaitForExit(60000)) {
            $process.Kill()
            throw "Timed out testing $Path"
        }
        if ($process.ExitCode -ne $Expect) { throw "Unexpected exit $($process.ExitCode) from $Path" }
    } finally { $process.Dispose() }
}

try {
    [IO.Compression.ZipFile]::ExtractToDirectory($archive, $payload)
    $contents = Get-ChildItem -LiteralPath $payload -Force
    if (Compare-Object -CaseSensitive $files $contents.Name) { throw 'Unexpected portable ZIP contents.' }
    if ((Get-Content -LiteralPath "$payload/VERSION" -Raw).Trim() -cne $Version) { throw 'Wrong ZIP version.' }
    $manifest = Get-Content -LiteralPath "$payload/SHA256SUMS"
    foreach ($entry in $files) {
        if ($entry -eq 'SHA256SUMS') { continue }
        $hash = (Get-FileHash -LiteralPath "$payload/$entry").Hash.ToLowerInvariant()
        if ("$hash  $entry" -cnotin $manifest) { throw "Incorrect portable checksum for $entry." }
    }
    $size = [math]::Ceiling(($contents | Measure-Object Length -Sum).Sum / 1KB)
    $files | ForEach-Object { 'Delete "$INSTDIR\${folder}\' + $_ + '"' } |
        Set-Content -LiteralPath "$work/remove.nsh" -Encoding ascii

    # Test a second build with private destinations. Never touch installed apps or real shortcuts.
    $install = "$work/Aria Link"
    $shortcut = "$work/Aria Link.lnk"
    New-AriaSetup "$work/check.exe" -Fixture
    Invoke-AriaSetupCheck "$work/check.exe" '/S'
    $reg = Get-ItemProperty -LiteralPath $testKey
    if ($reg.DisplayVersion -cne $Version -or $reg.InstallLocation -ne $install.Replace('/','\') -or
        $reg.UninstallString -ne ('"' + $reg.InstallLocation + '\Uninstall.exe"')) {
        throw 'Incorrect Windows app registration.'
    }
    $shell = New-Object -ComObject WScript.Shell
    $link = $shell.CreateShortcut($shortcut)
    if ($link.TargetPath -ne "$install/app/aria-link.exe".Replace('/','\')) { throw 'Incorrect shortcut.' }
    $locked = [IO.File]::OpenRead("$install/app/aria-link-usb.exe")
    try { Invoke-AriaSetupCheck "$work/check.exe" '/S' 1 } finally { $locked.Dispose() }
    Set-Content -LiteralPath "$install/app/VERSION" -Value 'old'
    Invoke-AriaSetupCheck "$work/check.exe" '/S'
    foreach ($entry in $files) {
        if ((Get-FileHash -LiteralPath "$install/app/$entry").Hash -ne (Get-FileHash -LiteralPath "$payload/$entry").Hash) {
            throw "Unexpected installed content for $entry."
        }
    }
    Invoke-AriaSetupCheck "$install/app/aria-link-usb.exe" '--smoke'
    Invoke-AriaSetupCheck "$install/app/aria-link.exe" '--smoke'
    Set-Content -LiteralPath "$install/app/keep.txt" -Value 'user data'
    # NSIS _?= runs the uninstaller in place so the test waits for actual completion.
    Invoke-AriaSetupCheck "$install/Uninstall.exe" ('/S _?=' + $reg.InstallLocation)
    if ((Test-Path -LiteralPath $testKey) -or (Test-Path -LiteralPath $shortcut) -or
        (Get-ChildItem -LiteralPath "$install/app" -Force).Count -ne 1 -or
        !(Test-Path -LiteralPath "$install/app/keep.txt")) { throw 'Uninstall check failed.' }
    Write-Output 'Isolated install, locked helper, upgrade, smoke and uninstall checks passed.'

    New-AriaSetup "$work/$name"
    $hash = (Get-FileHash -LiteralPath "$work/$name").Hash.ToLowerInvariant()
    Set-Content -LiteralPath "$work/$name.sha256" -Value "$hash  $name" -Encoding ascii
    Move-Item -LiteralPath "$work/$name" -Destination $output
    Move-Item -LiteralPath "$work/$name.sha256" -Destination "$output.sha256"
    Write-Output $output, "$output.sha256"
} finally {
    if (Test-Path -LiteralPath $testKey) { Remove-Item -LiteralPath $testKey -Force }
    $resolved = (Resolve-Path -LiteralPath $work).Path
    if ((Split-Path -Parent $resolved) -eq $root -and (Split-Path -Leaf $resolved) -eq ".aria-setup-$id") {
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
