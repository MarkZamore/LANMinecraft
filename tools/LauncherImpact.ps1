#requires -Version 7.2
# Classify only reviewed paths. A component pin adds its own compatibility gate.
function Get-LauncherImpact {
    param([string]$BaseCommit, [switch]$WorkingTree, [string]$HeadCommit = "HEAD", [switch]$PackageOnly)
    $components=$false
    $full = {param($why) [pscustomobject]@{Full=$true; Components=$components; Reason=$why; Packages=@(); Updater=$true; Filters=@{}}}
    Push-Location (Join-Path $PSScriptRoot '../Rust')
    try {
        if ($BaseCommit -cnotmatch '^[0-9a-fA-F]{40}$') {return & $full 'Missing baseline'}
        if ($HeadCommit -cne 'HEAD' -and ($WorkingTree -or $HeadCommit -cnotmatch '^[0-9a-f]{40}$')) {return & $full 'Invalid head'}
        git merge-base --is-ancestor $BaseCommit $HeadCommit 2>$null
        if ($LASTEXITCODE) {return & $full 'Unverified baseline'}
        $end = if (!$WorkingTree) {$HeadCommit}
        $diff = @(git -c core.quotePath=true diff --no-renames --no-ext-diff --no-textconv --name-status $BaseCommit $end -- :/)
        if ($LASTEXITCODE) {return & $full 'Cannot read changes'}
        if ($WorkingTree) {
            $extra = @(git -C .. ls-files --others --exclude-standard)
            if ($LASTEXITCODE) {return & $full 'Cannot read new files'}
            foreach ($p in $extra) {$diff += "A" + [char]9 + $p}
        }
        if (!$PackageOnly -and (Test-OnlyLauncherRules $diff)) {
            return [pscustomobject]@{
                Full=$false; RulesOnly=$true; Reason='Selection rules only'; Packages=@(); Filters=@{}; Updater=$false
                Components=[bool]($diff -cmatch '^[AM]\ttools/Test-LauncherComponents\.ps1$')
            }
        }
        # Pipeline maintenance can land independently of a launcher release.
        # Only discount a separately verified, CI-only prefix. Recompute from
        # that exact tree so later changes and local edits stay visible.
        if ($HeadCommit -ceq 'HEAD' -and $diff -cmatch '^[AM]\t(\.github/|tools/.*Launcher|Rust/crates/bootstrap/tests/)') {
            $verified = Get-VerifiedLauncherPipeline -Base $BaseCommit
            if ($verified) {
                $diff = @(git -c core.quotePath=true diff --no-renames --no-ext-diff --no-textconv --name-status $verified $end -- :/)
                if ($LASTEXITCODE) {return & $full 'Cannot compare verified CI prefix'}
                if ($WorkingTree) {foreach ($p in $extra) {$diff += "A" + [char]9 + $p}}
                Write-Host "Verified CI-only prefix through $verified"
            }
        }
        $components = [bool]($diff -cmatch '^[AM]\t(tools/(components-test-lock\.json|Test-LauncherComponents\.ps1)|Program\.Tests/Adapters(Full)?\.runsettings)$')
        $dirs = @()
        $files = @()
        foreach ($row in $diff) {
            if ($row -cmatch '^[AM]\t(Program/Changelog\.md|Program\.Tests/TESTING\.md|tools/measure_hybrid\.py|Program/Docs/[\w./-]+\.md|AGENTS\.md)$') {continue}
            if ($row -ceq "M`ttools/components-test-lock.json") {continue}
            if ($row -cnotmatch '^[AM]\tRust/crates/([a-z0-9_-]+)/src/[\w./-]+\.rs$') {
                return & $full "Shared, renamed or unknown path: $row"
            }
            $dirs += $Matches[1]
            $files += $row.Substring(2)
        }
        if ($components) {$dirs+=@('runtime','steam')}
        if (!$dirs) {return & $full 'No verified source changes'}
        $meta = cargo metadata --format-version 1 --no-deps --locked --offline | ConvertFrom-Json
        if ($LASTEXITCODE -or !$meta.packages) {return & $full 'Missing package graph'}
        # Complete suites for every edited crate and reverse consumer. Restrict
        # updater omission to known network files, never a new module or main.rs.
        $networkOnly = !$PackageOnly -and !($files | Where-Object {
            $_ -cnotmatch '^Rust/crates/(launcher/src/(direct|direct/stream|net_adapters|net_path|net_probe|net_setup|online/network|app/diagnostics|app/routes)|desktop/src/scene/(render/)?network|steam/src/(protocol|notices|transport))\.rs$'
        })
        $names = @('lanminecraft')
        if (!$networkOnly) {$names+='lm-bootstrap'}
        foreach ($dir in ($dirs | Sort-Object -Unique)) {
            $file = (Resolve-Path -LiteralPath "crates/$dir/Cargo.toml" -ErrorAction Stop).Path
            $pkg = @($meta.packages | Where-Object manifest_path -eq $file)
            if ($pkg.Count -ne 1) {return & $full 'Unknown crate'}
            if ($pkg[0].name -notin $names) {$names += $pkg[0].name}
        }
        # Follow reverse dependencies, including build and test dependencies.
        do {
            $count = $names.Count
            foreach ($pkg in $meta.packages) {
                if ($pkg.name -in $names) {continue}
                foreach ($dep in $pkg.dependencies) {
                    if ($dep.path -and $dep.name -in $names) {$names += $pkg.name; break}
                }
            }
        } while ($count -ne $names.Count)
        if ($components -or $networkOnly) {
            $reason=if ($components) {'Component contracts and Rust dependencies'} else {'Network and Rust dependencies'}
            $filters=@{}
            if ($networkOnly -and !$components -and 'launcher' -notin $dirs -and 'steam' -notin $dirs) {
                $filters.lanminecraft=@('app::','online::')
            }
            return [pscustomobject]@{Full=$false; Components=$components; Reason=$reason; Packages=$names; Updater=!$networkOnly; Filters=$filters}
        }
        $focus = if (!$PackageOnly) {Get-LauncherFocus -Files $files -Base $BaseCommit -End $end}
        if ($focus) {
            # New reverse dependencies need review. A scenario can also
            # require an existing provider outside the consumer closure.
            $reviewed = @('lanminecraft','lm-bootstrap','lm-desktop','lm-runtime','lm-steam','lm-packs','lm-worlds')
            $unknown = @($names | Where-Object {$_ -notin $reviewed})
            $absent = @($focus.Packages | Where-Object {$_ -notin $meta.packages.name})
            if (!$unknown -and !$absent) {return $focus}
        }
        [pscustomobject]@{Full=$false; Reason='Rust package dependencies'; Packages=$names; Updater=$true; Filters=@{}}
    } catch {& $full $_.Exception.Message}
    finally {Pop-Location}
}

