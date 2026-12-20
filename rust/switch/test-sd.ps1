#Requires -Version 7.0
# Assemble and exercise a two-NRO test archive. Never mounts or modifies a card.
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot/build").Path
$oldClient = $env:ARTEMIS_TEST_NRO
$oldProbe = $env:ARTEMIS_TEST_PROBE_NRO
$files = [ordered]@{
    'switch/AriaNX-Rust/AriaNX-Rust.nro' = Join-Path $root 'AriaNX-Rust.nro'
    'switch/AriaNX-Rust-Probe/AriaNX-Rust-Probe.nro' = Join-Path $root 'AriaNX-Rust-Probe.nro'
}
$client, $probe = $files.Values
$sha = @{}
foreach ($name in $files.Keys) {
    $sha[$name] = (Get-FileHash -LiteralPath $files[$name]).Hash
}

# Check actual ELF segments, version, NACP, icons, updater eligibility and
# creation of a shortcut from this exact binary before allowing publication.
Push-Location "$PSScriptRoot/.."
try {
    $env:ARTEMIS_TEST_NRO = $client
    $env:ARTEMIS_TEST_PROBE_NRO = $probe
    cargo test --locked --offline -j 2 -p artemis-update --test package -- --include-ignored
    if ($LASTEXITCODE) { throw 'Package checks failed' }
    cargo test --locked --offline -j 2 -p artemis-client --lib launch_links -- --include-ignored
    if ($LASTEXITCODE) { throw 'Shortcut checks failed' }
} finally {
    $env:ARTEMIS_TEST_NRO = $oldClient
    $env:ARTEMIS_TEST_PROBE_NRO = $oldProbe
    Pop-Location
}

$id = [guid]::NewGuid().ToString('N')
$work = (New-Item -ItemType Directory -Path (Join-Path $root "test-sd-$id")).FullName
try {
    $archive = Join-Path $work 'package.zip'
    $zip = [IO.Compression.ZipFile]::Open($archive, 'Create')
    try {
        foreach ($name in $files.Keys) {
            $entry = $zip.CreateEntry($name)
            # The ZIP timestamp must be fixed before opening the entry.
            $entry.LastWriteTime = [DateTimeOffset]::new(2000, 1, 1, 0, 0, 0, [TimeSpan]::Zero)
            $source = [IO.File]::OpenRead($files[$name])
            try {
                $stream = $entry.Open()
                try { $source.CopyTo($stream) } finally { $stream.Dispose() }
            } finally { $source.Dispose() }
        }
    } finally { $zip.Dispose() }

    # Require exact relative paths, even on case-insensitive filesystems.
    $zip = [IO.Compression.ZipFile]::OpenRead($archive)
    try {
        if ($zip.Entries.Count -ne $files.Count) { throw 'Unexpected archive contents' }
        foreach ($name in $files.Keys) {
            if ($zip.GetEntry($name).FullName -cne $name) { throw "Missing $name" }
        }
    } finally { $zip.Dispose() }

    $sd = Join-Path $work 'sd'
    $existing = @{}
    foreach ($app in 'Artemis-NX','AriaNX','Artemis-Switch','Moonlight-Switch','Artemis-Test','Artemis-Probe','AriaNX-Rust') {
        $dir = Join-Path $sd "switch/$app"
        [void][IO.Directory]::CreateDirectory((Join-Path $dir 'key'))
        $names = @('settings.json', 'profile.json', 'key/client.pem')
        if ($app -ne 'AriaNX-Rust') { $names += "$app.nro" }
        foreach ($name in $names) {
            $path = Join-Path $dir $name
            [IO.File]::WriteAllText($path, "fixture $app $name")
            $existing[$path] = (Get-FileHash -LiteralPath $path).Hash
        }
    }
    [IO.Compression.ZipFile]::ExtractToDirectory($archive, $sd, $false)
    foreach ($name in $files.Keys) {
        if ((Get-FileHash -LiteralPath (Join-Path $sd $name)).Hash -cne $sha[$name]) {
            throw "Payload mismatch for $name"
        }
    }
    foreach ($path in $existing.Keys) {
        if ((Get-FileHash -LiteralPath $path).Hash -cne $existing[$path]) {
            throw "Changed existing file $path"
        }
    }
    "Verified two NROs and $($existing.Count) pre-existing files"
    $hash = (Get-FileHash -LiteralPath $archive).Hash
    $dest = Join-Path $root ("AriaNX-Rust-test-" + $hash.Substring(0,12).ToLowerInvariant() + '.zip')
    if (Test-Path -LiteralPath $dest) {
        if ((Get-FileHash -LiteralPath $dest).Hash -cne $hash) { throw 'Archive name conflict' }
    } else {
        [IO.File]::Move($archive, $dest)
    }
    "$hash  $dest"
} finally {
    $resolved = (Resolve-Path -LiteralPath $work).Path
    if ((Split-Path $resolved -Parent) -ceq $root -and (Split-Path $resolved -Leaf) -ceq "test-sd-$id") {
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
