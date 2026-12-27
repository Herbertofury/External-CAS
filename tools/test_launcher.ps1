[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$OutputDirectory,
    [switch]$CheckApexPins
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$launcher = Join-Path $root 'Open-External-CAS.cmd'
$scratch = (Resolve-Path -LiteralPath (Join-Path $root '.local')).Path
$output = [IO.Path]::GetFullPath($OutputDirectory)
if (!$output.StartsWith($scratch.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Use a fresh output directory under the repository .local scratch.'
}
for ($part = $output; $part; $part = [IO.Path]::GetDirectoryName($part)) {
    $entry = Get-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
    if ($null -ne $entry -and (!$entry.PSIsContainer -or ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint))) {
        throw 'The test output requires ordinary, nonredirected directories.'
    }
}
if (Test-Path -LiteralPath $output) { throw 'Choose a fresh output directory.' }
[IO.Directory]::CreateDirectory($output) | Out-Null

function Invoke-Launcher([string[]]$LaunchArgument) {
    $outputLines = @(& $launcher @LaunchArgument)
    $exitStatus = $LASTEXITCODE
    return [pscustomobject]@{
        Code = $exitStatus
        Result = (($outputLines -join [Environment]::NewLine) | ConvertFrom-Json)
    }
}

function Assert-Launcher([bool]$Condition, [string]$Message) {
    if (!$Condition) { throw $Message }
}

function New-MockPackage([string]$Path) {
    $header = New-Object byte[] 96
    [Text.Encoding]::ASCII.GetBytes('DBPF').CopyTo($header, 0)
    [IO.File]::WriteAllBytes($Path, $header)
}

$first = Join-Path $output 'Fixture folder A'
$second = Join-Path $output 'Fixture folder B'
[IO.Directory]::CreateDirectory($first) | Out-Null
[IO.Directory]::CreateDirectory($second) | Out-Null
$mixed = Invoke-Launcher @('-Offline', '-PlanOnly', '-Page', 'transfer', '-Json', $first, $second, $first)
Assert-Launcher ($mixed.Code -eq 0 -and $mixed.Result.ok -and $mixed.Result.mode -eq 'offline' -and
    $mixed.Result.sources -eq 2 -and $mixed.Result.page -eq 'transfer') 'Multiple workspace sources did not validate.'

$rejected = @('invalid_viewport', 'missing_apex_opt_in', 'missing_portable_root')
$badViewport = Invoke-Launcher @('-Offline', '-Viewport', '12000x2', '-PlanOnly', '-Json')
$badApex = Invoke-Launcher @('-Preview', '-PlanOnly', '-Json')
$badHidden = Invoke-Launcher @('-Hidden', '-ExitOnReady', '-PlanOnly', '-Json')
foreach ($failure in @($badViewport, $badApex, $badHidden)) {
    Assert-Launcher ($failure.Code -ne 0 -and !$failure.Result.ok) 'The launcher accepted invalid arguments.'
}

$fixtureGame = Join-Path $output 'Game metadata fixture'
$fixtureBin = Join-Path $fixtureGame 'Game\Bin'
$fixtureClient = Join-Path $fixtureGame 'Data\Client'
[IO.Directory]::CreateDirectory($fixtureBin) | Out-Null
[IO.Directory]::CreateDirectory($fixtureClient) | Out-Null
[IO.File]::WriteAllBytes((Join-Path $fixtureBin 'TS4_x64.exe'), [byte[]]@(0))
$fixtureUi = Join-Path $fixtureClient 'UI.package'
$fixtureStrings = Join-Path $fixtureClient 'Strings_ENG_US.package'
New-MockPackage $fixtureUi
New-MockPackage $fixtureStrings
$fixtureDraft = Join-Path $first 'Unopened fixture.casdraft'
[IO.File]::WriteAllText($fixtureDraft, '{}')
$singleRoom = Invoke-Launcher @('-Offline', '-Room', '-GameRoot', $fixtureGame, '-PlanOnly', '-Json', $fixtureDraft)
Assert-Launcher ($singleRoom.Code -eq 0 -and $singleRoom.Result.roomRequested -and
    $singleRoom.Result.memberSelection -eq 'single_draft' -and $singleRoom.Result.page -eq 'edit') 'One draft did not select the native room.'
$exactRoom = Invoke-Launcher @('-Offline', '-Room', '-GameRoot', $fixtureGame, '-SimId', '18446744073709551615',
    '-PlanOnly', '-Json', $first, $second)
Assert-Launcher ($exactRoom.Code -eq 0 -and $exactRoom.Result.memberSelection -eq 'exact_sim_id' -and
    $exactRoom.Result.sources -eq 2) 'The native room lost an exact uint64 member selection.'
$unselectedRoom = Invoke-Launcher @('-Offline', '-Room', '-GameRoot', $fixtureGame, '-PlanOnly', '-Json', $first)
Assert-Launcher ($unselectedRoom.Code -ne 0 -and !$unselectedRoom.Result.ok) 'The native room guessed a source member.'
$rejected += 'ambiguous_room_member'

$movieSelection = Join-Path $output 'Reviewed movie fixture.json'
$moviePin = @{
    provider_path = $fixtureUi
    key = @{ type_id = 0x62ecc59a; group_id = 0; instance_id = [UInt64]::MaxValue }
    ordinal = 0
    index_sha256 = ('a' * 64)
    payload_sha256 = ('b' * 64)
}
$movieJson = ConvertTo-Json -InputObject @($moviePin) -Depth 5
[IO.File]::WriteAllText($movieSelection, $movieJson, [Text.UTF8Encoding]::new($false))
$movieHash = (Get-FileHash -LiteralPath $movieSelection -Algorithm SHA256).Hash.ToLowerInvariant()
$diagnostic = Invoke-Launcher @('-Offline', '-OriginalUI', '-GameRoot', $fixtureGame, '-MovieSelection', $movieSelection,
    '-MovieSelectionSha256', $movieHash, '-PlanOnly', '-Json', $fixtureDraft)
Assert-Launcher ($diagnostic.Code -eq 0 -and $diagnostic.Result.roomRequested -and $diagnostic.Result.originalUiRequested -and
    $diagnostic.Result.movieSelectionVerified -and @($diagnostic.Result.warnings).Count -eq 1) 'Original UI did not validate as a native room diagnostic.'
$badMovie = Invoke-Launcher @('-Offline', '-OriginalUI', '-GameRoot', $fixtureGame, '-MovieSelection', $movieSelection,
    '-MovieSelectionSha256', ('f' * 64), '-PlanOnly', '-Json', $fixtureDraft)
$badLocale = Invoke-Launcher @('-Offline', '-OriginalUI', '-GameRoot', $fixtureGame, '-Locale', 'fr_fr',
    '-PlanOnly', '-Json', $fixtureDraft)
foreach ($failure in @($badMovie, $badLocale)) {
    Assert-Launcher ($failure.Code -ne 0 -and !$failure.Result.ok) 'An unverified movie or locale was accepted.'
}
$rejected += @('wrong_movie_pin', 'unqualified_locale')

$apex = $null
$active = $null
if ($CheckApexPins) {
    $apex = Invoke-Launcher @('-Apex', '-Preview', '-PlanOnly', '-Json')
    Assert-Launcher ($apex.Code -eq 0 -and $apex.Result.ok -and $apex.Result.mode -eq 'apex' -and
        $apex.Result.apexNativePinsVerified -gt 0 -and $apex.Result.planOnly) 'The available Apex binding did not verify.'
    $badPin = Invoke-Launcher @('-Apex', '-ApexCliSha256', ('f' * 64), '-PlanOnly', '-Json')
    Assert-Launcher ($badPin.Code -ne 0 -and !$badPin.Result.ok) 'The launcher accepted a different CLI digest.'
    $active = Invoke-Launcher @('-Apex', '-OpenActive', '-Room', '-UseConfiguredGameRoot', '-PlanOnly', '-Json')
    Assert-Launcher ($active.Code -eq 0 -and $active.Result.openActiveRequested -and $active.Result.roomRequested -and
        $active.Result.page -eq 'live' -and $active.Result.memberSelection -eq 'live_active' -and
        $active.Result.gameRootSource -eq 'apex_config') 'The active Apex room plan did not use the verified game path.'
    $offlineRoot = Invoke-Launcher @('-Offline', '-Room', '-UseConfiguredGameRoot', '-PlanOnly', '-Json', $fixtureDraft)
    Assert-Launcher ($offlineRoot.Code -eq 0 -and $offlineRoot.Result.mode -eq 'offline' -and
        $offlineRoot.Result.gameRootSource -eq 'apex_config') 'Using the configured root changed the offline binding.'
    $wrongPage = Invoke-Launcher @('-Apex', '-OpenActive', '-Page', 'edit', '-PlanOnly', '-Json')
    Assert-Launcher ($wrongPage.Code -ne 0 -and !$wrongPage.Result.ok) 'The active Apex draft accepted a non-Live page.'
    $rejected += 'wrong_apex_pin'
    $rejected += 'wrong_active_page'
}

$reportPath = Join-Path $output 'workspace-report.json'
$portableData = Join-Path $output 'Isolated portable data'
$run = Invoke-Launcher @('-Offline', '-Hidden', '-ExitOnReady', '-PortableRoot', $portableData,
    '-Report', $reportPath, '-TimeoutSeconds', '90', '-Json')
Assert-Launcher ($run.Code -eq 0 -and $run.Result.ok -and $run.Result.exitCode -eq 0) 'The hidden offline release launch failed.'
$report = Get-Content -LiteralPath $reportPath -Raw | ConvertFrom-Json
Assert-Launcher ($report.workspace.ready -eq $true -and $report.workspace.page -eq 'Library' -and
    $report.workspace.catalog -eq 0 -and $report.workspace.tabs -eq 0 -and
    $report.workspace.apex_owner_connected -eq $false -and $report.workspace.game_view.active -eq $false -and
    $report.capture.status -eq 'not_requested' -and @($report.errors).Count -eq 0) 'The native report did not confirm an empty offline workspace.'

$reportHash = (Get-FileHash -LiteralPath $reportPath -Algorithm SHA256).Hash.ToLowerInvariant()
$collision = Invoke-Launcher @('-Offline', '-Hidden', '-ExitOnReady', '-PortableRoot', $portableData,
    '-Report', $reportPath, '-PlanOnly', '-Json')
Assert-Launcher ($collision.Code -ne 0 -and !$collision.Result.ok -and
    (Get-FileHash -LiteralPath $reportPath -Algorithm SHA256).Hash -ieq $reportHash) 'The launcher accepted an existing report path.'

$receipt = [ordered]@{
    schema = 'external-cas-launcher-test/1'
    passed = $true
    releaseSha256 = $run.Result.binarySha256
    workspaceReportSha256 = $reportHash
    workspaceReadyMs = $report.ready_after_ms
    processElapsedMs = $run.Result.elapsedMs
    multipleSources = $mixed.Result.sources
    rejected = @($rejected + @('existing_report'))
    apexPlanVerified = $null -ne $apex
    apexNativePinsVerified = $(if ($apex) { $apex.Result.apexNativePinsVerified } else { 0 })
    exactRoomPlanVerified = $exactRoom.Result.roomRequested
    originalUiPlanVerified = $diagnostic.Result.movieSelectionVerified
    openActivePlanVerified = $null -ne $active
    gameContacted = $false
}
$receipt | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $output 'launcher-receipt.json') -Encoding UTF8
$receipt | ConvertTo-Json -Compress
