param(
    [string]$SourceRevisionId = "",
    [string]$PublishDir = "",
    [int]$ReleaseNumber = 0,
    [switch]$NoRestore,
    # Leaves bin/obj in place. Locally they are swept so the checkout stays
    # clean; on a build agent the checkout is thrown away, the sweep only costs
    # seconds, and the resulting build metadata is needed by later checks.
    [switch]$KeepBuildOutput,
    [string]$StagingDirectory = ''
)

$ErrorActionPreference = "Stop"
$env:MSBUILDDISABLENODEREUSE = "1"
$programDir = Split-Path -Parent $PSCommandPath
$projectRoot = Split-Path -Parent $programDir
$projectFile = Join-Path $programDir "Minecraft.csproj"
$desktopLock = Get-Content -LiteralPath (Join-Path $projectRoot 'tools/desktop-components.lock.json') -Raw | ConvertFrom-Json
$desktopRuntime = @($desktopLock.components | Where-Object kind -CEQ 'desktop-runtime')
if ($desktopRuntime.Count -ne 1 -or $desktopRuntime[0].runtimeVersion -notmatch '^10\.0\.[0-9]+$') {
    throw 'The publisher requires an exact .NET 10 Desktop Runtime pin.'
}
$desktopVersionProperty = '-p:RuntimeFrameworkVersion=' + $desktopRuntime[0].runtimeVersion
$buildRoots = @(
    (Join-Path $programDir "bin"),
    (Join-Path $programDir "obj"),
    (Join-Path $programDir "Build"),
    (Join-Path $programDir "Patch\bin"),
    (Join-Path $programDir "Patch\obj"),
    (Join-Path $projectRoot "Minecraft\Personal\Build")
)

