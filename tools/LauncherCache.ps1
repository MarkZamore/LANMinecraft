#requires -Version 7.2
# One local, exclusively leased target per checkout. Cargo still validates
# features, profiles, dependency edges and build-script inputs on every run.
function Get-LauncherCacheHash([string]$Base, [string[]]$Files, [string]$Salt = '') {
    $rows = foreach ($path in ($Files | Sort-Object -Unique)) {
        $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $path -ErrorAction Stop).Hash
        "$([IO.Path]::GetRelativePath($Base, $path))=$hash"
    }
    $bytes = [Text.Encoding]::UTF8.GetBytes($Salt + [char]0 + ($rows -join [char]0))
    [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes))
}

function Get-LauncherCacheInputs([string]$Root) {
    $rust = "$Root/Rust"
    $version = & rustc -Vv
    if ($LASTEXITCODE) { throw 'Cannot identify pinned rustc' }
    $meta = & cargo metadata --no-deps --format-version 1 --frozen | ConvertFrom-Json
    if ($LASTEXITCODE -or !$meta.packages) { throw 'Cannot identify workspace members' }
    if ($meta.build_directory -ne $meta.target_directory) { throw 'Separate Cargo build directory is unsupported' }
    $config = @("$rust/Cargo.toml", "$rust/Cargo.lock", "$rust/rust-toolchain.toml") + $meta.packages.manifest_path
    foreach ($dir in @("$Root/.cargo", "$rust/.cargo")) {
        foreach ($file in @('config', 'config.toml')) {
            if (Test-Path -LiteralPath "$dir/$file" -PathType Leaf) { $config += "$dir/$file" }
        }
    }
    # In addition to Cargo's normal mtime checks, detect restored sources with
    # old timestamps and include resources embedded from outside each crate.
    $extras = @{
        'lm-bootstrap' = @('Rust/build/release.rs','Program/Changelog.md','tools/desktop-components.lock.json')
        'lm-fonts' = @('Program/Assets/Fonts')
        'lm-packs' = @('Program/LibrarySeed/catalog.json')
        'lm-runtime' = @('Rust/build/release.rs','Program/Changelog.md','Program/Resources','Program.Tests/Fixtures/LegacyLaunch')
        'lanminecraft' = @('Rust/build','Program/Changelog.md','Program/Assets','Program/app.manifest')
    }
    $members = @{}
    foreach ($pkg in $meta.packages) {
        $paths = @((Split-Path -Parent $pkg.manifest_path))
        foreach ($extra in $extras[$pkg.name]) { $paths += "$Root/$extra" }
        $inputs = Get-ChildItem -LiteralPath $paths -Recurse -Force -File -ErrorAction Stop
        $members[$pkg.name] = Get-LauncherCacheHash $Root $inputs.FullName
    }
    $salt = @($Root, ($version -join ' '), $env:RUSTFLAGS, $env:CARGO_ENCODED_RUSTFLAGS) -join '|'
    @{ key = Get-LauncherCacheHash $Root $config $salt; members = $members }
}

function Get-LauncherCacheSize([string]$Target) {
    if (!(Test-Path -LiteralPath $Target)) { return 0L }
    $pending = [Collections.Generic.Stack[IO.DirectoryInfo]]::new()
    $pending.Push([IO.DirectoryInfo]::new($Target))
    $bytes = 0L
    while ($pending.Count) {
        $dir = $pending.Pop()
        if ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Unsafe Cargo directory $dir" }
        foreach ($item in $dir.EnumerateFileSystemInfos()) {
            if ($dir.FullName -eq $Target -and $item.Name -notin @(
                'debug','release','x86_64-pc-windows-msvc','CACHEDIR.TAG','.rustc_info.json','.rustdoc_fingerprint.json','tmp'
            )) { throw "Unexpected top-level Cargo cache item $item" }
            if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or $item.Name -in '.git','Cargo.toml','Cargo.lock') {
                throw "Refusing unsafe Cargo cache entry $item"
            }
            if ($item -is [IO.DirectoryInfo]) { $pending.Push($item) }
            else { $bytes += $item.Length }
        }
    }
    $bytes
}

function Set-LauncherCacheRecord($Lease) {
    $bytes = [Text.Encoding]::UTF8.GetBytes(($Lease.Record | ConvertTo-Json -Depth 5))
    $Lease.Handle.Position = 0
    $Lease.Handle.SetLength(0)
    $Lease.Handle.Write($bytes, 0, $bytes.Length)
    $Lease.Handle.Flush($true)
}

