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