function Get-PublishedLauncherCommit {
    try {
        . "$PSScriptRoot/../.github/scripts/GhRetry.ps1"
        $manifest = Invoke-Gh release download latest --repo MarkZamore/LANMinecraft --pattern update.json --output -
        $json = ($manifest -join "`n") | ConvertFrom-Json
        if ($LASTEXITCODE -or $json.schemaVersion -ne 2 -or $json.assetName -cne 'LANMinecraft.exe' -or
            $json.releaseNumber -lt 1 -or $json.sizeBytes -le 0 -or $json.sha256 -notmatch '^[a-fA-F0-9]{64}$') {return ''}
        return [string]$json.commitSha
    } catch {return ''}
}

# Only specialize a method when everything outside its body (including
# signature, attributes, imports and tests) stays unchanged.
function Test-LauncherMethod {
    param($File,$Base,$End,$Method)
    $before = git show "$($Base):$File" 2>$null
    if ($LASTEXITCODE) {return $false}
    if ($End) {
        $after = git show "$($End):$File" 2>$null
        if ($LASTEXITCODE) {return $false}
    } else {$after = Get-Content -LiteralPath "../$File"}
    $pattern = '(?ms)(^    (?:pub(?:\([a-z]+\))? )?fn '+[regex]::Escape($Method)+'\([^\r\n]*\{)$.*?^    \}$'
    $re = [regex]::new($pattern)
    $old = $before -join [char]10
    $new = $after -join [char]10
    return $re.Matches($old).Count -eq 1 -and $re.Matches($new).Count -eq 1 -and
        $re.Replace($old,'$1') -ceq $re.Replace($new,'$1')
}

