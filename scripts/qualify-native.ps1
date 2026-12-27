# Capture one real whole-Sim run using the installed sources and a pinned build.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Project,
    [Parameter(Mandatory)][string]$GameRoot,
    [Parameter(Mandatory)][ValidatePattern('^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$')][string]$RunName,
    [Parameter(Mandatory)][ValidatePattern('^[a-fA-F0-9]{64}$')][string]$ExpectedBinarySha256,
    [string]$Binary,
    [ValidateRange(1,300)][int]$Frames = 24,
    [ValidateRange(1,1800)][int]$TimeoutSeconds = 240,
    [string]$UiAssets
)

$ErrorActionPreference = 'Stop'
function OrdinaryPath([string]$Path, [bool]$Directory) {
    $item = Get-Item -LiteralPath $Path -Force
    if ($item.PSIsContainer -ne $Directory) { throw "Unexpected file type: $Path" }
    $fullName = $item.FullName
    while ($item) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Linked path: $($item.FullName)" }
        $item = if ($item.PSIsContainer) { $item.Parent } else { $item.Directory }
    }
    return $fullName
}

function MakeDirectory([string]$Path) {
    [IO.Directory]::CreateDirectory($Path) | Out-Null
    return OrdinaryPath $Path $true
}

function Digest([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

$workspace = OrdinaryPath (Join-Path $PSScriptRoot '..') $true
$projectPath = OrdinaryPath $Project $true
$gamePath = OrdinaryPath $GameRoot $true
$manifest = OrdinaryPath (Join-Path $projectPath 'ExternalCasProject.json') $false
if (!$Binary) { $Binary = Join-Path $workspace 'target\release\external-cas.exe' }
$binaryPath = OrdinaryPath $Binary $false
if ([IO.Path]::GetFileName($binaryPath) -ine 'external-cas.exe') { throw 'Use the Native External CAS executable.' }
$binaryHash = Digest $binaryPath
if ($binaryHash -ine $ExpectedBinarySha256) { throw 'The native executable does not match the selected SHA-256.' }
if ($UiAssets) { $UiAssets = OrdinaryPath $UiAssets $false }
$manifestHash = Digest $manifest

$localRoot = MakeDirectory (Join-Path $workspace '.local')
$scratch = MakeDirectory (Join-Path $localRoot 'profile-release')
$scope = $scratch.TrimEnd('\') + '\'
foreach ($protected in @($projectPath, $gamePath)) {
    $protectedPrefix = $protected.TrimEnd('\') + '\'
    if ($scope.StartsWith($protectedPrefix, [StringComparison]::OrdinalIgnoreCase) -or
        $protectedPrefix.StartsWith($scope, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'The diagnostic output and sources require separately scoped directories.'
    }
}
$cache = MakeDirectory (Join-Path $scratch 'native-cache')
$temp = MakeDirectory (Join-Path $scratch 'tmp')
$catalog = Join-Path $cache 'catalog.sqlite'
$prepared = Join-Path $cache 'prepared.sqlite'
$room = Join-Path $cache 'room.sqlite'
$traits = Join-Path $cache 'traits.sqlite'
$databases = @($catalog, $prepared, $room, $traits)
foreach ($database in $databases) {
    foreach ($path in @($database, "$database-wal", "$database-shm", "$database-journal")) {
        if (Test-Path -LiteralPath $path) { OrdinaryPath $path $false | Out-Null }
    }
}

$output = Join-Path $scratch $RunName
if (Test-Path -LiteralPath $output) { throw 'Select a fresh run name. Existing results are retained.' }
New-Item -ItemType Directory -Path $output -ErrorAction Stop | Out-Null
$output = OrdinaryPath $output $true
$report = Join-Path $output 'report.json'
$frame = Join-Path $output 'frame.png'
$arguments = @('--hidden','--exit-on-ready','--project',$projectPath,'--game-root',$gamePath,
    '--sim-view','--tab','sims','--profile-frames',"$Frames",'--report',$report,'--capture',$frame)
if ($UiAssets) { $arguments += @('--ui-assets', $UiAssets) }

$start = [Diagnostics.ProcessStartInfo]::new()
$start.FileName = $binaryPath
$start.WorkingDirectory = $output
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$start.WindowStyle = [Diagnostics.ProcessWindowStyle]::Hidden
$start.RedirectStandardOutput = $true
$start.RedirectStandardError = $true
$start.Environment['LOCALAPPDATA'] = $cache
$start.Environment['EXTERNAL_CAS_CATALOG_PATH'] = $catalog
$start.Environment['EXTERNAL_CAS_PREPARED_PATH'] = $prepared
$start.Environment['EXTERNAL_CAS_ROOM_PATH'] = $room
$start.Environment['EXTERNAL_CAS_TRAIT_REGISTRY_PATH'] = $traits
[void]$start.Environment.Remove('EXTERNAL_CAS_SCAN_PROFILE')
[void]$start.Environment.Remove('EXTERNAL_CAS_UI_SNAPSHOT_PATH')
$start.Environment['TEMP'] = $temp
$start.Environment['TMP'] = $temp
foreach ($argument in $arguments) { $start.ArgumentList.Add($argument) }
$cacheFilesAtStart = @($databases | Where-Object { Test-Path -LiteralPath $_ } | ForEach-Object {
    [ordered]@{ name = [IO.Path]::GetFileName($_); bytes = (Get-Item -LiteralPath $_).Length }
})
$samples = [Collections.Generic.List[object]]::new()
$stdoutFile = [IO.File]::Open((Join-Path $output 'stdout.log'), [IO.FileMode]::CreateNew)
$stderrFile = [IO.File]::Open((Join-Path $output 'stderr.log'), [IO.FileMode]::CreateNew)
$launchUtc = [DateTimeOffset]::UtcNow
$watch = [Diagnostics.Stopwatch]::StartNew()
$timedOut = $false
$process = $null
try {
    $process = [Diagnostics.Process]::Start($start)
    $stdout = $process.StandardOutput.BaseStream.CopyToAsync($stdoutFile)
    $stderr = $process.StandardError.BaseStream.CopyToAsync($stderrFile)
    while (!$process.WaitForExit(100)) {
        $process.Refresh()
        if ($process.HasExited) { break }
        $samples.Add([pscustomobject][ordered]@{
            elapsedMs = $watch.Elapsed.TotalMilliseconds
            workingSetBytes = $process.WorkingSet64
            privateBytes = $process.PrivateMemorySize64
            cpuSeconds = $process.TotalProcessorTime.TotalSeconds
        })
        if ($watch.Elapsed.TotalSeconds -gt $TimeoutSeconds) {
            $timedOut = $true
            try { $process.Kill($true) } catch [InvalidOperationException] {
                if (!$process.HasExited) { throw }
            }
            break
        }
    }
    $process.WaitForExit()
    $watch.Stop()
    [void]$stdout.GetAwaiter().GetResult()
    [void]$stderr.GetAwaiter().GetResult()
    $exit = $process.ExitCode
}
finally {
    $stderrFile.Dispose()
    $stdoutFile.Dispose()
    if ($process) { $process.Dispose() }
}

$observed = $null
$reportError = $null
if (Test-Path -LiteralPath $report) {
    try { $observed = Get-Content -Raw -LiteralPath $report | ConvertFrom-Json -Depth 100 }
    catch { $reportError = $_.Exception.Message }
}
$summary = [ordered]@{
    privateEvidence = $true
    qualificationScope = 'Native standalone whole-Sim diagnostic'
    launchUtc = $launchUtc.ToString('o')
    binarySha256 = $binaryHash
    binaryUnchanged = (Digest $binaryPath) -eq $binaryHash
    projectManifestSha256 = $manifestHash
    projectManifestUnchanged = (Digest $manifest) -eq $manifestHash
    timedOut = $timedOut
    exitCode = $exit
    wallMs = $watch.Elapsed.TotalMilliseconds
    arguments = $arguments
    cacheFilesAtStart = $cacheFilesAtStart
    requestedFrames = $Frames
    peakObservedWorkingSetBytes = ($samples | Measure-Object -Property workingSetBytes -Maximum).Maximum
    peakObservedPrivateBytes = ($samples | Measure-Object -Property privateBytes -Maximum).Maximum
    sampleCount = $samples.Count
    nativeCapture = $observed.capture
    frameSha256 = if (Test-Path -LiteralPath $frame) { Digest $frame } else { $null }
    reportSha256 = if (Test-Path -LiteralPath $report) { Digest $report } else { $null }
    nativeProfile = $observed.profile
    nativeReadyMs = $observed.initial_ready_ms
    nativeGpuAdapter = $observed.gpu_adapter
    nativeRenderer = $observed.renderer
    nativeReportError = $reportError
    nativeErrors = $observed.errors
    completeNativeCharacterQualified = $observed.native_character.native_qualified -eq $true
    completeCasParityVerified = $false
}
ConvertTo-Json -InputObject $samples.ToArray() -Depth 6 |
    Set-Content -LiteralPath (Join-Path $output 'memory-samples.json') -Encoding utf8
$summary | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath (Join-Path $output 'run.json') -Encoding utf8
$summary | ConvertTo-Json -Depth 12
if ($timedOut -or $exit -ne 0 -or !$summary.binaryUnchanged -or !$summary.projectManifestUnchanged -or
    !$summary.frameSha256 -or $observed.application -ne 'External CAS' -or
    $observed.capture.status -ne 'saved' -or $observed.whole_sim_view -ne $true -or
    !$observed.native_character.identity -or $observed.profile.frames -ne $Frames) {
    throw "The whole-Sim diagnostic did not qualify. Private evidence is retained at $output"
}
