#Requires -Version 7.0

<#
.SYNOPSIS
  Fail-closed post-pack Authenticode verification for a signed Velopack release.

.DESCRIPTION
  Runs with zero signing secrets. Verifies:
    1) Outer Syrtis.Installer Setup.exe passes the our-cert predicate.
    2) Inert PEReader extraction of Syrtis.Installer.payload.setup.exe matches
       the expected inner Setup.exe SHA-256 and passes the our-cert predicate.
    3) 100% of .exe and .dll entries inside the full .nupkg carry valid embedded
       Authenticode signatures under the unified mandatory-our-cert / preserved-vendor
       predicates (zero unsigned PEs, zero OS-catalog false positives).
    4) The packaged app asks github.com/Nanako0129/syrtis for updates: the
       compiled value of UpdateFlow.RepositoryUrl is exactly that address.
  Optionally delegates to scripts/write-package-evidence.ps1.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$ReleasesRoot,

    [Parameter(Mandatory = $true)]
    [ValidateSet("win-x64", "win-arm64")]
    [string]$Rid,

    [Parameter(Mandatory = $true)]
    [ValidateSet("Full", "Lite")]
    [string]$DeploymentMode,

    [Parameter(Mandatory = $true)]
    [string]$ExpectedCertSha1,

    [Parameter(Mandatory = $false)]
    [string]$ExpectedInnerSetupSha256 = "",

    [Parameter(Mandatory = $false)]
    [string]$InnerSetupSha256Path = "",

    [Parameter(Mandatory = $false)]
    [string]$PackageEvidenceOutputJson = "",

    [Parameter(Mandatory = $false)]
    [string]$ExpectedFramework = ""
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

. (Join-Path $PSScriptRoot "lib\Authenticode.ps1")

# An app that asks another repository for updates never sees the next release,
# and no later release can reach it to fix that.
$expectedRepositoryUrl = "https://github.com/Nanako0129/syrtis"

# Reads the constant TokenBar.App.UpdateFlow.RepositoryUrl from Syrtis.App.dll
# in a full nupkg, from the assembly's metadata and without loading it. Not a
# text search: the address also appears elsewhere in the app, so finding it
# would not show where updates come from.
function Get-PackagedRepositoryUrl {
    param([Parameter(Mandatory = $true)][string]$NupkgPath)

    $archive = $null
    $image = $null
    $peReader = $null
    try {
        $archive = [System.IO.Compression.ZipFile]::OpenRead($NupkgPath)
        $entries = @($archive.Entries | Where-Object { $_.FullName -ceq "lib/app/Syrtis.App.dll" })
        if ($entries.Count -ne 1) {
            throw "Expected exactly one lib/app/Syrtis.App.dll in $NupkgPath, found $($entries.Count)."
        }
        $image = [System.IO.MemoryStream]::new()
        $entryStream = $entries[0].Open()
        try {
            $entryStream.CopyTo($image)
        }
        finally {
            $entryStream.Dispose()
        }
        $image.Position = 0

        $peReader = [System.Reflection.PortableExecutable.PEReader]::new($image)
        if (-not $peReader.HasMetadata) {
            throw "lib/app/Syrtis.App.dll in $NupkgPath carries no CLR metadata."
        }
        $metadata = [System.Reflection.Metadata.PEReaderExtensions]::GetMetadataReader($peReader)
        $values = [System.Collections.Generic.List[string]]::new()
        foreach ($typeHandle in $metadata.TypeDefinitions) {
            $type = $metadata.GetTypeDefinition($typeHandle)
            if ($metadata.GetString($type.Name) -cne "UpdateFlow" -or
                $metadata.GetString($type.Namespace) -cne "TokenBar.App") {
                continue
            }
            foreach ($fieldHandle in $type.GetFields()) {
                $field = $metadata.GetFieldDefinition($fieldHandle)
                if ($metadata.GetString($field.Name) -cne "RepositoryUrl") {
                    continue
                }
                $constantHandle = $field.GetDefaultValue()
                if ($constantHandle.IsNil) {
                    throw "UpdateFlow.RepositoryUrl in $NupkgPath is not a constant."
                }
                $constant = $metadata.GetConstant($constantHandle)
                if ($constant.TypeCode -ne [System.Reflection.Metadata.ConstantTypeCode]::String) {
                    throw "UpdateFlow.RepositoryUrl in $NupkgPath is not a string."
                }
                $values.Add([System.Text.Encoding]::Unicode.GetString($metadata.GetBlobBytes($constant.Value)))
            }
        }
        if ($values.Count -ne 1) {
            throw "Expected exactly one TokenBar.App.UpdateFlow.RepositoryUrl in $NupkgPath, found $($values.Count)."
        }
        return $values[0]
    }
    finally {
        if ($null -ne $peReader) { $peReader.Dispose() }
        if ($null -ne $image) { $image.Dispose() }
        if ($null -ne $archive) { $archive.Dispose() }
    }
}

