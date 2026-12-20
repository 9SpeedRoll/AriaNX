# Run from the final package location. Preview with -WhatIf.
[CmdletBinding(SupportsShouldProcess)]
param()
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath (Join-Path $PSScriptRoot 'artemis-desktop.exe')).FullName
$key = 'HKCU:\Software\Classes\moonlightswitch'
$command = '"{0}" --url "%1"' -f $exe
if (Test-Path -LiteralPath $key) {
    $current = Get-Item -LiteralPath "$key\shell\open\command" -ErrorAction SilentlyContinue
    if (-not $current -or $current.GetValue('') -ne $command) {
        throw 'Another moonlightswitch handler is already registered for this account'
    }
}
if ($PSCmdlet.ShouldProcess($command, 'Register per-user moonlightswitch URL handler')) {
    New-Item -Path "$key\shell\open\command" -Force | Out-Null
    Set-Item -LiteralPath $key -Value 'URL:Artemis'
    New-ItemProperty -LiteralPath $key -Name 'URL Protocol' -Value '' -PropertyType String -Force | Out-Null
    Set-Item -LiteralPath "$key\shell\open\command" -Value $command
}
