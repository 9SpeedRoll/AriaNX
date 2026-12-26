# Test-only IDs 1209:0001 are shared and not unique. Never redistribute devices
# with this pair. https://pid.codes/1209/0001/
param([Parameter(Mandatory)][string]$WindowsSdk, [int]$Vendor=0, [int]$Product=0, [switch]$PrivateTest)
$ErrorActionPreference='Stop'
if ($PrivateTest) {
    if ($Vendor -or $Product) { throw 'Choose private test IDs or an assigned pair' }
    $Vendor=0x1209
    $Product=1
}
$w=(Resolve-Path $WindowsSdk).Path
$nx="$w/sdk/libnx"
$dk="$w/sdk/devkitA64"
$gcc="$dk/lib/gcc/aarch64-none-elf/15.2.0/pic"
$lib="$dk/aarch64-none-elf"
$arm="$w/arm/bin/aarch64-none-elf"
$out="$PSScriptRoot/../build/usb-display"
New-Item -ItemType Directory -Force $out | Out-Null
if ($Vendor -lt 0 -or $Vendor -gt 65534 -or $Product -lt 0 -or $Product -gt 65535) { throw 'Invalid USB ID' }
foreach ($file in 'link','probe') {
    & "$arm-gcc.exe" -O2 -Wall -Wextra -Werror -fPIE '-march=armv8-a+crc+crypto' -D__SWITCH__ "-I$nx/include" -isystem "$lib/include" "-DPROBE_VID=$Vendor" "-DPROBE_PID=$Product" -c "$PSScriptRoot/$file.c" -o "$out/$file.o"
    if ($LASTEXITCODE) { throw 'Compile failed' }
}
& "$arm-ld.exe" -T "$nx/switch.ld" -pie --no-dynamic-linker --gc-sections -z text -z now -z pack-relative-relocs --build-id=sha1 --spare-dynamic-tags=0 --require-defined=main "$gcc/crti.o" "$gcc/crtbegin.o" "$out/probe.o" "$out/link.o" --start-group "-L$nx/lib" "-L$lib/lib/pic" "-L$gcc" -lnx -lc -lm -lsysbase -lgcc --end-group "$gcc/crtend.o" "$gcc/crtn.o" -o "$out/probe.elf"
if ($LASTEXITCODE) { throw 'Link failed' }
if (!$Vendor) { Write-Output 'ELF check only. Supply an assigned -Vendor and -Product for hardware.'; return }
& "$w/sdk/tools/bin/nacptool.exe" --create 'AriaNX USB Probe' 9SpeedRoll '0.1.0' "$out/probe.nacp"
if ($LASTEXITCODE) { throw 'Metadata failed' }
& "$w/sdk/tools/bin/elf2nro.exe" "$out/probe.elf" "$out/AriaNX-USB-Probe.nro" "--icon=$PSScriptRoot/../assets/arianx-rust-probe.jpg" "--nacp=$out/probe.nacp"
if ($LASTEXITCODE) { throw 'Packaging failed' }
$path="$out/AriaNX-USB-Probe.nro"
$bytes=[IO.File]::ReadAllBytes($path)
$ascii=[Text.Encoding]::ASCII
$asset=[BitConverter]::ToUInt32($bytes,24)
if ($ascii.GetString($bytes,16,4) -ne 'NRO0' -or $ascii.GetString($bytes,$asset,4) -ne 'ASET') {
    throw 'Missing NRO or asset header'
}
$nacp=$asset+[BitConverter]::ToUInt64($bytes,$asset+24)
if ($ascii.GetString($bytes,$nacp,16) -ne 'AriaNX USB Probe' -or
    $ascii.GetString($bytes,$nacp+512,10) -ne '9SpeedRoll') { throw 'Incorrect NACP title or author' }
Get-FileHash -LiteralPath $path
