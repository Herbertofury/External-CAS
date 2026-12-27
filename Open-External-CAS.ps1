[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$Source = @(),
    [ValidateSet('library', 'edit', 'transfer', 'history', 'live')]
    [string]$Page = 'library',
    [string]$SimId,
    [switch]$OpenAll,
    [switch]$Room,
    [switch]$OpenActive,
    [string]$GameRoot,
    [switch]$UseConfiguredGameRoot,
    [switch]$OriginalUI,
    [string]$Locale = 'en_us',
    [string]$LocaleStrings,
    [string]$MovieRoot = 'UIContainer',
    [string]$MovieSelection,
    [string]$MovieSelectionSha256,
    [string[]]$AssetRoot = @(),
    [string]$PortableRoot,
    [string]$Viewport,
    [switch]$Offline,
    [switch]$Apex,
    [switch]$Preview,
    [string]$ApexCli,
    [string]$ApexCliSha256,
    [string]$ApexConfig,
    [string]$Binary,
    [string]$BinarySha256,
    [string]$Report,
    [switch]$Hidden,
    [switch]$ExitOnReady,
    [ValidateRange(1, 900)][int]$TimeoutSeconds = 120,
    [switch]$PlanOnly,
    [switch]$Json
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

# The local installed CLI was reviewed against this exact launcher digest.
$reviewedApexCliSha256 = '74c4a3819d2d2cad1ea1dccb2b6762da9d996b3ac1aa75e961ca7cb6cf8b98ca'

function Get-FullLocalPath([string]$Path, [string]$Label) {
    if ([string]::IsNullOrWhiteSpace($Path)) { throw "Provide $Label." }
    if (![IO.Path]::IsPathRooted($Path)) {
        $Path = Join-Path (Get-Location).ProviderPath $Path
    }
    $full = [IO.Path]::GetFullPath($Path)
    if ($full -notmatch '^[A-Za-z]:\\' -or $full.Substring(2).Contains(':')) {
        throw "$Label requires a local drive path."
    }
    if ([IO.DriveInfo]::new([IO.Path]::GetPathRoot($full)).DriveType -eq [IO.DriveType]::Network) {
        throw "$Label requires local storage."
    }
    return $full
}

function Assert-PlainPath([string]$FullPath, [string]$Label) {
    $chain = [Collections.Generic.Stack[string]]::new()
    for ($part = $FullPath; $part; $part = [IO.Path]::GetDirectoryName($part)) {
        $chain.Push($part)
    }
    while ($chain.Count -ne 0) {
        $part = $chain.Pop()
        $item = Get-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
        if ($null -eq $item) { break }
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "$Label cannot use a redirected file or directory."
        }
        if ($chain.Count -ne 0 -and !$item.PSIsContainer) {
            throw "$Label has a file in its directory path."
        }
    }
}

function Get-LocalItem([string]$Path, [string]$Label, [string]$Kind = 'Either') {
    $full = Get-FullLocalPath $Path $Label
    Assert-PlainPath $full $Label
    $item = Get-Item -LiteralPath $full -Force -ErrorAction SilentlyContinue
    if ($null -eq $item) { throw "$Label was not found. Check the selected path." }
    if (($Kind -eq 'File' -and $item.PSIsContainer) -or ($Kind -eq 'Directory' -and !$item.PSIsContainer)) {
        throw "$Label must be a $($Kind.ToLowerInvariant())."
    }
    return $item
}

function Get-OutputPath([string]$Path, [string]$Label, [switch]$Directory) {
    $full = Get-FullLocalPath $Path $Label
    Assert-PlainPath $full $Label
    if (($full -split '\\') -match '^(Electronic Arts|The Sims 4(?: Do Not.*)?|Saves|Mods|Tray)$') {
        throw "$Label requires an app-owned location outside game data."
    }
    if ($Directory) {
        if ((Test-Path -LiteralPath $full) -and !(Test-Path -LiteralPath $full -PathType Container)) {
            throw "$Label must be a directory."
        }
    } elseif ([IO.Path]::GetExtension($full) -ine '.json' -or (Test-Path -LiteralPath $full)) {
        throw "$Label requires a new .json file."
    } else {
        $null = Get-LocalItem ([IO.Path]::GetDirectoryName($full)) "$Label directory" Directory
    }
    return $full
}