function Get-LauncherCacheTarget {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$Root)
    $ErrorActionPreference = 'Stop'
    $Root = [IO.Path]::GetFullPath($Root)
    if ($Root -ne (Split-Path -Parent $PSScriptRoot)) { throw 'Unexpected launcher cache root' }
    if ($env:CARGO_BUILD_BUILD_DIR) { throw 'A separate Cargo build directory cannot be leased safely' }
    $dir = $Root
    foreach ($part in @('.', 'artifacts', 'agent-runs', 'launcher-cargo-cache')) {
        $dir = [IO.Path]::GetFullPath((Join-Path $dir $part))
        $entry = [IO.Directory]::CreateDirectory($dir)
        if ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Unsafe directory $dir" }
    }
    $file = Join-Path $dir 'RUN.json'
    $target = Join-Path $dir 'target'
    $owner = 'Test-LauncherChanges/Cargo-v1'
    if (Test-Path -LiteralPath $file) {
        if ([IO.File]::GetAttributes($file) -band [IO.FileAttributes]::ReparsePoint) { throw 'Unsafe cache record' }
        $handle = [IO.File]::Open($file, 'Open', 'ReadWrite', 'Read')
    } else {
        if ([IO.Directory]::GetFileSystemEntries($dir).Length) { throw 'Unowned Cargo cache' }
        $handle = [IO.File]::Open($file, 'CreateNew', 'ReadWrite', 'Read')
    }
    Push-Location "$Root/Rust"
    try {
        $previous = $null
        if ($handle.Length) {
            $previous = Get-Content -LiteralPath $file -Raw | ConvertFrom-Json
            if ($previous.owner -cne $owner) { throw 'Unowned Cargo cache record' }
        } elseif (Test-Path -LiteralPath $target) { throw 'Unowned Cargo target' }
        $size = Get-LauncherCacheSize $target
        $inputs = Get-LauncherCacheInputs $Root
        $now = [DateTimeOffset]::UtcNow
        if ($size -and ($previous.key -ne $inputs.key -or $previous.active -or
            $now -ge [DateTimeOffset]$previous.deleteBy -or $size -gt 6GB)) {
            & cargo clean --frozen --target-dir $target
            if ($LASTEXITCODE) { throw 'Failed to expire launcher cache' }
            $size = 0
        }
        $disk = python -B "$Root/tools/workspace_storage.py" --check | ConvertFrom-Json
        if ($LASTEXITCODE -or !$disk.complete -or !$disk.within_budget -or
            $disk.unique_bytes + 6GB -gt $disk.budget_bytes -or $disk.free_disk_bytes -lt 6GB) {
            throw 'Insufficient launcher cache headroom within the shared workspace budget'
        }
        if ($size) {
            $argsToClean = foreach ($pkg in $inputs.members.Keys) {
                if ($previous.members.$pkg -ne $inputs.members[$pkg]) { '--package'; $pkg }
            }
            if ($argsToClean) {
                & cargo clean --frozen --target-dir $target @argsToClean
                if ($LASTEXITCODE) { throw 'Failed to invalidate changed workspace members' }
            }
        }
        $lease = @{
            Handle = $handle; Target = $target; Root = $Root
            Record = @{
                owner = $owner; purpose = 'Reusable local launcher Cargo target'
                createdAt = if ($size) { $previous.createdAt } else { $now }
                deleteBy = $now.AddDays(7); expectedSizeGiB = 6
                requiredResults = @('Cargo fingerprints and reusable build outputs')
                active = $true; key = $inputs.key; members = $inputs.members
            }
        }
        Set-LauncherCacheRecord $lease
        $script:LauncherCacheLease = $lease
        $target
    } catch {
        $handle.Dispose()
        throw
    } finally { Pop-Location }
}

function Close-LauncherCache {
    if (!(Get-Variable -Scope Script -Name LauncherCacheLease -ErrorAction SilentlyContinue)) { return }
    $lease = $script:LauncherCacheLease
    try {
        if ((Get-LauncherCacheSize $lease.Target) -gt 6GB) {
            Push-Location "$($lease.Root)/Rust"
            try {
                & cargo clean --frozen --target-dir $lease.Target
                if ($LASTEXITCODE) { throw 'Could not drop oversized Cargo cache' }
            } finally { Pop-Location }
        }
        $lease.Record.active = $false
        Set-LauncherCacheRecord $lease
    } finally {
        $lease.Handle.Dispose()
        Remove-Variable -Scope Script -Name LauncherCacheLease
    }
}
