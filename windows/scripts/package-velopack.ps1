#Requires -Version 7.0

<#
.SYNOPSIS
  Build and verify one Velopack release package (unsigned by default, or
  opt-in fail-closed Authenticode signed).

.DESCRIPTION
  The command is intentionally fail-closed. By default it delegates App
  structure and version checks to build-app-artifact.ps1, restores the
  repository-owned vpk tool, packs one RID-specific channel, and verifies the
  resulting nuspec and application entry without signing. When -RequireSigned
  is supplied, it executes the 3-layer Authenticode signing pipeline and
  fail-closed verification gates. It never uploads or publishes an artifact.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateSet("win-x64", "win-arm64")]
    [string]$Rid,

    [Parameter(Mandatory = $true)]
    [string]$OutputRoot,

    [Parameter(Mandatory = $false)]
    [ValidateSet("Full", "Lite")]
    [string]$DeploymentMode = "Full",

    [Parameter(Mandatory = $false)]
    [string]$ExistingAppArtifactRoot = "",

    [Parameter(Mandatory = $false)]
    [string]$ExpectedGitSha = "",

    [Parameter(Mandatory = $false)]
    [switch]$SkipToolRestore,

    [Parameter(Mandatory = $false)]
    [switch]$SkipInstallerRestore,

    [Parameter(Mandatory = $false)]
    [switch]$RequireSigned,

    [Parameter(Mandatory = $false)]
    [ValidateSet("", "JsignCloud", "SignToolCertStore")]
    [string]$SignProvider = "",

    [Parameter(Mandatory = $false)]
    [string]$SignStoreType = "",

    [Parameter(Mandatory = $false)]
    [string]$ExpectedCertSha1 = "",

    [Parameter(Mandatory = $false)]
    [string]$JsignJar = "",

    [Parameter(Mandatory = $false)]
    [string]$JsignCacheDir = "",

    [Parameter(Mandatory = $false)]
    [AllowEmptyCollection()]
    [string[]]$TsaUrls = @()
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

. (Join-Path $PSScriptRoot "lib\RuntimeConfig.ps1")
. (Join-Path $PSScriptRoot "lib\InstallerPayload.ps1")
. (Join-Path $PSScriptRoot "lib\Authenticode.ps1")

function Get-RepoProperty {
    param(
        [Parameter(Mandatory = $true)]
        [xml]$Document,
        [Parameter(Mandatory = $true)]
        [string]$Name
    )

    foreach ($group in @($Document.Project.PropertyGroup)) {
        $node = $group.SelectSingleNode($Name)
        if ($null -ne $node) {
            return $node.InnerText
        }
    }

    throw "Directory.Build.props is missing required property '$Name'."
}