function Get-LauncherFocus {
    param([string[]]$Files,$Base,$End)
    # Directly changed crates always keep all their tests. Only consumers
    # may be narrowed. New or mixed surfaces fall back to the Cargo graph.
    $areas = @()
    foreach ($file in $Files) {
        $src = $file.Substring('Rust/crates/'.Length)
        if ($src -cmatch '^steam/src/(report_logs|reports|reports/java_tools)\.rs$') {$areas+='reports'}
        elseif ($src -cmatch '^runtime/src/(java|loaders|mappings)\.rs$') {$areas+='java'}
        elseif ($src -ceq 'launcher/src/online.rs' -and (Test-LauncherMethod $file $Base $End 'send_report')) {$areas+='send'}
        elseif ($src -cmatch '^desktop/src/(paint|paint/previews)\.rs$') {$areas+='paint'}
        elseif ($src -ceq 'desktop/src/host.rs' -and (Test-LauncherMethod $file $Base $End 'paint')) {$areas+='paint'}
        elseif ($src -cmatch '^desktop/src/(host|host/(accessibility/tests|secondary|secondary/tests)|scene|scene/render/library)\.rs$') {$areas+='desktop'}
        elseif ($src -ceq 'launcher/src/app/library.rs') {$areas+='library'}
        elseif ($src -cmatch '^launcher/src/(maintenance|maintenance/tests/[a-z_]+)\.rs$') {$areas+='cleanup'}
        else {return}
    }
    $filters=@{}
    $packages=@('lanminecraft')
    if (!($areas | Where-Object {$_ -notin 'reports','java','send'})) {
        if ('reports' -in $areas -or 'send' -in $areas) {
            $packages+='lm-steam'
            $packages+='lm-desktop'
            $filters['lm-desktop']=@('report_owns_its_scroll')
            if ('reports' -notin $areas) {$filters['lm-steam']=@('reports::','report_logs::')}
        }
        if ('java' -in $areas) {$packages+='lm-runtime'}
        if ('send' -notin $areas) {$filters.lanminecraft=@('app::','online::','maintenance::','diagnostic_switch')}
    } elseif (!($areas | Where-Object {$_ -notin 'paint','desktop','library'})) {
        $packages+='lm-desktop'
        if ('library' -in $areas) {
            $packages+='lm-packs'
            $filters['lm-packs']=@('catalog::')
            if ('desktop' -notin $areas -and 'paint' -notin $areas) {
                $filters['lm-desktop']=@('catalog','library','previews::')
            }
        }
        if ('library' -notin $areas -and 'desktop' -notin $areas) {$filters.lanminecraft=@('app::','startup::','native::')}
    } elseif ($areas | Where-Object {$_ -ne 'cleanup'}) {return}
    [pscustomobject]@{Full=$false; Reason="Focused: $(($areas | Sort-Object -Unique) -join ', ')"
        Packages=$packages; Updater=$false; Filters=$filters}
}

function Get-LauncherTestExclusions {
    [CmdletBinding()]
    param($Plan, [hashtable]$Suites)
    $keep = @()
    $drop = @()
    foreach ($name in $Plan.Packages) {
        $tests = $Suites[$name]
        if (!$tests) {Write-Warning "Unknown test inventory for $name. Running all selected packages."; return}
        $filters = $Plan.Filters[$name]
        if (!$filters) {$keep += $tests; continue}
        foreach ($part in $filters) {
            if (!($tests -cmatch [regex]::Escape($part))) {
                Write-Warning "Unmatched test selector $part. Running all selected packages."
                return
            }
        }
        $pattern = ($filters | ForEach-Object {[regex]::Escape($_)}) -join '|'
        $keep += @($tests -cmatch $pattern)
        $drop += @($tests -cnotmatch $pattern)
    }
    # libtest uses substring matching for --skip. Never suppress a name
    # appearing anywhere in a protected test, including another package.
    if (($drop -join ' ').Length + $drop.Count * 8 -gt 16000) {return}
    foreach ($test in $drop) {
        if (!($keep -cmatch [regex]::Escape($test))) {'--skip'; $test}
    }
}