function Test-Sha256([string]$Value) {
    return $Value -match '\A[0-9a-fA-F]{64}\z' -and $Value -notmatch '\A0{64}\z'
}

function Get-Sha256([string]$Path) {
    $stream = [IO.File]::OpenRead($Path)
    try {
        $algorithm = [Security.Cryptography.SHA256]::Create()
        try {
            return [BitConverter]::ToString($algorithm.ComputeHash($stream)).Replace('-', '').ToLowerInvariant()
        } finally {
            $algorithm.Dispose()
        }
    } finally {
        $stream.Dispose()
    }
}

function Assert-Pin([string]$Path, [string]$Pin, [string]$Label) {
    if (!(Test-Sha256 $Pin) -or (Get-Sha256 $Path) -ine $Pin) {
        throw "$Label differs from its approved SHA-256. Select the reviewed build."
    }
}

function Get-PropertyValue($Object, [string]$Name) {
    $property = $Object.PSObject.Properties[$Name]
    if ($null -ne $property) { return $property.Value }
    return $null
}

function Get-ApexBinding([string]$ApexRoot, [switch]$AssetsOnly) {
    if ($ApexCli -and !$ApexCliSha256) {
        throw 'Provide the approved hash with -ApexCliSha256 when selecting a custom Apex CLI.'
    }
    $cliPath = if ($ApexCli) { $ApexCli } else { Join-Path $ApexRoot '.local\agent-runtime\Scripts\cli-anything-sims4.exe' }
    $configPath = if ($ApexConfig) { $ApexConfig } else { Join-Path $ApexRoot '.local\agent-runtime\sims4.local.json' }
    $pin = if ($ApexCliSha256) { $ApexCliSha256.ToLowerInvariant() } else { $reviewedApexCliSha256 }
    $cli = Get-LocalItem $cliPath 'Apex CLI executable' File
    if ($cli.Extension -ine '.exe') { throw 'Select the installed Apex CLI .exe.' }
    Assert-Pin $cli.FullName $pin 'Apex CLI'
    $private = Get-LocalItem $configPath 'private Apex configuration' File
    if ($private.Extension -ine '.json' -or $private.Length -le 0 -or $private.Length -gt 262144) {
        throw 'Choose a bounded private Apex JSON configuration.'
    }
    $config = Get-Content -LiteralPath $private.FullName -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($null -eq $config -or (Get-PropertyValue $config 'schema') -cne 'sims4/1') {
        throw 'The private Apex configuration must use schema sims4/1.'
    }
    $scopes = @(Get-PropertyValue $config 'scopes')
    if ($scopes -cnotcontains 'read') { throw 'The private Apex configuration must grant read access.' }
    $roots = @{}
    foreach ($field in @('apex', 'workspace', 'scratch')) {
        $value = Get-PropertyValue $config $field
        if ($value -isnot [string] -or ![IO.Path]::IsPathRooted($value)) {
            throw 'Apex configuration roots must be explicit local directories.'
        }
        $roots[$field] = (Get-LocalItem $value "Apex $field root" Directory).FullName
    }
    if (!$ApexConfig -and $roots.apex.TrimEnd('\') -ine $ApexRoot.TrimEnd('\')) {
        throw 'The default Apex configuration belongs to another checkout.'
    }
    $workspace = $roots.workspace.TrimEnd('\') + '\'
    $scratch = $roots.scratch.TrimEnd('\') + '\'
    if ($workspace.StartsWith($scratch, [StringComparison]::OrdinalIgnoreCase) -or
        $scratch.StartsWith($workspace, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'The Apex workspace and scratch directories must be separate.'
    }
    if (!$AssetsOnly) {
        $state = Get-PropertyValue $config 'state'
        if ($state -isnot [string] -or ![IO.Path]::IsPathRooted($state)) {
            throw 'An Apex launch requires a configured disposable runtime journal.'
        }
        $null = Get-LocalItem $state 'Apex runtime journal' File
    }
    $pins = Get-PropertyValue $config 'pins'
    if ($null -eq $pins) { throw 'The private Apex configuration is missing native executable pins.' }
    $verifiedPins = 0
    foreach ($entry in $pins.PSObject.Properties) {
        if ($entry.Name -cnotin @('external', 'editor', 'save_editor', 'link', 'cas_link', 'transfer')) {
            throw 'The private Apex configuration contains an unknown native executable pin.'
        }
        $value = Get-PropertyValue $config $entry.Name
        if ($value -isnot [string] -or ![IO.Path]::IsPathRooted($value)) {
            throw 'Each pinned Apex native tool requires an explicit local executable.'
        }
        $native = Get-LocalItem $value "Pinned Apex $($entry.Name)" File
        if ($native.Extension -ine '.exe') { throw 'An Apex native executable pin does not target an .exe.' }
        Assert-Pin $native.FullName $entry.Value "Apex $($entry.Name)"
        $verifiedPins++
    }
    if ($verifiedPins -eq 0) { throw 'The private Apex configuration has no native executable pins.' }
    return [pscustomobject]@{
        Cli = $cli.FullName
        Pin = $pin
        Config = $private.FullName
        GameRoot = Get-PropertyValue $config 'game'
        LiveGranted = $scopes -ccontains 'live'
        VerifiedPins = $verifiedPins
    }
}

function Get-GameInstallation([string]$Path) {
    $game = Get-LocalItem $Path 'Sims 4 installation' Directory
    $null = Get-LocalItem (Join-Path $game.FullName 'Game\Bin\TS4_x64.exe') 'installed Sims 4 executable' File
    return $game.FullName
}

function Get-DbpfPackage([string]$Path, [string]$Label) {
    $package = Get-LocalItem $Path $Label File
    if ($package.Extension -ine '.package' -or $package.Length -lt 96) {
        throw "$Label requires a native .package file."
    }
    $stream = [IO.File]::OpenRead($package.FullName)
    try {
        $magic = New-Object byte[] 4
        if ($stream.Read($magic, 0, 4) -ne 4 -or [Text.Encoding]::ASCII.GetString($magic) -cne 'DBPF') {
            throw "$Label does not have a valid DBPF header."
        }
    } finally {
        $stream.Dispose()
    }
    return $package.FullName
}

function Assert-MovieInteger($Value, [UInt64]$Maximum, [string]$Label) {
    $number = [UInt64]0
    # Windows PowerShell represents integers above Int64 as exact Decimal.
    # TryParse still rejects a decimal point and protects the original u64.
    if ($null -eq $Value -or $Value -is [string] -or $Value -is [bool] -or $Value -is [double] -or
        $Value -is [single] -or
        ![UInt64]::TryParse([string]$Value, [ref]$number) -or $number -gt $Maximum) {
        throw "A movie selection requires an exact unsigned $Label."
    }
    return $number
}

function Get-MovieSelection([string]$Path, [string]$Pin) {
    $manifest = Get-LocalItem $Path 'reviewed movie selection' File
    if ($manifest.Extension -ine '.json' -or $manifest.Length -le 0 -or $manifest.Length -gt 262144) {
        throw 'A reviewed movie selection must be a bounded JSON file.'
    }
    $lease = [IO.File]::OpenRead($manifest.FullName)
    try {
        Assert-Pin $manifest.FullName $Pin 'Reviewed movie selection'
        $raw = [IO.File]::ReadAllBytes($manifest.FullName)
        if ($raw.Length -ge 3 -and $raw[0] -eq 239 -and $raw[1] -eq 187 -and $raw[2] -eq 191) {
            throw 'The reviewed movie selection must use UTF-8 without a byte-order mark.'
        }
        $document = [Text.UTF8Encoding]::new($false, $true).GetString($raw)
        if (!$document.TrimStart().StartsWith('[')) { throw 'The movie selection must be a JSON array.' }
        $parsed = $document | ConvertFrom-Json
        $providers = @($parsed)
        if ($providers.Count -lt 1 -or $providers.Count -gt 128) { throw 'Choose 1 to 128 reviewed movie providers.' }
        $keys = [Collections.Generic.HashSet[UInt64]]::new()
        foreach ($provider in $providers) {
            if ($null -eq $provider) { throw 'The movie selection contains an invalid provider.' }
            $pathValue = Get-PropertyValue $provider 'provider_path'
            $key = Get-PropertyValue $provider 'key'
            if ($pathValue -isnot [string] -or ![IO.Path]::IsPathRooted($pathValue) -or $null -eq $key -or
                !(Test-Sha256 (Get-PropertyValue $provider 'index_sha256')) -or
                !(Test-Sha256 (Get-PropertyValue $provider 'payload_sha256'))) {
                throw 'Choose exact local GFX provider paths, resource keys and SHA-256 pins.'
            }
            $type = Assert-MovieInteger (Get-PropertyValue $key 'type_id') ([UInt32]::MaxValue) 'resource type'
            $group = Assert-MovieInteger (Get-PropertyValue $key 'group_id') ([UInt32]::MaxValue) 'resource group'
            $instance = Assert-MovieInteger (Get-PropertyValue $key 'instance_id') ([UInt64]::MaxValue) 'resource instance'
            $null = Assert-MovieInteger (Get-PropertyValue $provider 'ordinal') ([UInt32]::MaxValue) 'resource ordinal'
            if ($type -ne 0x62ecc59a -or $group -ne 0 -or !$keys.Add($instance)) {
                throw 'Movie providers must have distinct native GFX keys in group zero.'
            }
            $null = Get-DbpfPackage $pathValue 'Selected movie provider'
        }
    } finally {
        $lease.Dispose()
    }
    return $manifest.FullName
}

function ConvertTo-WindowsArgument([string]$Value) {
    # Preserve spaces, embedded quotes, and terminal backslashes for a direct
    # CreateProcess call when Windows PowerShell has no ArgumentList property.
    $escaped = [regex]::Replace($Value, '(\\*)"', '$1$1\"')
    $escaped = [regex]::Replace($escaped, '(\\+)$', '$1$1')
    return '"' + $escaped + '"'
}

try {
    $openRoom = $Room -or $OriginalUI
    $originalWarning = 'Original UI inspection is diagnostic and incomplete. Some host bindings remain unresolved.'
    if ($Offline -and $Apex) { throw 'Choose offline or Apex for this launch.' }
    if (!$Apex -and ($Preview -or $OpenActive -or (!$UseConfiguredGameRoot -and ($ApexCli -or $ApexCliSha256 -or $ApexConfig)))) {
        throw 'Apex settings require the explicit -Apex option.'
    }
    if ($OpenActive -and ($Preview -or $SimId -or $OpenAll -or $Source.Count -gt 0)) {
        throw 'Choose the current Apex Sim or a separate source selection.'
    }
    if ($OpenActive -and $PSBoundParameters.ContainsKey('Page') -and $Page -ine 'live') {
        throw '-OpenActive requires the Live workspace page.'
    }
    if ($Preview -and $openRoom) { throw 'Choose the native room or the Apex game preview.' }
    if ($openRoom -and $OpenAll) { throw 'The native room requires one exact Sim.' }
    if ($GameRoot -and $UseConfiguredGameRoot) { throw 'Choose an explicit or configured game root.' }
    if ($openRoom -and !$GameRoot -and !$UseConfiguredGameRoot) {
        throw 'The native room requires -GameRoot or -UseConfiguredGameRoot.'
    }
    if (!$OriginalUI -and ($LocaleStrings -or $MovieSelection -or $MovieSelectionSha256 -or
            $PSBoundParameters.ContainsKey('Locale') -or $PSBoundParameters.ContainsKey('MovieRoot'))) {
        throw 'Source movie and locale settings require -OriginalUI.'
    }
    if ($OriginalUI -and ($Locale -ine 'en_us' -or $MovieRoot -notmatch '\A[A-Za-z][A-Za-z0-9_-]{0,127}\z')) {
        throw 'Use the qualified en_us locale and an original movie name such as UIContainer.'
    }
    if ([bool]$MovieSelection -ne [bool]$MovieSelectionSha256) {
        throw 'Provide both -MovieSelection and its approved -MovieSelectionSha256.'
    }
    if ($Hidden -and (!$ExitOnReady -or !$PortableRoot)) {
        throw 'A hidden launch requires -ExitOnReady and an explicit -PortableRoot.'
    }
    if (($Preview -or $OpenActive) -and $Hidden) {
        throw 'Opening the active Apex Sim or game preview requires a visible Apex launch.'
    }
    if (!$Binary) {
        $portableExe = Join-Path $PSScriptRoot 'external-cas.exe'
        $diagnosticExe = Join-Path $PSScriptRoot 'target\debug\external-cas.exe'
        $Binary = if (Test-Path -LiteralPath $portableExe -PathType Leaf) {
            $portableExe
        } elseif ($MovieSelection -and (Test-Path -LiteralPath $diagnosticExe -PathType Leaf)) {
            $diagnosticExe
        } else {
            Join-Path $PSScriptRoot 'target\release\external-cas.exe'
        }
    }
    $exe = Get-LocalItem $Binary 'External CAS release executable' File
    if ($exe.Name -ine 'external-cas.exe') { throw 'Select external-cas.exe from the reviewed release.' }

    $arguments = [Collections.Generic.List[string]]::new()
    $arguments.Add('--workspace')
    $arguments.Add('--workspace-page')
    $launchPage = if ($Preview -or $OpenActive) { 'live' } elseif ($openRoom -and !$PSBoundParameters.ContainsKey('Page')) {
        'edit'
    } else { $Page.ToLowerInvariant() }
    $arguments.Add($launchPage)
    $sources = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $singleDraft = $false
    foreach ($inputPath in $Source) {
        $item = Get-LocalItem $inputPath 'workspace source'
        if (!$item.PSIsContainer -and $item.Name -notmatch '\.(?:save(?:\.ver[0-4])?|casdraft)\z') {
            throw 'Select a Sims save, External CAS draft, Tray folder, or project directory.'
        }
        if ($sources.Add($item.FullName)) {
            $arguments.AddRange([string[]]@('--workspace-source', $item.FullName))
            $singleDraft = !$item.PSIsContainer -and $item.Extension -ieq '.casdraft'
        }
    }
    $memberSelection = 'default'
    if ($openRoom) {
        if ($OpenActive) {
            $memberSelection = 'live_active'
        } elseif ($SimId -and $sources.Count -gt 0) {
            $memberSelection = 'exact_sim_id'
        } elseif (!$SimId -and $sources.Count -eq 1 -and $singleDraft) {
            $memberSelection = 'single_draft'
        } else {
            throw 'Choose a source and exact -SimId, one .casdraft, or -Apex -OpenActive for the native room.'
        }
        $arguments.Add('--workspace-room')
    } elseif ($OpenActive) {
        $memberSelection = 'live_active'
    }
    if ($OpenAll) { $arguments.Add('--workspace-open-all') }
    if ($SimId) {
        $numeric = [UInt64]0
        if ($SimId -notmatch '\A[1-9][0-9]{0,19}\z' -or ![UInt64]::TryParse($SimId, [ref]$numeric)) {
            throw 'Use an exact positive decimal Sim ID.'
        }
        $arguments.AddRange([string[]]@('--workspace-sim', $SimId))
    }
    if ($Viewport) {
        if ($Viewport -notmatch '\A([0-9]{1,4})x([0-9]{1,4})\z' -or
            [int]$Matches[1] -lt 1000 -or [int]$Matches[1] -gt 7680 -or
            [int]$Matches[2] -lt 650 -or [int]$Matches[2] -gt 4320) {
            throw 'Choose a viewport from 1000x650 through 7680x4320.'
        }
        $arguments.AddRange([string[]]@('--viewport', $Viewport))
    }
    $binding = $null
    if ($Apex -or $UseConfiguredGameRoot) {
        $ApexRoot = Get-FullLocalPath (Join-Path (Split-Path -Parent $PSScriptRoot) 'Apex') 'sibling Apex root'
        $binding = Get-ApexBinding $ApexRoot -AssetsOnly:(!$Apex)
    }
    $selectedGame = $null
    $gameRootSource = 'none'
    if ($UseConfiguredGameRoot) {
        if ($binding.GameRoot -isnot [string] -or ![IO.Path]::IsPathRooted($binding.GameRoot)) {
            throw 'The verified Apex configuration has no absolute game installation path.'
        }
        $selectedGame = Get-GameInstallation $binding.GameRoot
        $gameRootSource = 'apex_config'
    } elseif ($GameRoot) {
        $selectedGame = Get-GameInstallation $GameRoot
        $gameRootSource = 'explicit'
    }
    if ($selectedGame) {
        if ($OpenActive -and $openRoom -and $gameRootSource -eq 'explicit') {
            $registeredGame = Get-GameInstallation $binding.GameRoot
            if ($selectedGame.TrimEnd('\') -ine $registeredGame.TrimEnd('\')) {
                throw 'The native room for the active Apex draft requires the matching registered game installation.'
            }
        }
        $arguments.AddRange([string[]]@('--game-root', $selectedGame))
    }
    $movieSelectionVerified = $false
    if ($OriginalUI) {
        $uiPackage = Get-DbpfPackage (Join-Path $selectedGame 'Data\Client\UI.package') 'Installed CAS UI package'
        $stringPath = if ($LocaleStrings) { $LocaleStrings } else {
            Join-Path $selectedGame 'Data\Client\Strings_ENG_US.package'
        }
        $strings = Get-DbpfPackage $stringPath 'English locale strings package'
        $arguments.AddRange([string[]]@('--ui-assets', $uiPackage, '--source-ui-root', $MovieRoot,
            '--source-ui-locale', $Locale.ToLowerInvariant(), '--source-ui-strings', $strings))
        if ($MovieSelection) {
            $movies = Get-MovieSelection $MovieSelection $MovieSelectionSha256
            $arguments.AddRange([string[]]@('--source-ui-overrides', $movies, $MovieSelectionSha256.ToLowerInvariant()))
            $movieSelectionVerified = $true
        }
    }
    foreach ($asset in $AssetRoot) {
        $item = Get-LocalItem $asset 'asset source'
        if (!$item.PSIsContainer -and $item.Extension -ine '.package') {
            throw 'Choose a package file or directory for an asset source.'
        }
        $arguments.AddRange([string[]]@('--assets', $item.FullName))
    }
    if ($PortableRoot) {
        $root = Get-OutputPath $PortableRoot 'portable data directory' -Directory
        $arguments.AddRange([string[]]@('--portable-root', $root))
    }
    if ($Report) {
        $output = Get-OutputPath $Report 'diagnostic report'
        $arguments.AddRange([string[]]@('--report', $output))
    }
    if ($Hidden) { $arguments.Add('--hidden') }
    if ($ExitOnReady) { $arguments.Add('--exit-on-ready') }
    if ($Apex) {
        if ($Preview -and !$binding.LiveGranted) { throw 'Game preview requires live access in the reviewed Apex configuration.' }
        $arguments.AddRange([string[]]@('--apex-owner', $binding.Cli, $binding.Pin, $binding.Config))
        if ($Preview) { $arguments.Add('--apex-preview') }
        if ($OpenActive) { $arguments.Add('--apex-open-active') }
    }

    $launchWarnings = @()
    if ($OriginalUI) { $launchWarnings += $originalWarning }
    $summary = [ordered]@{
        schema = 'external-cas-launch/1'
        ok = $true
        build = $exe.FullName
        mode = $(if ($Apex) { 'apex' } else { 'offline' })
        page = $launchPage
        sources = $sources.Count
        roomRequested = $openRoom
        openActiveRequested = $OpenActive.IsPresent
        memberSelection = $memberSelection
        gameRootSource = $gameRootSource
        originalUiRequested = $OriginalUI.IsPresent
        movieSelectionVerified = $movieSelectionVerified
        warnings = $launchWarnings
        previewRequested = $Preview.IsPresent
        apexNativePinsVerified = $(if ($binding) { $binding.VerifiedPins } else { 0 })
        hidden = $Hidden.IsPresent
        planOnly = $PlanOnly.IsPresent
    }
    $process = $null
    $clock = [Diagnostics.Stopwatch]::new()
    # File.OpenRead denies write and replacement through CreateProcess.
    $releaseLease = [IO.File]::OpenRead($exe.FullName)
    try {
        if ($BinarySha256) { Assert-Pin $exe.FullName $BinarySha256 'External CAS release' }
        if ($PlanOnly -or $ExitOnReady) { $summary.binarySha256 = Get-Sha256 $exe.FullName }
        if (!$PlanOnly) {
            $start = [Diagnostics.ProcessStartInfo]::new()
            $start.FileName = $exe.FullName
            $start.WorkingDirectory = $exe.DirectoryName
            $start.UseShellExecute = $false
            $start.CreateNoWindow = $true
            if ($start.PSObject.Properties['ArgumentList']) {
                foreach ($argument in $arguments) { $start.ArgumentList.Add($argument) }
            } else {
                $start.Arguments = (($arguments | ForEach-Object { ConvertTo-WindowsArgument $_ }) -join ' ')
            }
            if ($Hidden) { $start.WindowStyle = [Diagnostics.ProcessWindowStyle]::Hidden }
            $clock.Start()
            $process = [Diagnostics.Process]::Start($start)
        }
    } finally {
        $releaseLease.Dispose()
    }
    if (!$PlanOnly) {
        try {
            $summary.pid = $process.Id
            if ($ExitOnReady) {
                if (!$process.WaitForExit($TimeoutSeconds * 1000)) {
                    # This diagnostic owns exactly one native app child.
                    try { $process.Kill() } catch [InvalidOperationException] {
                        if (!$process.HasExited) { throw }
                    }
                    throw "External CAS did not exit within $TimeoutSeconds seconds."
                }
                $summary.exitCode = $process.ExitCode
                $summary.elapsedMs = [int]$clock.Elapsed.TotalMilliseconds
                if ($process.ExitCode -ne 0) {
                    throw "External CAS exited with code $($process.ExitCode)."
                }
                if ($Report -and !(Test-Path -LiteralPath $output -PathType Leaf)) {
                    throw 'External CAS exited without the requested diagnostic report.'
                }
            }
        } finally {
            $process.Dispose()
        }
    }
    if ($OriginalUI -and !$PlanOnly -and !$Json) { Write-Warning $originalWarning }
    if ($Json) { $summary | ConvertTo-Json -Compress }
    elseif ($PlanOnly) { [pscustomobject]$summary }
    elseif ($ExitOnReady) { Write-Host "External CAS exited successfully in $($summary.elapsedMs) ms." }
} catch {
    if ($Json) {
        [ordered]@{ schema = 'external-cas-launch/1'; ok = $false; error = $_.Exception.Message } |
            ConvertTo-Json -Compress
    } else {
        [Console]::Error.WriteLine($_.Exception.Message)
    }
    exit 1
}