function Read-PackProperties {
    param([Parameter(Mandatory = $true)][string]$Path)

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Version contract is missing: Directory.Build.props"
    }

    try {
        $document = [xml](Get-Content -LiteralPath $Path -Raw)
    }
    catch {
        throw "Directory.Build.props is not valid XML: $($_.Exception.Message)"
    }

    $product = Get-RepoProperty -Document $document -Name "TbProductName"
    $semantic = Get-RepoProperty -Document $document -Name "TbSemanticVersion"
    $publisher = Get-RepoProperty -Document $document -Name "TbPublisher"
    if ([string]::IsNullOrWhiteSpace($product) -or [string]::IsNullOrWhiteSpace($semantic) `
            -or [string]::IsNullOrWhiteSpace($publisher)) {
        throw "Directory.Build.props packaging properties cannot be empty."
    }

    return [pscustomobject]@{
        ProductName = $product
        SemanticVersion = $semantic
        Publisher = $publisher
    }
}

function Invoke-Captured {
    param(
        [Parameter(Mandatory = $true)][string]$Command,
        [Parameter(Mandatory = $true)][string[]]$Arguments,
        [Parameter(Mandatory = $true)][string]$FailureMessage
    )

    & $Command @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$FailureMessage (exit code $LASTEXITCODE)."
    }
}

function Invoke-DotnetScrubbed {
    param(
        [Parameter(Mandatory = $true)][string[]]$Arguments,
        [Parameter(Mandatory = $true)][string]$FailureMessage,
        [Parameter(Mandatory = $false)][string]$WorkingDirectory = ""
    )

    $dotnetCmd = Get-Command "dotnet" -ErrorAction SilentlyContinue
    if ($null -eq $dotnetCmd -or [string]::IsNullOrWhiteSpace($dotnetCmd.Source)) {
        throw "Unable to locate 'dotnet' on PATH."
    }

    $res = Invoke-NativeProcessCaptured `
        -FileName $dotnetCmd.Source `
        -Arguments $Arguments `
        -WorkingDirectory $WorkingDirectory `
        -ScrubEnvPrefixes @("WIN_SIGN_")

    $safeOut = Protect-SanitizedErrorMessage -Message $res.StdOut
    $safeErr = Protect-SanitizedErrorMessage -Message $res.StdErr
    if (-not [string]::IsNullOrWhiteSpace($safeOut)) {
        Write-Output $safeOut.TrimEnd()
    }
    if ($res.ExitCode -ne 0) {
        $detail = if (-not [string]::IsNullOrWhiteSpace($safeErr)) { $safeErr.Trim() } else { $safeOut.Trim() }
        throw ("{0} (exit code {1}): {2}" -f $FailureMessage, $res.ExitCode, $detail)
    }
}

function Resolve-VerifiedExistingAppPublish {
    param(
        [Parameter(Mandatory = $true)][string]$ExistingRoot,
        [Parameter(Mandatory = $true)][string]$ArtifactName,
        [Parameter(Mandatory = $true)][string]$ExpectedProductName,
        [Parameter(Mandatory = $true)][string]$ExpectedSemanticVersion,
        [Parameter(Mandatory = $true)][string]$Rid,
        [Parameter(Mandatory = $true)][string]$DeploymentMode,
        [Parameter(Mandatory = $false)][string]$ExpectedGitSha = "",
        [Parameter(Mandatory = $true)][string]$OutputRootResolved
    )

    if (-not (Test-Path -LiteralPath $ExistingRoot -PathType Container)) {
        throw "ExistingAppArtifactRoot does not exist or is not a directory: $ExistingRoot"
    }
    $ExistingRoot = (Resolve-Path -LiteralPath $ExistingRoot).ProviderPath
    Assert-NoReparsePoint -Path $ExistingRoot

    $directEvidence = Join-Path $ExistingRoot "evidence.json"
    $directPublish = Join-Path $ExistingRoot "publish"
    $nestedBase = Join-Path $ExistingRoot $ArtifactName
    $nestedEvidence = Join-Path $nestedBase "evidence.json"
    $nestedPublish = Join-Path $nestedBase "publish"

    if ((Test-Path -LiteralPath $directEvidence -PathType Leaf) -and
        (Test-Path -LiteralPath $directPublish -PathType Container)) {
        $evidencePath = $directEvidence
        $sourcePublishRoot = $directPublish
    }
    elseif ((Test-Path -LiteralPath $nestedEvidence -PathType Leaf) -and
        (Test-Path -LiteralPath $nestedPublish -PathType Container)) {
        Assert-NoReparsePoint -Path $nestedBase
        $evidencePath = $nestedEvidence
        $sourcePublishRoot = $nestedPublish
    }
    else {
        throw "ExistingAppArtifactRoot does not contain evidence.json and publish/ (checked direct and '$ArtifactName'): $ExistingRoot"
    }

    Assert-NoReparsePoint -Path $evidencePath
    Assert-NoReparsePoint -Path $sourcePublishRoot

    try {
        $evidence = Get-Content -LiteralPath $evidencePath -Raw | ConvertFrom-Json
    }
    catch {
        throw "Existing app evidence.json is not valid JSON ($evidencePath): $($_.Exception.Message)"
    }

    if ([string]$evidence.productName -cne $ExpectedProductName) {
        throw "Existing app evidence.productName mismatch: expected '$ExpectedProductName', got '$($evidence.productName)'."
    }
    if ([string]$evidence.semanticVersion -cne $ExpectedSemanticVersion) {
        throw "Existing app evidence.semanticVersion mismatch: expected '$ExpectedSemanticVersion', got '$($evidence.semanticVersion)'."
    }
    if ([string]$evidence.rid -cne $Rid) {
        throw "Existing app evidence.rid mismatch: expected '$Rid', got '$($evidence.rid)'."
    }
    if ([string]$evidence.deploymentMode -cne $DeploymentMode) {
        throw "Existing app evidence.deploymentMode mismatch: expected '$DeploymentMode', got '$($evidence.deploymentMode)'."
    }
    if (-not [string]::IsNullOrWhiteSpace($ExpectedGitSha)) {
        $evidenceGitSha = if ($null -eq $evidence.PSObject.Properties["gitSha"]) { "" } else { [string]$evidence.gitSha }
        if ([string]::IsNullOrWhiteSpace($evidenceGitSha) -or
            -not [string]::Equals($evidenceGitSha.Trim(), $ExpectedGitSha, [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "Existing app evidence.gitSha mismatch: expected '$ExpectedGitSha', got '$evidenceGitSha'."
        }
    }

    $inventoryProp = $evidence.PSObject.Properties["inventory"]
    if ($null -eq $inventoryProp -or $null -eq $inventoryProp.Value) {
        throw "Existing app evidence.json is missing inventory."
    }
    $inventoryEntries = @($inventoryProp.Value)
    if ($inventoryEntries.Count -lt 1) {
        throw "Existing app evidence.json inventory is empty."
    }

    Assert-SafeDirectoryTree -RootPath $sourcePublishRoot

    $expectedMap = [System.Collections.Generic.Dictionary[string, object]]::new([System.StringComparer]::OrdinalIgnoreCase)
    foreach ($entry in $inventoryEntries) {
        $relPath = [string]$entry.path
        Assert-SafeRelativePath -RelativePath $relPath
        if ($expectedMap.ContainsKey($relPath)) {
            throw "Duplicate path in existing app evidence.json inventory: '$relPath'"
        }
        $shaHex = Assert-ValidSha256Hex -Sha256 ([string]$entry.sha256) -Label "evidence.inventory[$relPath].sha256"
        [int64]$expectedBytes = [int64]$entry.bytes
        if ($expectedBytes -lt 0) {
            throw "Negative byte length in evidence.json inventory for '$relPath'."
        }
        $expectedMap[$relPath] = [pscustomobject]@{
            Path = $relPath
            Bytes = $expectedBytes
            Sha256Lower = $shaHex.ToLowerInvariant()
        }
    }

    $sourcePublishFull = [System.IO.Path]::GetFullPath($sourcePublishRoot).TrimEnd('\', '/')
    $sourcePublishPrefix = $sourcePublishFull + [System.IO.Path]::DirectorySeparatorChar
    $sourceFiles = @(Get-ChildItem -LiteralPath $sourcePublishFull -Recurse -File -Force | Sort-Object FullName)

    # Copy into controlled staging first so all byte, SHA-256, and PE-architecture
    # checks bind directly to the staged copies that signing and packing consume
    # (eliminates source-to-staging TOCTOU while leaving the input artifact read-only).
    $stagedPublishRoot = Join-Path $OutputRootResolved "staged-publish"
    New-Item -ItemType Directory -Path $stagedPublishRoot -Force | Out-Null
    foreach ($file in $sourceFiles) {
        $relNorm = $file.FullName.Substring($sourcePublishPrefix.Length).Replace('\', '/')
        Assert-SafeRelativePath -RelativePath $relNorm
        if (-not $expectedMap.ContainsKey($relNorm)) {
            throw "Existing publish directory contains unexpected file not listed in evidence.json: '$relNorm'"
        }
        $dest = Join-Path $stagedPublishRoot ($relNorm.Replace('/', '\'))
        $destDir = Split-Path -Parent $dest
        if (-not (Test-Path -LiteralPath $destDir -PathType Container)) {
            New-Item -ItemType Directory -Path $destDir -Force | Out-Null
        }
        Copy-Item -LiteralPath $file.FullName -Destination $dest -Force
    }

    Assert-SafeDirectoryTree -RootPath $stagedPublishRoot
    $stagedPublishFull = [System.IO.Path]::GetFullPath($stagedPublishRoot).TrimEnd('\', '/')
    $stagedPublishPrefix = $stagedPublishFull + [System.IO.Path]::DirectorySeparatorChar
    $stagedFiles = @(Get-ChildItem -LiteralPath $stagedPublishFull -Recurse -File -Force | Sort-Object FullName)
    $seenRelPaths = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)

    foreach ($file in $stagedFiles) {
        $rel = $file.FullName.Substring($stagedPublishPrefix.Length).Replace('\', '/')
        Assert-SafeRelativePath -RelativePath $rel
        if (-not $expectedMap.ContainsKey($rel)) {
            throw "Staged publish directory contains unexpected file not listed in evidence.json: '$rel'"
        }

        $exp = $expectedMap[$rel]
        if ([int64]$file.Length -ne $exp.Bytes) {
            throw "Staged publish file size mismatch for '$rel': expected $($exp.Bytes) bytes, got $($file.Length) bytes."
        }
        $actualSha = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actualSha -cne $exp.Sha256Lower) {
            throw "Staged publish file SHA-256 mismatch for '$rel': expected $($exp.Sha256Lower), got $actualSha."
        }
        [void]$seenRelPaths.Add($rel)
    }

    foreach ($relKey in $expectedMap.Keys) {
        if (-not $seenRelPaths.Contains($relKey)) {
            throw "Staged publish directory is missing file listed in evidence.json: '$relKey'"
        }
    }

    $exeName = "{0}.App.exe" -f $ExpectedProductName
    Assert-PeMachineArchitecture -Path (Join-Path $stagedPublishFull $exeName) -Rid $Rid
    Assert-PeMachineArchitecture -Path (Join-Path $stagedPublishFull "tb_core_ffi.dll") -Rid $Rid

    return $stagedPublishRoot
}

function Assert-NewOutputRoot {
    param([Parameter(Mandatory = $true)][string]$Path)

    if ([string]::IsNullOrWhiteSpace($Path)) {
        throw "OutputRoot cannot be empty."
    }

    $resolved = [System.IO.Path]::GetFullPath($Path)
    if (Test-Path -LiteralPath $resolved) {
        if (-not (Test-Path -LiteralPath $resolved -PathType Container)) {
            throw "OutputRoot is not a directory: $Path"
        }

        if (@(Get-ChildItem -LiteralPath $resolved -Force).Count -ne 0) {
            throw "OutputRoot must be an existing empty directory or a new path: $Path"
        }
    }
    else {
        New-Item -ItemType Directory -Path $resolved -Force | Out-Null
    }

    return $resolved
}

function Get-NuspecNodes {
    param(
        [Parameter(Mandatory = $true)][xml]$Document,
        [Parameter(Mandatory = $true)][string]$Name
    )

    $path = "/*[local-name()='package']/*[local-name()='metadata']/*[local-name()='{0}']" -f $Name
    return @($Document.SelectNodes($path))
}

function Get-NuspecValue {
    param(
        [Parameter(Mandatory = $true)][xml]$Document,
        [Parameter(Mandatory = $true)][string]$Name
    )

    $nodes = @(Get-NuspecNodes -Document $Document -Name $Name)
    if ($nodes.Count -ne 1 -or [string]::IsNullOrWhiteSpace($nodes[0].InnerText)) {
        throw "Velopack nuspec metadata must contain exactly one non-empty '$Name' element."
    }

    return $nodes[0].InnerText.Trim()
}

function Get-VelopackFrameworkSpec {
    param(
        [Parameter(Mandatory = $true)][string]$PublishRoot,
        [Parameter(Mandatory = $true)][string]$AppAssemblyName,
        [Parameter(Mandatory = $true)][string]$Rid
    )

    $runtimeConfigPath = Join-Path $PublishRoot ("{0}.runtimeconfig.json" -f $AppAssemblyName)
    $family = Get-RuntimeConfigFrameworkFamily -Path $runtimeConfigPath
    return Get-VelopackFrameworkSpecFromFamily -Family $family -Rid $Rid
}

function Assert-VelopackPackage {
    param(
        [Parameter(Mandatory = $true)][string]$PackagePath,
        [Parameter(Mandatory = $true)][string]$PackId,
        [Parameter(Mandatory = $true)][string]$ProductName,
        [Parameter(Mandatory = $true)][string]$Publisher,
        [Parameter(Mandatory = $true)][string]$SemanticVersion,
        [Parameter(Mandatory = $true)][string]$MainExe,
        [Parameter(Mandatory = $true)][string]$MachineArchitecture,
        [Parameter(Mandatory = $true)][string]$Channel,
        [Parameter(Mandatory = $true)][string]$DeploymentMode,
        [Parameter(Mandatory = $false)][string]$ExpectedRuntimeDependency = ""
    )

    if (-not (Test-Path -LiteralPath $PackagePath -PathType Leaf)) {
        throw "Velopack package is missing: $PackagePath"
    }

    $archive = $null
    $reader = $null
    try {
        $archive = [System.IO.Compression.ZipFile]::OpenRead($PackagePath)
        $nuspecEntries = @($archive.Entries | Where-Object {
                -not $_.FullName.EndsWith("/") -and $_.FullName -match '(?i)\.nuspec$'
            })
        if ($nuspecEntries.Count -ne 1) {
            throw "Expected exactly one nuspec entry, found $($nuspecEntries.Count)."
        }

        $reader = [System.IO.StreamReader]::new($nuspecEntries[0].Open())
        $nuspecText = $reader.ReadToEnd()
        $document = [xml]$nuspecText
        $reader.Dispose()
        $reader = $null

        $expected = [ordered]@{
            id = $PackId
            title = $ProductName
            authors = $Publisher
            version = $SemanticVersion
            mainExe = $MainExe
            machineArchitecture = $MachineArchitecture
            channel = $Channel
        }
        foreach ($item in $expected.GetEnumerator()) {
            $actual = Get-NuspecValue -Document $document -Name $item.Key
            if ($actual -cne [string]$item.Value) {
                throw "Velopack nuspec '$($item.Key)' mismatch: expected '$($item.Value)', got '$actual'."
            }
        }

        $runtimeNodes = @(Get-NuspecNodes -Document $document -Name "runtimeDependencies")
        if ($DeploymentMode -eq "Lite") {
            if ([string]::IsNullOrWhiteSpace($ExpectedRuntimeDependency)) {
                throw "Lite package validation requires ExpectedRuntimeDependency from runtimeconfig.json."
            }
            if ($runtimeNodes.Count -ne 1 -or
                [string]::IsNullOrWhiteSpace($runtimeNodes[0].InnerText)) {
                throw "Lite package must contain exactly one non-empty runtimeDependencies element."
            }
            $runtimeDependency = $runtimeNodes[0].InnerText.Trim()
            if ($runtimeDependency -cne $ExpectedRuntimeDependency) {
                throw "Velopack nuspec 'runtimeDependencies' mismatch: expected '$ExpectedRuntimeDependency', got '$runtimeDependency'."
            }
        }
        else {
            if (-not [string]::IsNullOrWhiteSpace($ExpectedRuntimeDependency)) {
                throw "Full package validation must not receive a Lite runtime prerequisite."
            }
            if ($runtimeNodes.Count -ne 0) {
                throw "Full package must omit runtimeDependencies entirely; found $($runtimeNodes.Count) element(s)."
            }
        }

        $appEntry = "lib/app/$MainExe"
        $matchingEntries = @($archive.Entries | Where-Object { $_.FullName -ceq $appEntry })
        if ($matchingEntries.Count -ne 1) {
            throw "Velopack package is missing required application entry '$appEntry'."
        }
    }
    catch {
        throw "Velopack package validation failed for '$PackagePath': $($_.Exception.Message)"
    }
    finally {
        if ($null -ne $reader) {
            $reader.Dispose()
        }
        if ($null -ne $archive) {
            $archive.Dispose()
        }
    }
}

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$propsPath = Join-Path $repoRoot "Directory.Build.props"
$buildScript = Join-Path $repoRoot "scripts\build-app-artifact.ps1"
$signWrapperScript = Join-Path $repoRoot "scripts\invoke-authenticode-sign.ps1"
$outputRootResolved = Assert-NewOutputRoot -Path $OutputRoot
$packProperties = Read-PackProperties -Path $propsPath
# Keep the update identity stable across product renames so installed clients
# continue to find the same release lineage.
$packId = "Nyanako.Syrtis"
$appExecutableName = "{0}.App.exe" -f $packProperties.ProductName
$machineArchitecture = if ($Rid -eq "win-x64") { "x64" } else { "arm64" }
$requiredLiteFramework = if ($Rid -eq "win-x64") {
    "net10-x64-runtime"
} else {
    "net10-arm64-runtime"
}
$channel = if ($DeploymentMode -eq "Lite") { "$Rid-lite" } else { $Rid }
$expectedSetupName = "{0}-{1}-Setup.exe" -f $packId, $channel

if (-not [string]::IsNullOrWhiteSpace($SignProvider) -and -not $RequireSigned) {
    throw "SignProvider '$SignProvider' cannot be specified without -RequireSigned."
}
if (-not [string]::IsNullOrWhiteSpace($SignStoreType) -and -not $RequireSigned) {
    throw "SignStoreType cannot be specified without -RequireSigned."
}

$normalizedExpectedGitSha = ""
if (-not [string]::IsNullOrWhiteSpace($ExpectedGitSha)) {
    if ([string]::IsNullOrWhiteSpace($ExistingAppArtifactRoot)) {
        throw "-ExpectedGitSha is only valid together with -ExistingAppArtifactRoot."
    }
    $normalizedExpectedGitSha = Assert-ValidGitSha -GitSha $ExpectedGitSha
}

$normalizedCertSha1 = ""
$validatedTsaUrls = @()
$validatedStoreType = ""
if ($RequireSigned) {
    if ([string]::IsNullOrWhiteSpace($SignProvider)) {
        throw "-RequireSigned requires -SignProvider ('JsignCloud' or 'SignToolCertStore')."
    }
    $normalizedCertSha1 = Assert-ValidCertSha1 -CertSha1 $ExpectedCertSha1
    $validatedTsaUrls = Get-ValidatedTsaUrls -TsaUrls $TsaUrls

    Assert-SafeCommandPath -Path $outputRootResolved -Label "OutputRoot"
    Assert-SafeCommandPath -Path $signWrapperScript -Label "SignWrapperScript"
    if (-not (Test-Path -LiteralPath $signWrapperScript -PathType Leaf)) {
        throw "Signing wrapper script is missing: $signWrapperScript"
    }
    Assert-NoReparsePoint -Path $signWrapperScript

    if ($SignProvider -eq "JsignCloud") {
        $validatedStoreType = Assert-ValidSignStoreType -StoreType $SignStoreType

        if ([string]::IsNullOrWhiteSpace($JsignJar)) {
            throw "-SignProvider JsignCloud requires -JsignJar."
        }
        Assert-SafeCommandPath -Path $JsignJar -Label "JsignJar"
        if (-not (Test-Path -LiteralPath $JsignJar -PathType Leaf)) {
            throw "JsignJar does not exist: $JsignJar"
        }
        Assert-NoReparsePoint -Path $JsignJar

        if ([string]::IsNullOrWhiteSpace($JsignCacheDir)) {
            throw "-SignProvider JsignCloud requires -JsignCacheDir."
        }
        Assert-SafeCommandPath -Path $JsignCacheDir -Label "JsignCacheDir"

        if ([string]::IsNullOrWhiteSpace([System.Environment]::GetEnvironmentVariable("WIN_SIGN_STOREPASS"))) {
            throw "-SignProvider JsignCloud requires WIN_SIGN_STOREPASS in the environment."
        }
        $rawCard = [System.Environment]::GetEnvironmentVariable("WIN_SIGN_CARD")
        if (-not [string]::IsNullOrEmpty($rawCard)) {
            [void](Assert-ValidSignCardNumber -CardNumber $rawCard)
        }
    }

    if (-not [string]::IsNullOrWhiteSpace($ExistingAppArtifactRoot) -and
        [string]::IsNullOrWhiteSpace($normalizedExpectedGitSha)) {
        throw "-ExistingAppArtifactRoot with -RequireSigned requires a valid 40-character -ExpectedGitSha."
    }
}

# Must match scripts/build-app-artifact.ps1 naming (includes DeploymentMode).
$artifactName = "{0}-App-{1}-{2}-{3}" -f $packProperties.ProductName, $packProperties.SemanticVersion, $Rid, $DeploymentMode

if (-not [string]::IsNullOrWhiteSpace($ExistingAppArtifactRoot)) {
    $publishRoot = Resolve-VerifiedExistingAppPublish `
        -ExistingRoot $ExistingAppArtifactRoot `
        -ArtifactName $artifactName `
        -ExpectedProductName $packProperties.ProductName `
        -ExpectedSemanticVersion $packProperties.SemanticVersion `
        -Rid $Rid `
        -DeploymentMode $DeploymentMode `
        -ExpectedGitSha $normalizedExpectedGitSha `
        -OutputRootResolved $outputRootResolved
    Write-Output ("Verified and staged existing app artifact ({0}/{1}) into staged-publish." -f `
        $DeploymentMode, $Rid)
}
else {
    # Keep build artifacts separate from channel-scoped release files so the
    # publish directory passed to vpk remains the one verified by the build step.
    $buildOutputRoot = Join-Path $outputRootResolved "app-artifact"
    if ($RequireSigned) {
        # Isolate build-app-artifact.ps1 (Cargo/MSBuild) from any WIN_SIGN_* env vars.
        $pwshCmd = Get-Command "pwsh" -ErrorAction SilentlyContinue
        if ($null -eq $pwshCmd -or [string]::IsNullOrWhiteSpace($pwshCmd.Source)) {
            throw "Unable to locate 'pwsh' on PATH."
        }
        $buildRes = Invoke-NativeProcessCaptured `
            -FileName $pwshCmd.Source `
            -Arguments @(
                "-NoProfile", "-NonInteractive", "-File", $buildScript,
                "-Rid", $Rid, "-OutputRoot", $buildOutputRoot, "-DeploymentMode", $DeploymentMode
            ) `
            -WorkingDirectory $repoRoot `
            -ScrubEnvPrefixes @("WIN_SIGN_") `
            -TimeoutSeconds 1200
        $safeBuildOut = Protect-SanitizedErrorMessage -Message $buildRes.StdOut
        $safeBuildErr = Protect-SanitizedErrorMessage -Message $buildRes.StdErr
        if (-not [string]::IsNullOrWhiteSpace($safeBuildOut)) {
            Write-Output $safeBuildOut.TrimEnd()
        }
        if ($buildRes.ExitCode -ne 0) {
            $detail = if (-not [string]::IsNullOrWhiteSpace($safeBuildErr)) { $safeBuildErr.Trim() } else { $safeBuildOut.Trim() }
            throw ("App artifact build failed (exit code {0}): {1}" -f $buildRes.ExitCode, $detail)
        }
    }
    else {
        # Called directly rather than through Invoke-Captured: that helper exists for
        # native commands and checks $LASTEXITCODE, which a PowerShell script does not
        # set. Splatting an argument array at a script also binds "-Rid" positionally
        # instead of as a parameter name. This script throws on failure and
        # $ErrorActionPreference is Stop, so a failure propagates on its own.
        & $buildScript -Rid $Rid -OutputRoot $buildOutputRoot -DeploymentMode $DeploymentMode
    }

    $publishRoot = Join-Path $buildOutputRoot (Join-Path $artifactName "publish")
    if (-not (Test-Path -LiteralPath $publishRoot -PathType Container)) {
        throw "Verified publish directory is missing: $publishRoot"
    }
}

if ($RequireSigned) {
    Assert-SafeDirectoryTree -RootPath $publishRoot

    # Pre-check: all 5 first-party binaries must be unsigned prior to Layer 1a.
    foreach ($fpName in (Get-FirstPartyBinaryNames)) {
        $fpPath = Join-Path $publishRoot $fpName
        if (-not (Test-Path -LiteralPath $fpPath -PathType Leaf)) {
            throw "Required first-party binary missing from publish directory: $fpName"
        }
        if (Test-HasEmbeddedPeCertificateTable -FilePath $fpPath) {
            throw "First-party binary '$fpName' must be unsigned before Layer 1a signing, but already carries an embedded certificate table."
        }
        $existingSig = Get-AuthenticodeSignature -LiteralPath $fpPath
        if ($null -ne $existingSig -and $existingSig.Status -ne "NotSigned") {
            throw "First-party binary '$fpName' must be unsigned before Layer 1a signing (status=$($existingSig.Status))."
        }
    }

    # Layer 1a: batch-sign all mandatory + unsigned third-party PEs in $publishRoot,
    # preserving only validly embedded-signed non-mandatory vendor DLLs.
    $peFiles = @(
        Get-ChildItem -LiteralPath $publishRoot -Recurse -File -Force |
            Where-Object { $_.Extension -ieq ".exe" -or $_.Extension -ieq ".dll" } |
            Sort-Object FullName
    )
    $layer1aUnsigned = [System.Collections.Generic.List[string]]::new()
    $layer1aReplace = [System.Collections.Generic.List[string]]::new()
    $layer1aPreserved = [System.Collections.Generic.List[string]]::new()
    foreach ($pe in $peFiles) {
        if (Test-MandatoryOurCertTarget -FilePath $pe.FullName -SetupFileName $expectedSetupName) {
            if (Test-HasEmbeddedPeCertificateTable -FilePath $pe.FullName) {
                [void]$layer1aReplace.Add($pe.FullName)
            }
            else {
                [void]$layer1aUnsigned.Add($pe.FullName)
            }
        }
        elseif (Test-PreservedVendorDllSignature -FilePath $pe.FullName -SetupFileName $expectedSetupName) {
            [void]$layer1aPreserved.Add($pe.Name)
        }
        else {
            if (Test-HasEmbeddedPeCertificateTable -FilePath $pe.FullName) {
                [void]$layer1aReplace.Add($pe.FullName)
            }
            else {
                [void]$layer1aUnsigned.Add($pe.FullName)
            }
        }
    }

    $layer1aToSign = [System.Collections.Generic.List[string]]::new()
    foreach ($p in $layer1aUnsigned) { [void]$layer1aToSign.Add($p) }
    foreach ($p in $layer1aReplace) { [void]$layer1aToSign.Add($p) }

    if ($layer1aToSign.Count -lt 1) {
        throw "Layer 1a found no PE binaries to sign under $publishRoot."
    }

    Write-Output ("Layer 1a: signing {0} PE file(s) ({1} unsigned, {2} replace) with {3}, preserving {4} vendor-signed DLL(s)." -f `
        $layer1aToSign.Count, $layer1aUnsigned.Count, $layer1aReplace.Count, $SignProvider, $layer1aPreserved.Count)

    if ($layer1aUnsigned.Count -gt 0) {
        Invoke-AuthenticodeSignBatch `
            -Provider $SignProvider `
            -FilePaths @($layer1aUnsigned) `
            -ExpectedCertSha1 $normalizedCertSha1 `
            -TsaUrls $validatedTsaUrls `
            -SignStoreType $validatedStoreType `
            -JsignJar $JsignJar `
            -JsignCacheDir $JsignCacheDir
    }
    if ($layer1aReplace.Count -gt 0) {
        Invoke-AuthenticodeSignBatch `
            -Provider $SignProvider `
            -FilePaths @($layer1aReplace) `
            -ExpectedCertSha1 $normalizedCertSha1 `
            -TsaUrls $validatedTsaUrls `
            -SignStoreType $validatedStoreType `
            -JsignJar $JsignJar `
            -JsignCacheDir $JsignCacheDir `
            -Replace
    }

    foreach ($signedFile in $layer1aToSign) {
        Assert-AuthenticodeSignedFile `
            -FilePath $signedFile `
            -ExpectedCertSha1 $normalizedCertSha1 `
            -Label ("Layer 1a " + [System.IO.Path]::GetFileName($signedFile))
    }
}