function Invoke-CargoChecked {
    & cargo @args
    if ($LASTEXITCODE) {throw "Cargo failed: $args"}
}
function Invoke-LauncherRustTests {
    param($Plan)
    $packages = foreach ($name in $plan.Packages) {'-p'; $name}
    if ($plan.Full) {
        Invoke-CargoChecked test --locked --workspace --all-features
    } else {
        $skip = @()
        if ($plan.Filters.Count) {
            # Keep one feature graph, even when different consumers need different tests.
            $build = @(cargo test --locked --all-features @packages --no-run --message-format=json-render-diagnostics)
            if ($LASTEXITCODE) {throw 'Test compilation failed'}
            $suites = @{}
            foreach ($row in $build) {
                if ($row -notmatch '"executable":"') {continue}
                $item = $row | ConvertFrom-Json
                if (!$item.profile.test -or !$item.executable) {continue}
                $name = $item.target.name.Replace('_','-').ToLowerInvariant()
                if ($item.target.kind[0] -notin 'lib','bin' -or $name -notin $plan.Packages -or $suites.ContainsKey($name)) {
                    $suites.Clear()
                    break
                }
                # The Windows GUI test binary needs an explicit output pipe.
                $list = @(& $item.executable --list | Out-String -Stream)
                if ($LASTEXITCODE) {throw "Cannot enumerate $name tests"}
                $suites[$name] = @($list | Where-Object {$_ -cmatch ': test$'} | ForEach-Object {$_.Substring(0,$_.Length-6)})
            }
            $skip = @(Get-LauncherTestExclusions -Plan $plan -Suites $suites)
        }
        if ($skip) {Invoke-CargoChecked test --locked --all-features @packages '--' @skip}
        else {Invoke-CargoChecked test --locked --all-features @packages}
    }
}

# No EXE, workflow cache or updater inputs may change in this lane.
# Include untracked files before considering this shortcut.
function Test-OnlyLauncherRules([string[]]$Rows) {
    if (!$Rows) {return $false}
    foreach ($row in $Rows) {
        if ($row -cnotmatch '^[AM]\t(tools/(LauncherImpact|Test-Launcher(Components|History|Impact|Changes))\.ps1|\.github/workflows/(release|rust-check)\.yml|Program/Docs/CI-CHECKS\.md|Program\.Tests/TESTING\.md|AGENTS\.md)$') {return $false}
    }
    return $true
}

function Get-VerifiedLauncherPipeline {
    param([string]$Base)
    $paths=@(
        '.github/actions/cargo-cache/test_dependencies.py', 'tools/Test-LauncherCache.ps1',
        '.github/actions/cargo-cache/action.yml', '.github/actions/cargo-cache/dependencies.py',
        '.github/workflows/release.yml', '.github/workflows/rust-check.yml',
        'tools/Test-LauncherComponents.ps1', 'tools/LauncherCache.ps1', 'tools/LauncherImpact.ps1', 'tools/Test-LauncherChanges.ps1',
        'tools/Test-LauncherImpact.ps1', 'tools/Test-LauncherHistory.ps1',
        'Rust/crates/bootstrap/tests/Test-UpdateMigration.ps1'
    )
    $spec=$paths | ForEach-Object {":/$_"}
    $sha=git log --first-parent -1 --format=%H "$Base..HEAD" -- @spec
    if ($LASTEXITCODE -or !$sha -or $sha -cnotmatch '^[a-f0-9]{40}$') {return}
    $rows=@(git diff --no-renames --no-ext-diff --no-textconv --name-status $Base $sha -- :/)
    if ($LASTEXITCODE -or !$rows) {return}
    $allowed=$paths+@('AGENTS.md','Program.Tests/TESTING.md','Program/Docs/CI-CHECKS.md')
    foreach ($row in $rows) {
        if ($row -cnotmatch '^[AM]\t' -or $row.Substring(2) -cnotin $allowed) {return}
    }
    try {
        $response=gh api "repos/MarkZamore/LANMinecraft/actions/workflows/rust-check.yml/runs?head_sha=$sha&event=workflow_dispatch&status=success&per_page=1" 2>$null
        if ($LASTEXITCODE) {return}
        $run=($response | ConvertFrom-Json).workflow_runs[0]
        if ($run.head_sha -ceq $sha -and $run.head_branch -ceq 'main' -and $run.conclusion -ceq 'success' -and
            $run.event -ceq 'workflow_dispatch' -and $run.head_repository.full_name -ceq 'MarkZamore/LANMinecraft') {return $sha}
    } catch {return}
}