$hasDirectHash = -not [string]::IsNullOrWhiteSpace($ExpectedInnerSetupSha256)
$hasHashPath = -not [string]::IsNullOrWhiteSpace($InnerSetupSha256Path)
if ($hasDirectHash -eq $hasHashPath) {
    throw "Specify exactly one of -ExpectedInnerSetupSha256 or -InnerSetupSha256Path."
}

$resolvedInnerSha256 = if ($hasHashPath) {
    if (-not (Test-Path -LiteralPath $InnerSetupSha256Path -PathType Leaf)) {
        throw "InnerSetupSha256Path is missing: $InnerSetupSha256Path"
    }
    Assert-NoReparsePoint -Path $InnerSetupSha256Path
    $raw = (Get-Content -LiteralPath $InnerSetupSha256Path -Raw).Trim()
    Assert-ValidSha256Hex -Sha256 $raw -Label "InnerSetupSha256Path content"
}
else {
    Assert-ValidSha256Hex -Sha256 $ExpectedInnerSetupSha256 -Label "ExpectedInnerSetupSha256"
}

$summary = Assert-VelopackReleaseSignatures `
    -ReleasesRoot $ReleasesRoot `
    -Rid $Rid `
    -DeploymentMode $DeploymentMode `
    -ExpectedCertSha1 $ExpectedCertSha1 `
    -ExpectedInnerSetupSha256 $resolvedInnerSha256

Write-Output ("Verified signed Velopack release: outer={0}, innerSha256={1}, nupkg={2} (PEs={3}, ourCert={4}, preservedVendor={5})" -f `
    $summary.OuterSetup, $summary.InnerSetupSha256, $summary.NupkgName, `
    $summary.NupkgPeCount, $summary.OurCertSignedCount, $summary.PreservedVendorCount)

$repositoryUrl = Get-PackagedRepositoryUrl -NupkgPath (Join-Path (Resolve-Path -LiteralPath $ReleasesRoot).ProviderPath $summary.NupkgName)
if ($repositoryUrl -cne $expectedRepositoryUrl) {
    throw "Update source mismatch in $($summary.NupkgName): expected '$expectedRepositoryUrl', got '$repositoryUrl'."
}
Write-Output "Verified update source: $repositoryUrl"

if (-not [string]::IsNullOrWhiteSpace($PackageEvidenceOutputJson)) {
    $evidenceScript = Join-Path $PSScriptRoot "write-package-evidence.ps1"
    $evidenceArgs = @{
        ReleasesRoot = $ReleasesRoot
        OutputJson = $PackageEvidenceOutputJson
        DeploymentMode = $DeploymentMode
        Rid = $Rid
    }
    if (-not [string]::IsNullOrWhiteSpace($ExpectedFramework)) {
        $evidenceArgs.ExpectedFramework = $ExpectedFramework
    }
    & $evidenceScript @evidenceArgs
}