$appAssemblyName = "{0}.App" -f $packProperties.ProductName
$frameworkSpec = ""
if ($DeploymentMode -eq "Lite") {
    $frameworkSpec = Get-VelopackFrameworkSpec `
        -PublishRoot $publishRoot `
        -AppAssemblyName $appAssemblyName `
        -Rid $Rid
    if ($frameworkSpec -cne $requiredLiteFramework) {
        throw "Lite runtimeconfig must resolve to '$requiredLiteFramework', got '$frameworkSpec'."
    }
    Write-Output "Lite Velopack framework from runtimeconfig.json: $frameworkSpec"
}

$releasesRoot = Join-Path $outputRootResolved "releases"
New-Item -ItemType Directory -Path $releasesRoot -Force | Out-Null

# Release notes are baked into the nuspec at pack time and cannot be
# backfilled, so a version with no notes file packs exactly as it did before
# this existed -- "no notes" is a first-class state, not an error path, and
# every version published so far is in it.
#
# The path is derived here rather than passed in. This script is invoked with
# the same three arguments by ci.yml on every push and by release.yml on a tag,
# and neither passes a tag; deriving from $packProperties.SemanticVersion, which
# this script already computes, is what keeps the two workflows from drifting.
$releaseNotesPath = Join-Path $repoRoot (".github\release-notes\v{0}.md" -f $packProperties.SemanticVersion)
$hasReleaseNotes = Test-Path -LiteralPath $releaseNotesPath -PathType Leaf
if ($hasReleaseNotes) {
    Write-Output "Release notes found: $releaseNotesPath"
}
else {
    Write-Output "No release notes file for $($packProperties.SemanticVersion); packing without --releaseNotes."
}

Push-Location $repoRoot
try {
    if (-not $SkipToolRestore) {
        Invoke-DotnetScrubbed `
            -Arguments @("tool", "restore") `
            -WorkingDirectory $repoRoot `
            -FailureMessage "Local .NET tool restore failed"
    }

    $vpkArgs = @(
        "vpk", "pack",
        "--packId", $packId,
        "--packVersion", $packProperties.SemanticVersion,
        "--packDir", $publishRoot,
        "--mainExe", $appExecutableName,
        "--packTitle", $packProperties.ProductName,
        "--packAuthors", $packProperties.Publisher,
        "--runtime", $Rid,
        "--channel", $channel,
        "--outputDir", $releasesRoot
    )
    if ($DeploymentMode -eq "Lite") {
        $vpkArgs += @("--framework", $frameworkSpec)
    }
    if ($hasReleaseNotes) {
        $vpkArgs += @("--releaseNotes", $releaseNotesPath)
    }

    if ($RequireSigned) {
        $vpkTempDir = Join-Path $outputRootResolved "vpk-tmp"
        New-Item -ItemType Directory -Path $vpkTempDir -Force | Out-Null
        Assert-SafeCommandPath -Path $vpkTempDir -Label "VpkTempDir"

        $tsaJoined = $validatedTsaUrls -join ","
        $templateParts = [System.Collections.Generic.List[string]]::new()
        foreach ($token in @(
            "pwsh", "-NoProfile", "-NonInteractive",
            "-File", $signWrapperScript,
            "-Provider", $SignProvider,
            "-AllowedRoot", $outputRootResolved,
            "-ExpectedCertSha1", $normalizedCertSha1,
            "-TsaUrls", $tsaJoined,
            "-SetupFileName", $expectedSetupName
        )) {
            [void]$templateParts.Add($token)
        }
        if ($SignProvider -eq "JsignCloud") {
            [void]$templateParts.Add("-SignStoreType")
            [void]$templateParts.Add($validatedStoreType)
            [void]$templateParts.Add("-JsignJar")
            [void]$templateParts.Add($JsignJar)
            [void]$templateParts.Add("-JsignCacheDir")
            [void]$templateParts.Add($JsignCacheDir)
        }
        # Bare {{file}}: vpk 1.2.0 QuoteFileArgsWindows quotes {{file}} itself.
        [void]$templateParts.Add("-TargetPath")
        [void]$templateParts.Add("{{file}}")

        $signTemplate = ($templateParts.ToArray()) -join " "
        $vpkArgs += @("--signTemplate", $signTemplate, "--signParallel", "1")

        $prevTemp = [System.Environment]::GetEnvironmentVariable("TEMP")
        $prevTmp = [System.Environment]::GetEnvironmentVariable("TMP")
        $env:TEMP = $vpkTempDir
        $env:TMP = $vpkTempDir
        try {
            Invoke-Captured -Command "dotnet" -Arguments $vpkArgs -FailureMessage "Velopack pack failed"
        }
        finally {
            if ($null -eq $prevTemp) {
                Remove-Item Env:TEMP -ErrorAction SilentlyContinue
            }
            else {
                $env:TEMP = $prevTemp
            }
            if ($null -eq $prevTmp) {
                Remove-Item Env:TMP -ErrorAction SilentlyContinue
            }
            else {
                $env:TMP = $prevTmp
            }
        }
    }
    else {
        Invoke-Captured -Command "dotnet" -Arguments $vpkArgs -FailureMessage "Velopack pack failed"
    }
}
finally {
    Pop-Location
}