function Remove-BuildRoot([string]$buildRoot, [bool]$throwOnFailure) {
    $lastCleanupError = $null
    for ($attempt = 0; $attempt -lt 5 -and (Test-Path -LiteralPath $buildRoot -PathType Container); $attempt++) {
        try {
            Remove-Item -LiteralPath ('\\?\' + [System.IO.Path]::GetFullPath($buildRoot)) -Recurse -Force -ErrorAction Stop
            $lastCleanupError = $null
        } catch {
            $lastCleanupError = $_
        }
        if (Test-Path -LiteralPath $buildRoot -PathType Container) {
            Start-Sleep -Milliseconds 500
        }
    }
    if ($throwOnFailure -and (Test-Path -LiteralPath $buildRoot -PathType Container)) {
        $detail = if ($lastCleanupError) { $lastCleanupError.Exception.Message } else { "The directory was recreated after cleanup." }
        throw "Build output could not be removed: $buildRoot. $detail"
    }
}

if ([string]::IsNullOrWhiteSpace($PublishDir)) {
    $PublishDir = $projectRoot
} elseif (-not [System.IO.Path]::IsPathRooted($PublishDir)) {
    $PublishDir = Join-Path $projectRoot $PublishDir
}
$PublishDir = [System.IO.Path]::GetFullPath($PublishDir)

if ([string]::IsNullOrWhiteSpace($SourceRevisionId)) {
    $SourceRevisionId = (& git -C $projectRoot rev-parse HEAD).Trim()
}
if ([string]::IsNullOrWhiteSpace($SourceRevisionId)) {
    throw "Source revision could not be determined."
}
if ($ReleaseNumber -eq 0 -and $env:RELEASE_NUMBER) {
    $ReleaseNumber = [int]$env:RELEASE_NUMBER
}
$ReleaseNumber = & (Join-Path $programDir 'Get-ReleaseNumber.ps1') -ExpectedNumber $ReleaseNumber
Write-Host "Release number: $ReleaseNumber"
$portableStage = if ($StagingDirectory) { [IO.Path]::GetFullPath($StagingDirectory, $projectRoot) } else {
    Join-Path $projectRoot ('artifacts\agent-runs\portable-publish-' + $ReleaseNumber + '-' + [Guid]::NewGuid().ToString('N'))
}
$stageBoundary = [IO.Path]::GetFullPath((Join-Path $projectRoot 'artifacts/agent-runs')) + [IO.Path]::DirectorySeparatorChar
if (!$portableStage.StartsWith($stageBoundary, [StringComparison]::OrdinalIgnoreCase)) { throw 'Publication staging must be an owned agent-runs directory.' }
[void][IO.Directory]::CreateDirectory($portableStage)
@{owner='Publish.ps1';purpose='Reproducible application publish and native packaging';createdUtc=[DateTime]::UtcNow.ToString('o');expectedBytes=2GB;deleteByUtc=[DateTime]::UtcNow.AddDays(1).ToString('o');requiredResults=@('native/host-build.json')} |
    ConvertTo-Json | Set-Content -LiteralPath (Join-Path $portableStage 'RUN.json') -Encoding utf8
$managedPayload = Join-Path $portableStage 'payload'
$nativeBuild = Join-Path $portableStage 'native'

try {
    if (-not $NoRestore) {
        & dotnet restore $projectFile -r win-x64 -p:Configuration=Release -p:SelfContained=false $desktopVersionProperty -p:RollForward=Disable -p:PublishSingleFile=false -p:IncludeNativeLibrariesForSelfExtract=false -p:UseAppHost=false
        if ($LASTEXITCODE -ne 0) { throw "dotnet restore failed with exit code $LASTEXITCODE." }
    }

    & dotnet build $projectFile -c Release --no-restore "-p:SourceRevisionId=$SourceRevisionId" "-p:ReleaseNumber=$ReleaseNumber" -p:SelfContained=false $desktopVersionProperty -p:RollForward=Disable -p:PublishSingleFile=false -p:IncludeNativeLibrariesForSelfExtract=false -p:UseAppHost=false
    if ($LASTEXITCODE -ne 0) { throw "dotnet build failed with exit code $LASTEXITCODE." }

    # WPF's markup pass creates a temporary assembly. Publishing without a second
    # build guarantees that the final pass-two assembly is the one bundled.
    # The small native host embeds application files, prepares the pinned
    # external components and runs the entry point in its own STA process.
    & dotnet publish $projectFile -c Release --no-build --no-restore "-p:SourceRevisionId=$SourceRevisionId" "-p:ReleaseNumber=$ReleaseNumber" "-p:PublishDir=$managedPayload" -p:SelfContained=false $desktopVersionProperty -p:RollForward=Disable -p:PublishSingleFile=false -p:IncludeNativeLibrariesForSelfExtract=false -p:UseAppHost=false
    if ($LASTEXITCODE -ne 0) { throw "dotnet publish failed with exit code $LASTEXITCODE." }
    foreach ($runtimeFile in @('hostfxr.dll','coreclr.dll','hostpolicy.dll','PresentationFramework.dll','BsDiff.dll')) {
        if (Test-Path -LiteralPath (Join-Path $managedPayload $runtimeFile)) { throw ('Unexpected file in the application payload: ' + $runtimeFile) }
    }

    $executable = Join-Path $PublishDir "LANMinecraft.exe"
    & (Join-Path $programDir 'Bootstrap\Build-PortableHost.ps1') -PayloadDirectory $managedPayload `
        -OutputExecutable $executable -ReleaseNumber $ReleaseNumber -SourceRevisionId $SourceRevisionId `
        -ArtifactsDirectory $nativeBuild
    if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
        throw "LANMinecraft.exe was not published to $PublishDir."
    }
} finally {
    if (-not $KeepBuildOutput) {
        & dotnet build-server shutdown | Out-Null
        for ($cleanupPass = 0; $cleanupPass -lt 3; $cleanupPass++) {
            Start-Sleep -Seconds 1
            foreach ($buildRoot in $buildRoots) {
                Remove-BuildRoot $buildRoot ($cleanupPass -eq 2)
            }
        }
    }
}

Write-Host "Published: $(Join-Path $PublishDir 'LANMinecraft.exe')"
