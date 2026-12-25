#Requires -Version 7.0

<#
.SYNOPSIS
  Download the JDK that runs jsign and keep it only if it is the pinned file.

.DESCRIPTION
  The signing job used to let actions/setup-java find this JDK through
  api.adoptium.net. Adoptium took that service offline on 2026-12-24 while it
  investigated a security incident, and no release could be signed. The file is
  now fetched from its own release URL and checked against the SHA-256 below;
  setup-java only unpacks it (distribution: jdkfile).

  The hash was compared with a record made before the incident:
  ScoopInstaller/Java e4c7e11d (2025-04-20). A new JDK needs a new URL and a new
  hash, here and in .github/workflows/build-jsign.yml for the Linux file.
#>
[CmdletBinding()]
param(
    # Must end in .zip: setup-java chooses how to unpack by the extension.
    [Parameter(Mandatory = $true)]
    [ValidatePattern('\.zip$')]
    [string]$OutFile
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
Set-StrictMode -Version Latest

$url = "https://github.com/adoptium/temurin21-binaries/releases/download/jdk-21.0.7%2B6/OpenJDK21U-jdk_x64_windows_hotspot_21.0.7_6.zip"
$expectedSha256 = "38f4b9fa0b36def9812f6576fd45f6224630477db8c4e669ee78eaa35abb9195"

Invoke-WebRequest -Uri $url -OutFile $OutFile -MaximumRetryCount 3 -RetryIntervalSec 10 -TimeoutSec 300
$actualSha256 = (Get-FileHash -LiteralPath $OutFile -Algorithm SHA256).Hash.ToLowerInvariant()
if ($actualSha256 -cne $expectedSha256) {
    Remove-Item -LiteralPath $OutFile -Force
    throw "Signing JDK SHA-256 mismatch: expected $expectedSha256, got $actualSha256"
}
Write-Output "Verified signing JDK SHA-256: $actualSha256"