$packageName = "{0}-{1}-{2}-full.nupkg" -f $packId, $packProperties.SemanticVersion, $channel
$packagePath = Join-Path $releasesRoot $packageName
Assert-VelopackPackage -PackagePath $packagePath -PackId $packId `
    -ProductName $packProperties.ProductName -Publisher $packProperties.Publisher `
    -SemanticVersion $packProperties.SemanticVersion -MainExe $appExecutableName `
    -MachineArchitecture $machineArchitecture -Channel $channel `
    -DeploymentMode $DeploymentMode -ExpectedRuntimeDependency $frameworkSpec

# Stated conditionally, beside the pack-id/version/mainExe/architecture/channel
# assertions above: IF a notes file was found for this version, the produced
# feed must carry non-empty notes for it. The client reads
# releases.{channel}.json from the release assets -- NOT the GitHub release
# body, which release.yml feeds to `gh release --notes-file` and which
# Velopack's GithubSource never reads -- so this is the only place the dialog's
# changelog can come from. Red the moment --releaseNotes stops reaching vpk
# pack, on every PR rather than only at tag time.
if ($hasReleaseNotes) {
    $feedPath = Join-Path $releasesRoot ("releases.{0}.json" -f $channel)
    if (-not (Test-Path -LiteralPath $feedPath -PathType Leaf)) {
        throw "Velopack release feed is missing: $feedPath"
    }

    $feed = Get-Content -LiteralPath $feedPath -Raw | ConvertFrom-Json
    $feedAssets = @($feed.Assets | Where-Object {
            $_.Version -ceq $packProperties.SemanticVersion -and $_.Type -ceq "Full"
        })
    if ($feedAssets.Count -ne 1) {
        throw "Expected exactly one Full asset for $($packProperties.SemanticVersion) in $feedPath, found $($feedAssets.Count)."
    }

    $feedNotes = $feedAssets[0].NotesMarkdown
    if ([string]::IsNullOrWhiteSpace($feedNotes)) {
        throw "Release notes were supplied from '$releaseNotesPath' but '$feedPath' carries no notesMarkdown for $($packProperties.SemanticVersion)."
    }

    Write-Output ("Release feed notes verified: {0} characters in {1}" -f $feedNotes.Length, (Split-Path -Leaf $feedPath))

    # vpk embeds the notes in the package's nuspec, and every client rejects a
    # nuspec larger than UpdateFlow.MaxNuspecBytes (UpdateFlow.cs:307-311).
    # Those two limits are both 65,536 and they are NOT the same limit: the
    # parser's is characters of notes, the client's is bytes of the whole
    # nuspec including XML escaping. A release body approaching the first
    # therefore produces packages no client will install -- and packaging would
    # still succeed, so the failure would appear only on users' machines, as an
    # update that downloads and then silently does nothing.
    #
    # Assert the real constraint rather than guessing a margin for the notes.
    # NuspecMaxBytesMatchesUpdateFlow pins this constant against the C# one.
    $maxNuspecBytes = 65536
    $maxCompressionRatio = 100
    $nupkg = @(Get-ChildItem -LiteralPath $releasesRoot -File -Filter "*-full.nupkg")
    if ($nupkg.Count -ne 1) {
        throw "Expected exactly one full nupkg in $releasesRoot, found $($nupkg.Count)."
    }

    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [System.IO.Compression.ZipFile]::OpenRead($nupkg[0].FullName)
    try {
        $nuspec = @($zip.Entries | Where-Object { $_.FullName -like "*.nuspec" })
        if ($nuspec.Count -ne 1) {
            throw "Expected exactly one nuspec in $($nupkg[0].Name), found $($nuspec.Count)."
        }

        # Mirror ValidateNuspec's condition WHOLE. It is three checks, not one:
        # uncompressed size, compressed size, and a compression ratio. A first
        # pass here implemented only the size check, and highly compressible
        # notes -- repeated or generated text -- pass that while blowing the
        # ratio, so packaging succeeded and every client discarded the download.
        # Roughly 60 KB of repeated text compresses to under 600 bytes.
        $entryLength = $nuspec[0].Length
        $entryCompressed = $nuspec[0].CompressedLength
        $reason = $null
        if ($entryLength -lt 1 -or $entryLength -gt $maxNuspecBytes) {
            $reason = "uncompressed size $entryLength is outside 1..$maxNuspecBytes"
        }
        elseif ($entryCompressed -lt 1 -or $entryCompressed -gt $maxNuspecBytes) {
            $reason = "compressed size $entryCompressed is outside 1..$maxNuspecBytes"
        }
        elseif ($entryLength -gt $entryCompressed * $maxCompressionRatio) {
            $reason = ("compression ratio {0:N1} exceeds $maxCompressionRatio " -f
                ($entryLength / $entryCompressed))
        }

        if ($null -ne $reason) {
            throw ("The packaged nuspec is one the client rejects: $reason. " +
                "The release notes are embedded in it, so shorten or vary " +
                "'$releaseNotesPath'. Every client would download this package " +
                "and then discard it.")
        }

        Write-Output ("Nuspec verified: {0} bytes, {1} compressed, ratio {2:N1} of {3}" -f
            $entryLength, $entryCompressed, ($entryLength / $entryCompressed), $maxCompressionRatio)
    }
    finally {
        $zip.Dispose()
    }
}

