#Requires -Version 7.0

<#
.SYNOPSIS
  Sign one Authenticode target file under an allowed root with fail-closed
  path containment, unified skip predicate, and immediate post-sign verification.

.DESCRIPTION
  Invoked by `vpk pack --signTemplate` (with bare `{{file}}`) and directly by
  packaging scripts. Never accepts credentials via parameters; signing secrets
  are read strictly from process environment variables by the underlying helper
  and all error messages are sanitized before output.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateSet("JsignCloud", "SignToolCertStore")]
    [string]$Provider,

    [Parameter(Mandatory = $true)]
    [string]$AllowedRoot,

    [Parameter(Mandatory = $true)]
    [string]$TargetPath,

    [Parameter(Mandatory = $true)]
    [string]$ExpectedCertSha1,

    [Parameter(Mandatory = $true)]
    [string[]]$TsaUrls,

    [Parameter(Mandatory = $false)]
    [string]$SignStoreType = "",

    [Parameter(Mandatory = $false)]
    [string]$JsignJar = "",

    [Parameter(Mandatory = $false)]
    [string]$JsignCacheDir = "",

    [Parameter(Mandatory = $false)]
    [string]$SetupFileName = ""
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

. (Join-Path $PSScriptRoot "lib\Authenticode.ps1")

try {
    $certSha1 = Assert-ValidCertSha1 -CertSha1 $ExpectedCertSha1
    $validatedTsaUrls = Get-ValidatedTsaUrls -TsaUrls $TsaUrls
    $validatedStoreType = ""
    if ($Provider -eq "JsignCloud") {
        $validatedStoreType = Assert-ValidSignStoreType -StoreType $SignStoreType
    }

    $resolvedTarget = Assert-ContainedSafeFilePath -AllowedRoot $AllowedRoot -TargetPath $TargetPath
    $leafName = [System.IO.Path]::GetFileName($resolvedTarget)

    $isMandatory = Test-MandatoryOurCertTarget -FilePath $resolvedTarget -SetupFileName $SetupFileName
    $needsReplace = $false

    if ($isMandatory) {
        if (Test-OurCertSignature -FilePath $resolvedTarget -ExpectedCertSha1 $certSha1) {
            Write-Output "Skipping already verified our-cert mandatory target: $leafName"
            exit 0
        }
        $needsReplace = Test-HasEmbeddedPeCertificateTable -FilePath $resolvedTarget
    }
    else {
        $sig = Get-AuthenticodeSignature -LiteralPath $resolvedTarget
        if ($null -ne $sig -and $sig.Status -eq "Valid" -and $sig.IsOSBinary -eq $false -and $null -ne $sig.SignerCertificate) {
            if ([string]::Equals($sig.SignerCertificate.Thumbprint, $certSha1, [System.StringComparison]::OrdinalIgnoreCase)) {
                if (Test-OurCertSignature -FilePath $resolvedTarget -ExpectedCertSha1 $certSha1) {
                    Write-Output "Skipping already verified our-cert third-party target: $leafName"
                    exit 0
                }
                $needsReplace = $true
            }
            else {
                if (Test-PreservedVendorDllSignature -FilePath $resolvedTarget -SetupFileName $SetupFileName) {
                    Write-Output "Preserving validly embedded-signed vendor target: $leafName"
                    exit 0
                }
                $needsReplace = $true
            }
        }
        elseif (Test-HasEmbeddedPeCertificateTable -FilePath $resolvedTarget) {
            $needsReplace = $true
        }
    }

    Invoke-AuthenticodeSignBatch `
        -Provider $Provider `
        -FilePaths @($resolvedTarget) `
        -ExpectedCertSha1 $certSha1 `
        -TsaUrls $validatedTsaUrls `
        -SignStoreType $validatedStoreType `
        -JsignJar $JsignJar `
        -JsignCacheDir $JsignCacheDir `
        -Replace:$needsReplace

    Assert-AuthenticodeSignedFile `
        -FilePath $resolvedTarget `
        -ExpectedCertSha1 $certSha1 `
        -Label $leafName

    Write-Output "Signed and verified: $leafName"
    exit 0
}
catch {
    $safeMessage = Protect-SanitizedErrorMessage -Message ([string]$_.Exception.Message)
    [Console]::Error.WriteLine("Authenticode signing failed: $safeMessage")
    exit 1
}
