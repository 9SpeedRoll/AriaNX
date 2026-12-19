#Requires -Version 7.0
# Optional local cross-toolchain for Git for Windows + Visual Studio. No PATH installer.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$root = Join-Path $PSScriptRoot "build/windows"
$sdk = "$root/sdk"
$arm = "$root/arm"
$bash = Join-Path (Split-Path (Split-Path (Get-Command git.exe).Source)) 'bin/bash.exe'
if (!(Test-Path $bash)) { throw "Use Git for Windows with Bash" }
New-Item -ItemType Directory -Force -Path $sdk, $arm | Out-Null

function Get-CheckedFile([string]$url, [string]$file, [string]$sha256, [hashtable]$headers = @{}) {
    if (!(Test-Path $file) -or (Get-FileHash $file).Hash -ne $sha256) {
        Invoke-WebRequest -Uri $url -Headers $headers -OutFile $file
        if ((Get-FileHash $file).Hash -ne $sha256) { throw "Checksum failure for $file" }
    }
}

# Only target-side libraries, headers and linker files from the official SDK layer.
# No Linux executables or Docker service are needed.
$hash = 'da5be4661c9ac4e389f9e5f939e58bff7d32bc60569fa7c14e849d5246881691'
if (!(Test-Path "$root/sdk.tar.gz") -or (Get-FileHash "$root/sdk.tar.gz").Hash -ne $hash) {
    $token = (Invoke-RestMethod 'https://auth.docker.io/token?service=registry.docker.io&scope=repository:devkitpro/devkita64:pull').token
    Get-CheckedFile "https://registry-1.docker.io/v2/devkitpro/devkita64/blobs/sha256:$hash" "$root/sdk.tar.gz" $hash @{Authorization="Bearer $token"}
}
Push-Location $root
try {
    & $bash -c 'tar -xzf sdk.tar.gz --strip-components=2 -C sdk opt/devkitpro/libnx opt/devkitpro/devkitA64/aarch64-none-elf/include opt/devkitpro/devkitA64/aarch64-none-elf/lib/pic opt/devkitpro/devkitA64/lib/gcc/aarch64-none-elf/15.2.0/pic'
    if ($LASTEXITCODE) { throw "SDK extraction failed" }

    Get-CheckedFile 'https://developer.arm.com/-/media/Files/downloads/gnu/14.2.rel1/binrel/arm-gnu-toolchain-14.2.rel1-mingw-w64-x86_64-aarch64-none-elf.zip' "$root/arm.zip" '8c395a36849877d2f005fb1ac8c3611206f2f7930f15adfe95a21dd7969ca001'
    tar.exe -xf arm.zip -C arm bin libexec lib/gcc aarch64-none-elf/bin
    if ($LASTEXITCODE) { throw "Compiler extraction failed" }

    $revision = '22756068dd0ed6ff9734c59cb4f99ebd3f62555b'
    git init --quiet --bare tools.git
    if ($LASTEXITCODE) { throw "Cannot initialize switch-tools cache" }
    git -C tools.git cat-file -e "$revision^{commit}" 2>$null
    if ($LASTEXITCODE) {
        git -C tools.git fetch --quiet --depth=1 --no-tags https://github.com/switchbrew/switch-tools.git $revision
        if ($LASTEXITCODE) { throw "Cannot fetch switch-tools" }
    }
    git -C tools.git archive --output="$root/tools.tar" $revision src
    if ($LASTEXITCODE) { throw "Cannot archive switch-tools" }
    tar.exe -xf tools.tar
    if ($LASTEXITCODE) { throw "Cannot unpack switch-tools" }
} finally {
    Pop-Location
}
$src = "$root/src"

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (!$vs) { throw "Visual Studio C++ build tools required" }
& "$vs\Common7\Tools\Launch-VsDevShell.ps1" -Arch amd64 -HostArch amd64 -SkipAutomaticLocation
New-Item -ItemType Directory -Force "$sdk/tools/bin" | Out-Null
Push-Location "$src"
try {
    # MSVC has no dirent.h. Keep binary RomFS support and reject directory imports.
    $source = Get-Content elf2nro.c -Raw
    $source = $source.Replace('#include <lz4.h>', '').Replace('#include "romfs.h"', '#include "types.h"')
    $source = $source.Replace('asset_hdr.romfs.size = build_romfs_by_path_into_file(romfs_dir_path, out, file_off + tmp_off);', 'return EXIT_FAILURE;')
    Set-Content elf2nro-msvc.c $source -Encoding ascii
    cl.exe /nologo /O2 /std:c11 /D_CRT_SECURE_NO_WARNINGS elf2nro-msvc.c "/Fe:$sdk/tools/bin/elf2nro.exe"
    if ($LASTEXITCODE) { throw "elf2nro compilation failed" }
    cl.exe /nologo /O2 /std:c11 /D_CRT_SECURE_NO_WARNINGS nacptool.c "/Fe:$sdk/tools/bin/nacptool.exe"
    if ($LASTEXITCODE) { throw "nacptool compilation failed" }
} finally {
    Pop-Location
}

Write-Host "Ready. Set DEVKITPRO=$($sdk.Replace('\','/')) and ARTEMIS_ARM_BIN=$($arm.Replace('\','/'))/bin before calling package.sh."