$releaseFiles = @(Get-ChildItem -LiteralPath $releasesRoot -File | Sort-Object Name)
Write-Output "Phase 11 Velopack package verified: $packageName"
Write-Output "Release files:"
foreach ($file in $releaseFiles) {
    Write-Output ("  {0} ({1} bytes)" -f $file.Name, $file.Length)
}

# Measured per-mode/per-RID size budgets for nupkg and Setup.exe (bytes).
# ~5% above clean pinned measurements; increase requires explicit source edit.
# Lite nupkg and Setup.exe re-baselined 2026-10-03 for the Sand shoal frames
# (1,152 PNG, 1.6 MB): measured on that PR's CI run 37094900729 + ~5%.
# Previous: Lite x64 nupkg 47811988 / setup 52496634, Lite arm64 nupkg
# 45559013 / setup 50243660. Full stayed within its budgets.
# Lite nupkg re-baselined 2026-12-06 for the Cursor quota provider in
# tb_core_ffi: measured on CI run 47591130892 (x64 51018294, arm64 48620474)
# + ~5%. Previous: 50998441 / 48615397. Setup.exe was not measured in that
# run (the nupkg check stops the job first) and keeps its budget.
# Lite win-x64 Setup.exe re-baselined 2026-12-06: measured 55684096 on the
# Quick/Full sync PR's first CI run + ~5%. Previous: 55683088. The arm64
# Setup.exe passed that run and keeps its budget.
$nupkgSetupBudgetByModeRid = @{
    "Full|win-x64|nupkg" = [int64]86355526
    "Full|win-x64|setup" = [int64]91040173
    "Full|win-arm64|nupkg" = [int64]82419463
    "Full|win-arm64|setup" = [int64]87104109
    "Lite|win-x64|nupkg" = [int64]53569208
    "Lite|win-x64|setup" = [int64]58468300
    "Lite|win-arm64|nupkg" = [int64]51051497
    "Lite|win-arm64|setup" = [int64]53300043
}
function Assert-SizeBudget {
    param(
        [Parameter(Mandatory = $true)][string]$Label,
        [Parameter(Mandatory = $true)][int64]$Measured,
        [Parameter(Mandatory = $true)][int64]$Budget
    )
    if ($Measured -gt $Budget) {
        $over = $Measured - $Budget
        $measuredMiB = [math]::Round($Measured / 1MB, 3)
        $budgetMiB = [math]::Round($Budget / 1MB, 3)
        $overMiB = [math]::Round($over / 1MB, 3)
        throw ("{0} exceeds size budget for {1}/{2}: measured={3} bytes ({4} MiB), budget={5} bytes ({6} MiB), over by {7} bytes ({8} MiB)." -f `
            $Label, $DeploymentMode, $Rid, $Measured, $measuredMiB, $Budget, $budgetMiB, $over, $overMiB)
    }
}
$nupkgBytes = [int64](Get-Item -LiteralPath $packagePath).Length
$nupkgKey = "{0}|{1}|nupkg" -f $DeploymentMode, $Rid
if (-not $nupkgSetupBudgetByModeRid.ContainsKey($nupkgKey)) {
    throw "No nupkg size budget for $nupkgKey"
}
Assert-SizeBudget -Label "nupkg" -Measured $nupkgBytes -Budget ([int64]$nupkgSetupBudgetByModeRid[$nupkgKey])

# Pin the channel-scoped Setup identity (same contract as write-package-evidence.ps1).
$setupPath = Join-Path $releasesRoot $expectedSetupName
if (-not (Test-Path -LiteralPath $setupPath -PathType Leaf)) {
    throw "Velopack releases missing expected Setup.exe: $expectedSetupName"
}

if ($RequireSigned) {
    # Pre-embed gate: inner Velopack Setup.exe MUST pass our-cert verification
    # BEFORE capturing its SHA-256 and embedding it into Syrtis.Installer.exe.
    Assert-AuthenticodeSignedFile `
        -FilePath $setupPath `
        -ExpectedCertSha1 $normalizedCertSha1 `
        -Label "inner Velopack $expectedSetupName"
}

# Build the install wizard with THIS INVOCATION's Velopack Setup.exe embedded,
# and replace the Setup.exe in $releasesRoot with that wrapper -- one file,
# same name, before the size-budget assertion below, so that assertion
# measures the file that actually ships. A per-channel intermediate directory
# keeps this pack's wrapper build isolated from any other channel packed into
# the same $outputRootResolved.
#
# The SHA-256 of the just-produced Velopack Setup.exe is captured BEFORE the
# build, from $setupPath, which nothing has touched yet.
$velopackSetupSha256 = (Get-FileHash -LiteralPath $setupPath -Algorithm SHA256).Hash.ToUpperInvariant()
if ($RequireSigned) {
    # Written strictly outside $releasesRoot so write-package-evidence.ps1 enumeration is unaffected.
    $innerSetupSha256Path = Join-Path $outputRootResolved "inner-setup.sha256"
    Set-Content -LiteralPath $innerSetupSha256Path -Value $velopackSetupSha256 -Encoding ascii -NoNewline
}

$wrapperProject = Join-Path $repoRoot "src\Syrtis.Installer\Syrtis.Installer.csproj"
$wrapperBuildDir = Join-Path $outputRootResolved ("installer-wrapper\{0}" -f $channel)
if (-not $SkipInstallerRestore) {
    Invoke-DotnetScrubbed -Arguments @(
        "restore", $wrapperProject,
        "--locked-mode"
    ) -FailureMessage "Install wizard wrapper locked restore failed" -WorkingDirectory $repoRoot
}

Invoke-DotnetScrubbed -Arguments @(
    "build", $wrapperProject,
    "-c", "Release",
    "--no-restore",
    "-p:SyrtisPayloadPath=$setupPath",
    "-o", $wrapperBuildDir
) -FailureMessage "Install wizard wrapper build failed" -WorkingDirectory $repoRoot

$wrapperExePath = Join-Path $wrapperBuildDir "Syrtis.Installer.exe"
if (-not (Test-Path -LiteralPath $wrapperExePath -PathType Leaf)) {
    throw "Install wizard wrapper build did not produce: $wrapperExePath"
}

# Verify the embedded payload via inert PEReader metadata inspection (never loads
# the wrapper into the CLR) so we refuse to ship a stale or cross-channel payload.
$payloadSha256 = Get-EmbeddedPayloadSha256 -PePath $wrapperExePath
if (-not [string]::Equals($payloadSha256, $velopackSetupSha256, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw (("Embedded payload SHA-256 mismatch: wrapper carries {0}, this invocation's Velopack Setup.exe is {1}. " -f `
        $payloadSha256, $velopackSetupSha256) + `
        "Refusing to ship a stale or cross-channel payload.")
}
Write-Output ("Embedded payload verified via PEReader: SHA-256 {0} matches this invocation's Velopack Setup.exe" -f $payloadSha256)

Copy-Item -LiteralPath $wrapperExePath -Destination $setupPath -Force
Write-Output ("Replaced {0} with the install wizard wrapper ({1} bytes)." -f $expectedSetupName, (Get-Item -LiteralPath $setupPath).Length)

if ($RequireSigned) {
    # Layer 3: sign outer Syrtis.Installer Setup.exe and run full fail-closed release verification.
    Invoke-AuthenticodeSignBatch `
        -Provider $SignProvider `
        -FilePaths @($setupPath) `
        -ExpectedCertSha1 $normalizedCertSha1 `
        -TsaUrls $validatedTsaUrls `
        -SignStoreType $validatedStoreType `
        -JsignJar $JsignJar `
        -JsignCacheDir $JsignCacheDir

    $signedSummary = Assert-VelopackReleaseSignatures `
        -ReleasesRoot $releasesRoot `
        -Rid $Rid `
        -DeploymentMode $DeploymentMode `
        -ExpectedCertSha1 $normalizedCertSha1 `
        -ExpectedInnerSetupSha256 $velopackSetupSha256 `
        -ExpectedVersion $packProperties.SemanticVersion `
        -PackId $packId

    Write-Output ("Post-pack signed release verified: outer={0}, innerSha256={1}, nupkgPEs={2} (ourCert={3}, preservedVendor={4})" -f `
        $signedSummary.OuterSetup, $signedSummary.InnerSetupSha256, `
        $signedSummary.NupkgPeCount, $signedSummary.OurCertSignedCount, $signedSummary.PreservedVendorCount)
}

$setupBytes = [int64](Get-Item -LiteralPath $setupPath).Length
$setupKey = "{0}|{1}|setup" -f $DeploymentMode, $Rid
if (-not $nupkgSetupBudgetByModeRid.ContainsKey($setupKey)) {
    throw "No Setup.exe size budget for $setupKey"
}
Assert-SizeBudget -Label "Setup.exe" -Measured $setupBytes -Budget ([int64]$nupkgSetupBudgetByModeRid[$setupKey])
Write-Output ("Size budgets ok: nupkg={0} setup={1} ({2})" -f $nupkgBytes, $setupBytes, $expectedSetupName)
