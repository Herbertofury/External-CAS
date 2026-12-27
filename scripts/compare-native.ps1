# Publish a native comparison through the existing Sims 4 preview contract.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$HarnessSource,
    [Parameter(Mandatory)][string]$Configuration,
    [Parameter(Mandatory)][string]$Project,
    [string]$BaselineImage,
    [string]$BaselineReport,
    [string]$CandidateImage,
    [string]$CandidateReport,
    [string]$BaselineBundle,
    [string]$CandidateBundle,
    [ValidateSet('external-cas','internal-cas')][string]$BaselineRecipe = 'external-cas',
    [string]$BaselineState,
    [string]$CandidateState,
    [ValidateRange(0,255)][int]$Threshold = 0,
    [string]$Python = 'python'
)

$ErrorActionPreference = 'Stop'
$harness = (Resolve-Path -LiteralPath $HarnessSource).Path
$config = (Resolve-Path -LiteralPath $Configuration).Path
if (!(Test-Path -LiteralPath (Join-Path $harness 'cli_anything\sims4\__main__.py') -PathType Leaf)) {
    throw 'Choose the existing Sims 4 CLI-Anything source checkout.'
}
if (($BaselineBundle -and ($BaselineImage -or $BaselineReport -or $BaselineState)) -or
    (!$BaselineBundle -and (!$BaselineImage -or !$BaselineReport)) -or
    ($CandidateBundle -and ($CandidateImage -or $CandidateReport -or $CandidateState)) -or
    (!$CandidateBundle -and (!$CandidateImage -or !$CandidateReport))) {
    throw 'For each side, choose an existing capture bundle or one image and native receipt.'
}
if ($BaselineRecipe -eq 'internal-cas' -and
    ((!$BaselineBundle -and !$BaselineState) -or (!$CandidateBundle -and !$CandidateState))) {
    throw 'Include the separately pinned comparison state evidence for both backends.'
}

function InvokePreview([string[]]$Action) {
    $lines = & $Python -B -m cli_anything.sims4 --config $config --json --project $Project preview @Action
    $exit = $LASTEXITCODE
    $parsed = ($lines -join "`n") | ConvertFrom-Json -Depth 100
    if ($exit -ne 0 -or $parsed.ok -ne $true -or $parsed.result.ok -ne $true) {
        throw ('Sims 4 preview failed: ' + ($lines -join "`n"))
    }
    return $parsed.result
}

function CaptureArguments([string]$Recipe, [string]$Image, [string]$Report, [string]$State) {
    $parts = @('capture','--recipe',$Recipe,'--image',(Resolve-Path -LiteralPath $Image).Path,
        '--report',(Resolve-Path -LiteralPath $Report).Path,'--apply')
    if ($State) { $parts += @('--evidence',(Resolve-Path -LiteralPath $State).Path) }
    return $parts
}

function NativeConditions($Report) {
    return [ordered]@{
        simId = $Report.native_character.identity.sim_id
        simSha256 = $Report.native_character.identity.native_sha256
        revision = $Report.native_character.identity.revision
        form = $Report.native_character.identity.form
        outfitIndex = $Report.native_character.identity.outfit_index
        poseTick = $Report.pose_tick
        playing = $Report.playing
        camera = @($Report.camera.yaw, $Report.camera.pitch, $Report.camera.distance) + @($Report.camera.target)
        sourceCamera = $Report.source_cas_camera.source_orbital_and_fov_equations
        fovDegrees = $Report.source_cas_camera.fov_degrees
        dimensions = @($Report.capture.width, $Report.capture.height)
        room = $Report.native_room_status
        roomSelection = $Report.room_selection.request
        lighting = $Report.installed_cas_active_lighting
        graphics = "$($Report.gpu_adapter.name)/$($Report.gpu_adapter.backend)"
        uiTab = $Report.ui_tab
        uiSource = $Report.installed_ui_status
        assetRoots = $Report.native_character.identity.roots
        diagnosticPackages = $Report.native_character.identity.diagnostic_packages
        modelYaw = $Report.model_yaw
        framingOffset = $Report.framing_offset
    }
}

$previousPythonPath = $env:PYTHONPATH
try {
    $env:PYTHONPATH = $harness
    if (!$BaselineBundle) {
        $BaselineBundle = (InvokePreview (CaptureArguments $BaselineRecipe $BaselineImage $BaselineReport $BaselineState)).bundle_id
    }
    if (!$CandidateBundle) {
        $CandidateBundle = (InvokePreview (CaptureArguments 'external-cas' $CandidateImage $CandidateReport $CandidateState)).bundle_id
    }
    $diff = InvokePreview @('diff','--baseline',$BaselineBundle,'--candidate',$CandidateBundle,
        '--threshold',"$Threshold",'--apply')
}
finally {
    $env:PYTHONPATH = $previousPythonPath
}

$sourceBundles = (Get-Content -LiteralPath $diff.manifest_path -Raw | ConvertFrom-Json -Depth 100).source_bundles
$baselineManifest = Get-Content -LiteralPath $sourceBundles[0].manifest_path -Raw | ConvertFrom-Json -Depth 100
$candidateManifest = Get-Content -LiteralPath $sourceBundles[1].manifest_path -Raw | ConvertFrom-Json -Depth 100
if ($baselineManifest.recipe -ne $BaselineRecipe -or $candidateManifest.recipe -ne 'external-cas') {
    throw 'The retained sources do not have the requested renderer types.'
}
$candidateNative = Get-Content -Raw -LiteralPath (
    Join-Path (Split-Path -Parent $sourceBundles[1].manifest_path) 'artifacts/native.json') |
    ConvertFrom-Json -Depth 100
$baselineNative = Get-Content -Raw -LiteralPath (
    Join-Path (Split-Path -Parent $sourceBundles[0].manifest_path) 'artifacts/native.json') |
    ConvertFrom-Json -Depth 100
$conditions = @()
$unobserved = @()
if ($BaselineRecipe -eq 'external-cas') {
    $before = NativeConditions $baselineNative
    $after = NativeConditions $candidateNative
    $unobserved = @($before.Keys | Where-Object { ($null -eq $before[$_]) -xor ($null -eq $after[$_]) })
    $conditions = @($before.Keys | Where-Object {
        $_ -notin $unobserved -and (ConvertTo-Json -InputObject $before[$_] -Depth 20 -Compress) -cne
        (ConvertTo-Json -InputObject $after[$_] -Depth 20 -Compress)
    })
}

[ordered]@{
    scope = if ($BaselineRecipe -eq 'internal-cas') { 'internal-versus-external frame observation' }
            else { 'external-versus-external frame observation' }
    baselineBundle = $sourceBundles[0].manifest_path
    candidateBundle = $sourceBundles[1].manifest_path
    diff = $diff
    measuredExternalConditionDifferences = $conditions
    unavailableExternalConditionMetadata = $unobserved
    baselineNativeProfile = $baselineNative.profile
    candidateNativeProfile = $candidateNative.profile
    completeCasParityVerified = $false
} | ConvertTo-Json -Depth 40
