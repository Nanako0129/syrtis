#Requires -Version 7.0
# End-to-end and negative self-test suite for Windows Authenticode signing,
# path hygiene, inert PEReader payload extraction, 3-layer package-velopack.ps1
# dry-run, standalone verify-signed-release.ps1, and Option A1 security safeguards.
# Designed for elevated windows-latest CI runners with .NET 10.0.301 + Windows SDK signtool.

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$here = $PSScriptRoot
$repoRoot = (Resolve-Path (Join-Path $here "..\..")).Path
$packageScript = Join-Path $repoRoot "scripts\package-velopack.ps1"
$verifyScript = Join-Path $repoRoot "scripts\verify-signed-release.ps1"

. (Join-Path $repoRoot "scripts\lib\InstallerPayload.ps1")
. (Join-Path $repoRoot "scripts\lib\Authenticode.ps1")

function Assert-Throws {
    param(
        [Parameter(Mandatory = $true)][scriptblock]$Script,
        [Parameter(Mandatory = $true)][string]$Label,
        [Parameter(Mandatory = $false)][string]$MustContain = ""
    )

    $threw = $false
    try {
        & $Script | Out-Null
    }
    catch {
        $threw = $true
        $msg = [string]$_.Exception.Message
        if (-not [string]::IsNullOrWhiteSpace($MustContain) -and $msg -notlike "*$MustContain*") {
            throw ("{0}: expected error containing '{1}', got: {2}" -f $Label, $MustContain, $msg)
        }
    }

    if (-not $threw) {
        throw ("{0}: expected throw (MustContain='{1}') but succeeded." -f $Label, $MustContain)
    }
}

function Invoke-DotnetChecked {
    param(
        [Parameter(Mandatory = $true)][string[]]$Arguments,
        [Parameter(Mandatory = $true)][string]$Label,
        [Parameter(Mandatory = $false)][string]$WorkingDirectory = ""
    )

    $dotnetCmd = Get-Command "dotnet" -ErrorAction Stop
    $res = Invoke-NativeProcessCaptured `
        -FileName $dotnetCmd.Source `
        -Arguments $Arguments `
        -WorkingDirectory $WorkingDirectory
    if ($res.ExitCode -ne 0) {
        throw ("{0} failed (exit code {1}):`n{2}`n{3}" -f $Label, $res.ExitCode, $res.StdOut, $res.StdErr)
    }
}

function Add-PublicCertToLocalMachineRoot {
    param([Parameter(Mandatory = $true)][System.Security.Cryptography.X509Certificates.X509Certificate2]$Cert)

    $pubBytes = $Cert.Export([System.Security.Cryptography.X509Certificates.X509ContentType]::Cert)
    $pubCert = [System.Security.Cryptography.X509Certificates.X509Certificate2]::new($pubBytes)
    $store = [System.Security.Cryptography.X509Certificates.X509Store]::new(
        [System.Security.Cryptography.X509Certificates.StoreName]::Root,
        [System.Security.Cryptography.X509Certificates.StoreLocation]::LocalMachine
    )
    try {
        $store.Open([System.Security.Cryptography.X509Certificates.OpenFlags]::ReadWrite)
        $store.Add($pubCert)
    }
    finally {
        $store.Close()
        $store.Dispose()
        $pubCert.Dispose()
    }
}

function Remove-CertByThumbprintFromStore {
    param(
        [Parameter(Mandatory = $true)][string]$Thumbprint,
        [Parameter(Mandatory = $true)][System.Security.Cryptography.X509Certificates.StoreName]$StoreName,
        [Parameter(Mandatory = $true)][System.Security.Cryptography.X509Certificates.StoreLocation]$StoreLocation
    )

    $store = [System.Security.Cryptography.X509Certificates.X509Store]::new($StoreName, $StoreLocation)
    try {
        $store.Open([System.Security.Cryptography.X509Certificates.OpenFlags]::ReadWrite)
        $found = $store.Certificates.Find(
            [System.Security.Cryptography.X509Certificates.X509FindType]::FindByThumbprint,
            $Thumbprint,
            $false
        )
        foreach ($c in $found) {
            if ($c.HasPrivateKey) {
                $rsa = $null
                try {
                    $rsa = [System.Security.Cryptography.X509Certificates.RSACertificateExtensions]::GetRSAPrivateKey($c)
                    if ($rsa -is [System.Security.Cryptography.RSACng] -and $null -ne $rsa.Key) {
                        $rsa.Key.Delete()
                    }
                    elseif ($rsa -is [System.Security.Cryptography.RSACryptoServiceProvider]) {
                        $rsa.PersistKeyInCsp = $false
                    }
                }
                catch {
                    Write-Warning ("Best-effort private key cleanup failed for {0}: {1}" -f $Thumbprint, $_.Exception.Message)
                }
                finally {
                    if ($null -ne $rsa) {
                        $rsa.Dispose()
                    }
                }
            }
            $store.Remove($c)
        }
    }
    catch {
        Write-Warning ("Best-effort cert cleanup failed for {0} in {1}\{2}: {3}" -f `
            $Thumbprint, $StoreLocation, $StoreName, $_.Exception.Message)
    }
    finally {
        $store.Close()
        $store.Dispose()
    }
}

function Read-RepoVersionContract {
    $propsPath = Join-Path $repoRoot "Directory.Build.props"
    $doc = [xml](Get-Content -LiteralPath $propsPath -Raw)
    $product = ($doc.SelectSingleNode("/*[local-name()='Project']/*[local-name()='PropertyGroup']/*[local-name()='TbProductName']")).InnerText.Trim()
    $semantic = ($doc.SelectSingleNode("/*[local-name()='Project']/*[local-name()='PropertyGroup']/*[local-name()='TbSemanticVersion']")).InnerText.Trim()
    return [pscustomobject]@{
        ProductName = $product
        SemanticVersion = $semantic
    }
}

function Write-SyntheticEvidenceJson {
    param(
        [Parameter(Mandatory = $true)][string]$ArtifactDir,
        [Parameter(Mandatory = $true)][string]$ProductName,
        [Parameter(Mandatory = $true)][string]$SemanticVersion,
        [Parameter(Mandatory = $true)][string]$Rid,
        [Parameter(Mandatory = $true)][string]$DeploymentMode,
        [Parameter(Mandatory = $true)][string]$GitSha
    )

    $publishDir = Join-Path $ArtifactDir "publish"
    $publishFull = [System.IO.Path]::GetFullPath($publishDir).TrimEnd('\', '/')
    $publishPrefix = $publishFull + [System.IO.Path]::DirectorySeparatorChar

    $inventory = @(
        Get-ChildItem -LiteralPath $publishFull -Recurse -File | Sort-Object FullName | ForEach-Object {
            $rel = $_.FullName.Substring($publishPrefix.Length).Replace('\', '/')
            [pscustomobject]@{
                path = $rel
                bytes = [int64]$_.Length
                sha256 = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
            }
        }
    )

    $evidence = [ordered]@{
        schema = "phase10-app-evidence.v1"
        productName = $ProductName
        semanticVersion = $SemanticVersion
        deploymentMode = $DeploymentMode
        rid = $Rid
        gitSha = $GitSha.ToLowerInvariant()
        inventory = $inventory
    }

    ($evidence | ConvertTo-Json -Depth 8) | Set-Content -LiteralPath (Join-Path $ArtifactDir "evidence.json") -Encoding utf8
}

# Generic third-party public RFC 3161 test TSAs used solely by this CI test script
# for live Windows Root Store /tw timestamp verification.
$testTsas = @("http://timestamp.digicert.com", "http://timestamp.sectigo.com")
$runnerTemp = [System.Environment]::GetEnvironmentVariable("RUNNER_TEMP")
$tempBase = if (-not [string]::IsNullOrWhiteSpace($runnerTemp)) {
    $runnerTemp
}
else {
    [System.IO.Path]::GetTempPath()
}
$scratch = Join-Path $tempBase ("syrtis-sign-test-" + [guid]::NewGuid().ToString("n").Substring(0, 12))
New-Item -ItemType Directory -Path $scratch -Force | Out-Null

$createdThumbprints = [System.Collections.Generic.List[string]]::new()
$reparseCleanups = [System.Collections.Generic.List[string]]::new()

try {
    $signTool = Resolve-SignToolPath
    Write-Output "Using signtool: $signTool"

    $contract = Read-RepoVersionContract
    $testGitSha = "0123456789abcdef0123456789abcdef01234567"

    # -------------------------------------------------------------------------
    # Setup: Ephemeral self-signed Code Signing Cert A ("our cert") & Cert B ("vendor cert")
    # -------------------------------------------------------------------------
    $certA = New-SelfSignedCertificate -Type CodeSigningCert `
        -Subject "CN=Syrtis CI Ephemeral Signer A" `
        -KeyAlgorithm RSA -KeyLength 2048 -HashAlgorithm SHA256 `
        -CertStoreLocation "Cert:\CurrentUser\My" `
        -NotAfter (Get-Date).AddHours(2)
    [void]$createdThumbprints.Add($certA.Thumbprint)
    Add-PublicCertToLocalMachineRoot -Cert $certA

    $certB = New-SelfSignedCertificate -Type CodeSigningCert `
        -Subject "CN=Syrtis CI Ephemeral Vendor B" `
        -KeyAlgorithm RSA -KeyLength 2048 -HashAlgorithm SHA256 `
        -CertStoreLocation "Cert:\CurrentUser\My" `
        -NotAfter (Get-Date).AddHours(2)
    [void]$createdThumbprints.Add($certB.Thumbprint)
    Add-PublicCertToLocalMachineRoot -Cert $certB

    $certAThumb = $certA.Thumbprint.ToUpperInvariant()
    $certBThumb = $certB.Thumbprint.ToUpperInvariant()
    Write-Output "Created ephemeral test certs: CertA=$certAThumb CertB=$certBThumb"

    # -------------------------------------------------------------------------
    # Test 1: Path-hygiene & reparse-point rejections
    # -------------------------------------------------------------------------
    $badRelPaths = @(
        @{ Path = "%SECRET%/foo.dll"; Label = "percent env expansion" },
        @{ Path = "a&b/foo.dll"; Label = "ampersand shell metachar" },
        @{ Path = "./foo.dll"; Label = "leading dot segment" },
        @{ Path = "sub/./foo.dll"; Label = "middle dot segment" },
        @{ Path = "../evil.dll"; Label = "leading dot-dot segment" },
        @{ Path = "sub/../evil.dll"; Label = "middle dot-dot segment" },
        @{ Path = "/leading.dll"; Label = "leading slash" },
        @{ Path = "trailing/"; Label = "trailing slash" },
        @{ Path = "double//slash.dll"; Label = "empty segment double slash" },
        @{ Path = "has space.dll"; Label = "space in filename" },
        @{ Path = "back\slash.dll"; Label = "backslash separator" },
        @{ Path = "C:/drive.dll"; Label = "drive colon" }
    )
    foreach ($case in $badRelPaths) {
        $p = $case.Path
        Assert-Throws -Label ("Assert-SafeRelativePath rejects " + $case.Label) -Script {
            Assert-SafeRelativePath -RelativePath $p
        }
    }
    Assert-SafeRelativePath -RelativePath "lib/app/Syrtis.App.exe"
    Assert-SafeRelativePath -RelativePath "Assets/anim-sand0/frame-000.png"

    foreach ($badCmd in @(
        "C:\temp\%WIN_SIGN_STOREPASS%\out",
        "C:\temp\a&b\out",
        "C:\temp\has space\out",
        "C:\temp\..\escape",
        "C:\temp\line1`nline2"
    )) {
        $cp = $badCmd
        Assert-Throws -Label "Assert-SafeCommandPath rejects '$cp'" -Script {
            Assert-SafeCommandPath -Path $cp -Label "TestCmdPath"
        }
    }

    # Symlink / Junction reparse-point checks
    $rpBase = Join-Path $scratch "reparse-tests"
    $rpAllowed = Join-Path $rpBase "allowed"
    $rpSibling = Join-Path $rpBase "allowed2"
    $rpOutside = Join-Path $rpBase "outside"
    New-Item -ItemType Directory -Path $rpAllowed, $rpSibling, $rpOutside -Force | Out-Null
    $rpOutsideFile = Join-Path $rpOutside "secret.dll"
    $rpSiblingFile = Join-Path $rpSibling "sibling.dll"
    Set-Content -LiteralPath $rpOutsideFile -Value "outside" -Encoding ascii
    Set-Content -LiteralPath $rpSiblingFile -Value "sibling" -Encoding ascii

    # Sibling prefix escape check (allowed2 must not match allowed)
    Assert-Throws -Label "Assert-ContainedSafeFilePath rejects sibling prefix" -MustContain "escapes AllowedRoot" -Script {
        Assert-ContainedSafeFilePath -AllowedRoot $rpAllowed -TargetPath $rpSiblingFile
    }

    # Directory junction inside tree
    $rpJunction = Join-Path $rpAllowed "linked-dir"
    New-Item -ItemType Junction -Path $rpJunction -Target $rpOutside | Out-Null
    [void]$reparseCleanups.Add($rpJunction)
    Assert-Throws -Label "Assert-SafeDirectoryTree rejects directory junction" -MustContain "Reparse point" -Script {
        Assert-SafeDirectoryTree -RootPath $rpAllowed
    }
    Assert-Throws -Label "Assert-ContainedSafeFilePath rejects file under junction" -MustContain "Reparse point" -Script {
        Assert-ContainedSafeFilePath -AllowedRoot $rpAllowed -TargetPath (Join-Path $rpJunction "secret.dll")
    }
    [System.IO.Directory]::Delete($rpJunction)

    # File symbolic link inside tree
    $rpSymlink = Join-Path $rpAllowed "linked.dll"
    New-Item -ItemType SymbolicLink -Path $rpSymlink -Target $rpOutsideFile | Out-Null
    [void]$reparseCleanups.Add($rpSymlink)
    Assert-Throws -Label "Assert-SafeDirectoryTree rejects file symlink" -MustContain "Reparse point" -Script {
        Assert-SafeDirectoryTree -RootPath $rpAllowed
    }
    Assert-Throws -Label "Assert-ContainedSafeFilePath rejects file symlink" -MustContain "Reparse point" -Script {
        Assert-ContainedSafeFilePath -AllowedRoot $rpAllowed -TargetPath $rpSymlink
    }
    [System.IO.File]::Delete($rpSymlink)
    Write-Output "PASS Test 1: path-hygiene and reparse-point rejections"

    # -------------------------------------------------------------------------
    # Build tiny real win-x64 PE binaries (0x8664) for signing & dry-run tests
    # -------------------------------------------------------------------------
    $synthSrc = Join-Path $scratch "synth-src"
    $appProjDir = Join-Path $synthSrc "app"
    $libProjDir = Join-Path $synthSrc "lib"
    $synthAppOut = Join-Path $scratch "synth-app-out"
    $synthLibOut = Join-Path $scratch "synth-lib-out"
    New-Item -ItemType Directory -Path $appProjDir, $libProjDir -Force | Out-Null

    @'
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <OutputType>Exe</OutputType>
    <TargetFramework>net10.0</TargetFramework>
    <RuntimeIdentifier>win-x64</RuntimeIdentifier>
    <PlatformTarget>x64</PlatformTarget>
    <SelfContained>false</SelfContained>
    <UseAppHost>true</UseAppHost>
    <AssemblyName>Syrtis.App</AssemblyName>
    <DebugType>none</DebugType>
    <RestorePackagesWithLockFile>false</RestorePackagesWithLockFile>
  </PropertyGroup>
  <ItemGroup>
    <PackageReference Include="Velopack" Version="1.2.0" />
  </ItemGroup>
</Project>
'@ | Set-Content -LiteralPath (Join-Path $appProjDir "Syrtis.App.csproj") -Encoding utf8
    @'
Velopack.VelopackApp.Build().Run();
System.Console.WriteLine("syrtis-sign-selftest");

// What verify-signed-release.ps1 reads. The OLD_REPOSITORY build has the right
// address too, but not as the update source.
namespace TokenBar.App
{
    internal class UpdateFlow
    {
#if OLD_REPOSITORY
        internal const string RepositoryUrl = "https://github.com/Nanako0129/Syrtis-Windows";
        internal const string Elsewhere = "https://github.com/Nanako0129/syrtis";
#else
        internal const string RepositoryUrl = "https://github.com/Nanako0129/syrtis";
#endif
    }
}
'@ | Set-Content -LiteralPath (Join-Path $appProjDir "Program.cs") -Encoding utf8

    @'
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <OutputType>Library</OutputType>
    <TargetFramework>net10.0</TargetFramework>
    <PlatformTarget>x64</PlatformTarget>
    <AssemblyName>SynthLib</AssemblyName>
    <DebugType>none</DebugType>
    <RestorePackagesWithLockFile>false</RestorePackagesWithLockFile>
  </PropertyGroup>
</Project>
'@ | Set-Content -LiteralPath (Join-Path $libProjDir "SynthLib.csproj") -Encoding utf8
    'public static class SynthMarker { public static int Id => 1; }' | Set-Content -LiteralPath (Join-Path $libProjDir "Marker.cs") -Encoding utf8

    Invoke-DotnetChecked -Label "Publish synthetic win-x64 app" -Arguments @(
        "publish", (Join-Path $appProjDir "Syrtis.App.csproj"),
        "-c", "Release", "-r", "win-x64", "--no-self-contained",
        "-o", $synthAppOut
    )
    $synthOldRepoOut = Join-Path $scratch "synth-old-repo-out"
    Invoke-DotnetChecked -Label "Publish synthetic win-x64 app with the old update source" -Arguments @(
        "publish", (Join-Path $appProjDir "Syrtis.App.csproj"),
        "-c", "Release", "-r", "win-x64", "--no-self-contained",
        "-p:DefineConstants=OLD_REPOSITORY",
        "-o", $synthOldRepoOut
    )
    Invoke-DotnetChecked -Label "Build synthetic win-x64 lib" -Arguments @(
        "build", (Join-Path $libProjDir "SynthLib.csproj"),
        "-c", "Release",
        "-o", $synthLibOut
    )

    $baseExe = Join-Path $synthAppOut "Syrtis.App.exe"
    $baseAppDll = Join-Path $synthAppOut "Syrtis.App.dll"
    $baseLibDll = Join-Path $synthLibOut "SynthLib.dll"

    Assert-PeMachineArchitecture -Path $baseExe -Rid "win-x64"
    Assert-PeMachineArchitecture -Path $baseLibDll -Rid "win-x64"

    # Pre-restore vpk tool and Syrtis.Installer once so dry-run exercises -SkipToolRestore & -SkipInstallerRestore
    Invoke-DotnetChecked -Label "dotnet tool restore" -Arguments @("tool", "restore") -WorkingDirectory $repoRoot
    Invoke-DotnetChecked -Label "Syrtis.Installer locked restore" -Arguments @(
        "restore", (Join-Path $repoRoot "src\Syrtis.Installer\Syrtis.Installer.csproj"), "--locked-mode"
    ) -WorkingDirectory $repoRoot

    # -------------------------------------------------------------------------
    # Test 2: Layer 1a vendor skip vs mandatory target + OS-catalog-only rejection
    # -------------------------------------------------------------------------
    $unitDir = Join-Path $scratch "unit-pes"
    New-Item -ItemType Directory -Path $unitDir -Force | Out-Null

    $vendorUnitDll = Join-Path $unitDir "VendorSigned.dll"
    Copy-Item -LiteralPath $baseLibDll -Destination $vendorUnitDll -Force
    Invoke-SignToolCertStoreBatch -FilePaths @($vendorUnitDll) -ExpectedCertSha1 $certBThumb -TsaUrls $testTsas

    if (-not (Test-PreservedVendorDllSignature -FilePath $vendorUnitDll)) {
        throw "Test 2: Cert B embedded-signed VendorSigned.dll should satisfy Test-PreservedVendorDllSignature."
    }

    # Mandatory first-party filename signed with Cert B must NEVER be skipped as vendor DLL
    $mandatoryCertBDll = Join-Path $unitDir "Syrtis.App.dll"
    Copy-Item -LiteralPath $vendorUnitDll -Destination $mandatoryCertBDll -Force
    if (Test-PreservedVendorDllSignature -FilePath $mandatoryCertBDll) {
        throw "Test 2: Mandatory filename Syrtis.App.dll must NEVER satisfy Test-PreservedVendorDllSignature."
    }

    # Validly embedded-signed non-mandatory .exe must NEVER be skipped as vendor DLL
    $vendorUnitExe = Join-Path $unitDir "VendorHelper.exe"
    Copy-Item -LiteralPath $baseExe -Destination $vendorUnitExe -Force
    Invoke-SignToolCertStoreBatch -FilePaths @($vendorUnitExe) -ExpectedCertSha1 $certBThumb -TsaUrls $testTsas
    if (-not (Test-EmbeddedAuthenticodeSignature -FilePath $vendorUnitExe)) {
        throw "Test 2: Cert B embedded-signed VendorHelper.exe setup should satisfy Test-EmbeddedAuthenticodeSignature."
    }
    if (Test-PreservedVendorDllSignature -FilePath $vendorUnitExe) {
        throw "Test 2: Validly signed non-mandatory .exe (VendorHelper.exe) must NEVER satisfy Test-PreservedVendorDllSignature."
    }

    # OS-catalog-only Windows binary (IsOSBinary=true) must NEVER be skipped as embedded vendor DLL
    $osCatalogCandidate = $null
    foreach ($sysPath in @(
        (Join-Path $env:SystemRoot "System32\kernel32.dll"),
        (Join-Path $env:SystemRoot "System32\notepad.exe"),
        (Join-Path $env:SystemRoot "System32\cmd.exe")
    )) {
        if (Test-Path -LiteralPath $sysPath -PathType Leaf) {
            $sysSig = Get-AuthenticodeSignature -LiteralPath $sysPath
            if ($null -ne $sysSig -and $sysSig.Status -eq "Valid" -and $sysSig.IsOSBinary -eq $true) {
                $osCatalogCandidate = $sysPath
                break
            }
        }
    }
    if ($null -eq $osCatalogCandidate) {
        throw "Test 2: Could not locate an OS-catalog-signed Windows binary (IsOSBinary=true) under System32."
    }
    if (Test-PreservedVendorDllSignature -FilePath $osCatalogCandidate) {
        throw "Test 2: OS-catalog-signed binary '$osCatalogCandidate' must NOT be accepted by Test-PreservedVendorDllSignature."
    }
    if (Test-OurCertSignature -FilePath $osCatalogCandidate -ExpectedCertSha1 $certAThumb) {
        throw "Test 2: OS-catalog-signed binary '$osCatalogCandidate' must NOT be accepted by Test-OurCertSignature."
    }
    Write-Output "PASS Test 2: vendor preserve vs mandatory target, signed non-mandatory .exe, + OS-catalog rejection ($osCatalogCandidate)"

    # -------------------------------------------------------------------------
    # Test 5: All 4 negative Authenticode verification cases (/all /pa /tw /v)
    # -------------------------------------------------------------------------
    # (5a) Unsigned PE fails
    $unsignedPe = Join-Path $unitDir "UnsignedCheck.dll"
    Copy-Item -LiteralPath $baseLibDll -Destination $unsignedPe -Force
    Assert-Throws -Label "Negative 5a: unsigned PE" -MustContain "Authenticode verification failed" -Script {
        Assert-AuthenticodeSignedFile -FilePath $unsignedPe -ExpectedCertSha1 $certAThumb -Label "unsigned"
    }

    # (5b) Cert A signed WITHOUT timestamp fails (/all /pa /tw /v + TimeStamperCertificate)
    $noTsPe = Join-Path $unitDir "NoTimestamp.dll"
    Copy-Item -LiteralPath $baseLibDll -Destination $noTsPe -Force
    $noTsRes = Invoke-NativeProcessCaptured -FileName $signTool -Arguments @(
        "sign", "/s", "My", "/sha1", $certAThumb, "/fd", "SHA256", $noTsPe
    )
    if ($noTsRes.ExitCode -ne 0) {
        throw "Failed to create untimestamped test binary: $($noTsRes.StdOut) $($noTsRes.StdErr)"
    }
    $noTsVerify = Invoke-NativeProcessCaptured -FileName $signTool -Arguments @(
        "verify", "/all", "/pa", "/tw", "/v", $noTsPe
    )
    if ($noTsVerify.ExitCode -eq 0) {
        throw "Negative 5b: signtool verify /all /pa /tw /v unexpectedly succeeded on an untimestamped PE."
    }
    Assert-Throws -Label "Negative 5b: signed without timestamp" -MustContain "timestamp" -Script {
        Assert-AuthenticodeSignedFile -FilePath $noTsPe -ExpectedCertSha1 $certAThumb -Label "no-timestamp"
    }

    # (5c) Cert B in mandatory first-party slot fails thumbprint check
    Assert-Throws -Label "Negative 5c: wrong cert thumbprint (Cert B in Syrtis.App.dll)" -MustContain "thumbprint mismatch" -Script {
        Assert-AuthenticodeSignedFile -FilePath $mandatoryCertBDll -ExpectedCertSha1 $certAThumb -Label "wrong-cert"
    }

    # (5d) 1-byte tamper after valid Cert A + RFC 3161 signing fails
    $tamperPe = Join-Path $unitDir "Tampered.dll"
    Copy-Item -LiteralPath $baseLibDll -Destination $tamperPe -Force
    Invoke-SignToolCertStoreBatch -FilePaths @($tamperPe) -ExpectedCertSha1 $certAThumb -TsaUrls $testTsas
    Assert-AuthenticodeSignedFile -FilePath $tamperPe -ExpectedCertSha1 $certAThumb -Label "pre-tamper"
    $bytes = [System.IO.File]::ReadAllBytes($tamperPe)
    # Flip a byte inside the DOS stub text region (offset 0x4E, covered by Authenticode hash)
    $bytes[0x4E] = [byte]($bytes[0x4E] -bxor 0xFF)
    [System.IO.File]::WriteAllBytes($tamperPe, $bytes)
    Assert-Throws -Label "Negative 5d: 1-byte post-sign tamper" -MustContain "Authenticode verification failed" -Script {
        Assert-AuthenticodeSignedFile -FilePath $tamperPe -ExpectedCertSha1 $certAThumb -Label "post-tamper"
    }
    Write-Output "PASS Test 5: all 4 negative verification cases (unsigned, no-timestamp, wrong-cert, 1-byte tamper)"

    # -------------------------------------------------------------------------
    # Test 3: End-to-end 3-layer dry-run through package-velopack.ps1 + verify-signed-release.ps1
    # -------------------------------------------------------------------------
    $artifactName = "{0}-App-{1}-win-x64-Full" -f $contract.ProductName, $contract.SemanticVersion
    $synthArtifactParent = Join-Path $scratch "synth-artifact-root"
    $synthArtifactDir = Join-Path $synthArtifactParent $artifactName
    $synthPublish = Join-Path $synthArtifactDir "publish"
    New-Item -ItemType Directory -Path $synthPublish -Force | Out-Null

    Copy-Item -Path (Join-Path $synthAppOut "*") -Destination $synthPublish -Recurse -Force
    Copy-Item -LiteralPath $baseLibDll -Destination (Join-Path $synthPublish "TokenBar.Core.dll") -Force
    Copy-Item -LiteralPath $baseLibDll -Destination (Join-Path $synthPublish "TokenBar.Interop.dll") -Force
    Copy-Item -LiteralPath $baseLibDll -Destination (Join-Path $synthPublish "tb_core_ffi.dll") -Force
    Copy-Item -LiteralPath $baseLibDll -Destination (Join-Path $synthPublish "ThirdPartyUnsigned.dll") -Force
    Copy-Item -LiteralPath $vendorUnitDll -Destination (Join-Path $synthPublish "VendorSigned.dll") -Force

    Write-SyntheticEvidenceJson `
        -ArtifactDir $synthArtifactDir `
        -ProductName $contract.ProductName `
        -SemanticVersion $contract.SemanticVersion `
        -Rid "win-x64" `
        -DeploymentMode "Full" `
        -GitSha $testGitSha

    $pkgOut = Join-Path $scratch "pkg-out-signed"
    & $packageScript `
        -Rid "win-x64" `
        -OutputRoot $pkgOut `
        -DeploymentMode "Full" `
        -ExistingAppArtifactRoot $synthArtifactParent `
        -ExpectedGitSha $testGitSha `
        -SkipToolRestore `
        -SkipInstallerRestore `
        -RequireSigned `
        -SignProvider "SignToolCertStore" `
        -ExpectedCertSha1 $certAThumb `
        -TsaUrls $testTsas

    $releasesDir = Join-Path $pkgOut "releases"
    $innerShaFile = Join-Path $pkgOut "inner-setup.sha256"
    $vpkTmpDir = Join-Path $pkgOut "vpk-tmp"
    $stagedDir = Join-Path $pkgOut "staged-publish"

    if (-not (Test-Path -LiteralPath $innerShaFile -PathType Leaf)) {
        throw "Test 3: inner-setup.sha256 missing under OutputRoot."
    }
    if (Test-Path -LiteralPath (Join-Path $releasesDir "inner-setup.sha256")) {
        throw "Test 3: inner-setup.sha256 must be strictly outside releases/."
    }
    if (-not (Test-Path -LiteralPath $vpkTmpDir -PathType Container)) {
        throw "Test 3: vpk-tmp directory was not created under OutputRoot."
    }

    # Original input artifact must remain untouched/unsigned
    if (Test-HasEmbeddedPeCertificateTable -FilePath (Join-Path $synthPublish "Syrtis.App.exe")) {
        throw "Test 3: ExistingAppArtifactRoot input Syrtis.App.exe was mutated (expected read-only staging)."
    }

    # Layer 1a preserved Cert B on VendorSigned.dll and signed ThirdPartyUnsigned.dll + first-party with Cert A
    $stagedVendorSig = Get-AuthenticodeSignature -LiteralPath (Join-Path $stagedDir "VendorSigned.dll")
    if ($null -eq $stagedVendorSig -or $stagedVendorSig.SignerCertificate.Thumbprint -ine $certBThumb) {
        throw "Test 3: Layer 1a did not preserve Cert B signature on VendorSigned.dll."
    }
    Assert-AuthenticodeSignedFile -FilePath (Join-Path $stagedDir "ThirdPartyUnsigned.dll") -ExpectedCertSha1 $certAThumb -Label "staged ThirdPartyUnsigned.dll"
    foreach ($fp in (Get-FirstPartyBinaryNames)) {
        Assert-AuthenticodeSignedFile -FilePath (Join-Path $stagedDir $fp) -ExpectedCertSha1 $certAThumb -Label "staged $fp"
    }

    # Standalone zero-secret post-pack verifier + package evidence
    $pkgEvidencePath = Join-Path $pkgOut "package-evidence.json"
    & $verifyScript `
        -ReleasesRoot $releasesDir `
        -Rid "win-x64" `
        -DeploymentMode "Full" `
        -ExpectedCertSha1 $certAThumb `
        -InnerSetupSha256Path $innerShaFile `
        -PackageEvidenceOutputJson $pkgEvidencePath

    if (-not (Test-Path -LiteralPath $pkgEvidencePath -PathType Leaf)) {
        throw "Test 3: verify-signed-release.ps1 did not emit package-evidence.json."
    }
    $pkgEvidenceDoc = Get-Content -LiteralPath $pkgEvidencePath -Raw | ConvertFrom-Json
    if ($pkgEvidenceDoc.channel -cne "win-x64") {
        throw "Test 3: package-evidence.json channel mismatch: $($pkgEvidenceDoc.channel)"
    }
    Write-Output "PASS Test 3: end-to-end 3-layer signed package-velopack.ps1 + standalone verify-signed-release.ps1"

    # -------------------------------------------------------------------------
    # Test 4: PEReader extraction & hash verification on real signed Syrtis.Installer.exe
    # -------------------------------------------------------------------------
    $outerSetupPath = Join-Path $releasesDir "Nyanako.Syrtis-win-x64-Setup.exe"
    $expectedInnerSha = (Get-Content -LiteralPath $innerShaFile -Raw).Trim()
    $readBackSha = Get-EmbeddedPayloadSha256 -PePath $outerSetupPath
    if ($readBackSha -ine $expectedInnerSha) {
        throw "Test 4: PEReader SHA-256 ($readBackSha) did not match inner-setup.sha256 ($expectedInnerSha)."
    }

    $exportedInnerPath = Join-Path $scratch "exported-inner-setup.exe"
    $exportInfo = Export-EmbeddedPayloadResource -PePath $outerSetupPath -DestinationPath $exportedInnerPath -Force
    if ($exportInfo.Sha256 -ine $expectedInnerSha) {
        throw "Test 4: Export-EmbeddedPayloadResource SHA-256 mismatch."
    }
    Assert-AuthenticodeSignedFile -FilePath $exportedInnerPath -ExpectedCertSha1 $certAThumb -Label "exported inner Setup.exe"

    # Missing resource fails closed
    Assert-Throws -Label "Test 4: missing embedded payload resource" -MustContain "does not contain embedded payload resource" -Script {
        Get-EmbeddedPayloadSha256 -PePath $baseAppDll
    }

    # Wrong expected inner SHA-256 fails closed
    $wrongSha = "0" * 64
    Assert-Throws -Label "Test 4: mismatched ExpectedInnerSetupSha256" -MustContain "Inner Setup.exe SHA-256 mismatch" -Script {
        & $verifyScript `
            -ReleasesRoot $releasesDir `
            -Rid "win-x64" `
            -DeploymentMode "Full" `
            -ExpectedCertSha1 $certAThumb `
            -ExpectedInnerSetupSha256 $wrongSha
    }

    # A correctly signed app that asks the old repository for updates fails closed
    $oldRepoReleases = Join-Path $scratch "old-repo-releases"
    Copy-Item -LiteralPath $releasesDir -Destination $oldRepoReleases -Recurse -Force
    $oldRepoDll = Join-Path $synthOldRepoOut "Syrtis.App.dll"
    Invoke-SignToolCertStoreBatch -FilePaths @($oldRepoDll) -ExpectedCertSha1 $certAThumb -TsaUrls $testTsas
    $oldRepoNupkg = @(Get-ChildItem -LiteralPath $oldRepoReleases -File -Filter "*-full.nupkg")
    if ($oldRepoNupkg.Count -ne 1) {
        throw "Test 4: expected exactly one full nupkg, found $($oldRepoNupkg.Count)."
    }
    $oldRepoZip = [System.IO.Compression.ZipFile]::Open($oldRepoNupkg[0].FullName, [System.IO.Compression.ZipArchiveMode]::Update)
    try {
        $oldRepoZip.GetEntry("lib/app/Syrtis.App.dll").Delete()
        [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($oldRepoZip, $oldRepoDll, "lib/app/Syrtis.App.dll")
    }
    finally {
        $oldRepoZip.Dispose()
    }
    Assert-Throws -Label "Test 4: app with the old update source" -MustContain "Update source mismatch" -Script {
        & $verifyScript `
            -ReleasesRoot $oldRepoReleases `
            -Rid "win-x64" `
            -DeploymentMode "Full" `
            -ExpectedCertSha1 $certAThumb `
            -InnerSetupSha256Path $innerShaFile
    }

    # Missing both inner hash inputs fails closed
    Assert-Throws -Label "Test 4: verify-signed-release requires inner hash" -MustContain "Specify exactly one" -Script {
        & $verifyScript `
            -ReleasesRoot $releasesDir `
            -Rid "win-x64" `
            -DeploymentMode "Full" `
            -ExpectedCertSha1 $certAThumb
    }

    # Tampered embedded payload byte changes PEReader hash
    $tamperedOuter = Join-Path $scratch "tampered-outer-setup.exe"
    Copy-Item -LiteralPath $outerSetupPath -Destination $tamperedOuter -Force
    $span = Get-EmbeddedResourceBytesInfo -PePath $tamperedOuter
    $outerBytes = [System.IO.File]::ReadAllBytes($tamperedOuter)
    $outerBytes[$span.DataFileOffset] = [byte]($outerBytes[$span.DataFileOffset] -bxor 0xFF)
    [System.IO.File]::WriteAllBytes($tamperedOuter, $outerBytes)
    $tamperedPayloadSha = Get-EmbeddedPayloadSha256 -PePath $tamperedOuter
    if ($tamperedPayloadSha -ieq $expectedInnerSha) {
        throw "Test 4: PEReader failed to detect 1-byte embedded payload tamper."
    }
    Write-Output "PASS Test 4: PEReader payload hash, extraction, missing-resource, update-source, and tamper detection"

    # -------------------------------------------------------------------------
    # Test 6: evidence.json rid/PE-arch swap, ExpectedGitSha, inventory, & 5-binary pre-check
    # -------------------------------------------------------------------------
    # 6a: PE architecture mismatch (evidence claims win-arm64, PEs are 0x8664)
    $archSwapDir = Join-Path $scratch "neg-arch-swap"
    $archSwapPublish = Join-Path $archSwapDir "publish"
    Copy-Item -LiteralPath $synthPublish -Destination $archSwapPublish -Recurse -Force
    Write-SyntheticEvidenceJson `
        -ArtifactDir $archSwapDir `
        -ProductName $contract.ProductName `
        -SemanticVersion $contract.SemanticVersion `
        -Rid "win-arm64" `
        -DeploymentMode "Full" `
        -GitSha $testGitSha
    Assert-Throws -Label "Test 6a: PE arch swap (x64 binary claimed as win-arm64)" -MustContain "PE machine architecture mismatch" -Script {
        & $packageScript `
            -Rid "win-arm64" `
            -OutputRoot (Join-Path $scratch "pkg-neg-arch-swap") `
            -DeploymentMode "Full" `
            -ExistingAppArtifactRoot $archSwapDir `
            -ExpectedGitSha $testGitSha `
            -SkipToolRestore `
            -SkipInstallerRestore `
            -RequireSigned `
            -SignProvider "SignToolCertStore" `
            -ExpectedCertSha1 $certAThumb `
            -TsaUrls $testTsas
    }

    # 6b: evidence.rid mismatch (win-x64 evidence requested as win-arm64)
    Assert-Throws -Label "Test 6b: evidence.rid mismatch" -MustContain "evidence.rid mismatch" -Script {
        & $packageScript `
            -Rid "win-arm64" `
            -OutputRoot (Join-Path $scratch "pkg-neg-rid-mismatch") `
            -DeploymentMode "Full" `
            -ExistingAppArtifactRoot $synthArtifactDir `
            -ExpectedGitSha $testGitSha `
            -SkipToolRestore `
            -SkipInstallerRestore `
            -RequireSigned `
            -SignProvider "SignToolCertStore" `
            -ExpectedCertSha1 $certAThumb `
            -TsaUrls $testTsas
    }

    # 6c: missing ExpectedGitSha with ExistingAppArtifactRoot + RequireSigned
    Assert-Throws -Label "Test 6c: missing ExpectedGitSha" -MustContain "ExpectedGitSha" -Script {
        & $packageScript `
            -Rid "win-x64" `
            -OutputRoot (Join-Path $scratch "pkg-neg-no-gitsha") `
            -DeploymentMode "Full" `
            -ExistingAppArtifactRoot $synthArtifactParent `
            -SkipToolRestore `
            -SkipInstallerRestore `
            -RequireSigned `
            -SignProvider "SignToolCertStore" `
            -ExpectedCertSha1 $certAThumb `
            -TsaUrls $testTsas
    }

    # 6d: mismatched ExpectedGitSha
    $wrongGitSha = "fedcba9876543210fedcba9876543210fedcba98"
    Assert-Throws -Label "Test 6d: mismatched ExpectedGitSha" -MustContain "gitSha mismatch" -Script {
        & $packageScript `
            -Rid "win-x64" `
            -OutputRoot (Join-Path $scratch "pkg-neg-wrong-gitsha") `
            -DeploymentMode "Full" `
            -ExistingAppArtifactRoot $synthArtifactParent `
            -ExpectedGitSha $wrongGitSha `
            -SkipToolRestore `
            -SkipInstallerRestore `
            -RequireSigned `
            -SignProvider "SignToolCertStore" `
            -ExpectedCertSha1 $certAThumb `
            -TsaUrls $testTsas
    }

    # 6e: extra unlisted file in publish/ rejected by 1:1 inventory check
    $extraFileDir = Join-Path $scratch "neg-extra-file"
    Copy-Item -LiteralPath $synthArtifactDir -Destination $extraFileDir -Recurse -Force
    Set-Content -LiteralPath (Join-Path $extraFileDir "publish\unlisted.dll") -Value "extra" -Encoding ascii
    Assert-Throws -Label "Test 6e: extra unlisted file in publish" -MustContain "unexpected file not listed" -Script {
        & $packageScript `
            -Rid "win-x64" `
            -OutputRoot (Join-Path $scratch "pkg-neg-extra-file") `
            -DeploymentMode "Full" `
            -ExistingAppArtifactRoot $extraFileDir `
            -ExpectedGitSha $testGitSha `
            -SkipToolRestore `
            -SkipInstallerRestore `
            -RequireSigned `
            -SignProvider "SignToolCertStore" `
            -ExpectedCertSha1 $certAThumb `
            -TsaUrls $testTsas
    }

    # 6f: pre-signed first-party binary fails 5-first-party-binary unsigned pre-check
    $presignedDir = Join-Path $scratch "neg-presigned-fp"
    Copy-Item -LiteralPath $synthArtifactDir -Destination $presignedDir -Recurse -Force
    Copy-Item -LiteralPath $mandatoryCertBDll -Destination (Join-Path $presignedDir "publish\Syrtis.App.dll") -Force
    Write-SyntheticEvidenceJson `
        -ArtifactDir $presignedDir `
        -ProductName $contract.ProductName `
        -SemanticVersion $contract.SemanticVersion `
        -Rid "win-x64" `
        -DeploymentMode "Full" `
        -GitSha $testGitSha
    Assert-Throws -Label "Test 6f: pre-signed first-party binary rejected" -MustContain "must be unsigned before Layer 1a signing" -Script {
        & $packageScript `
            -Rid "win-x64" `
            -OutputRoot (Join-Path $scratch "pkg-neg-presigned-fp") `
            -DeploymentMode "Full" `
            -ExistingAppArtifactRoot $presignedDir `
            -ExpectedGitSha $testGitSha `
            -SkipToolRestore `
            -SkipInstallerRestore `
            -RequireSigned `
            -SignProvider "SignToolCertStore" `
            -ExpectedCertSha1 $certAThumb `
            -TsaUrls $testTsas
    }
    # 6g: -ExpectedGitSha without -ExistingAppArtifactRoot fails closed
    Assert-Throws -Label "Test 6g: ExpectedGitSha without ExistingAppArtifactRoot" -MustContain "only valid together with -ExistingAppArtifactRoot" -Script {
        & $packageScript `
            -Rid "win-x64" `
            -OutputRoot (Join-Path $scratch "pkg-neg-gitsha-no-existing") `
            -DeploymentMode "Full" `
            -ExpectedGitSha $testGitSha `
            -SkipToolRestore `
            -SkipInstallerRestore
    }
    Write-Output "PASS Test 6: evidence.json rid/PE-arch swap, ExpectedGitSha, inventory, and 5-binary unsigned pre-check"

    # -------------------------------------------------------------------------
    # Test 7: Option A1 safeguards (7a-7g)
    # -------------------------------------------------------------------------
    # 7a: Assert-ValidSignStoreType & Assert-ValidSignCardNumber
    foreach ($goodStore in @("ABC", "CLOUD_HSM", "MY_SIGN_STORE_01", ("A" + ("B" * 31)))) {
        $checked = Assert-ValidSignStoreType -StoreType $goodStore
        if ($checked -cne $goodStore) {
            throw "Test 7a: Assert-ValidSignStoreType altered valid value '$goodStore' -> '$checked'."
        }
    }
    foreach ($badStore in @(
        "",
        "   ",
        "AB",
        ("A" + ("B" * 32)),
        "lowercase",
        "MixedCase",
        "1DIGITSTART",
        "_UNDERSCORE",
        "HAS-DASH",
        "HAS SPACE",
        "BAD&CHAR",
        "STORE;CALC"
    )) {
        $st = $badStore
        Assert-Throws -Label "Test 7a: Assert-ValidSignStoreType rejects '$st'" -Script {
            Assert-ValidSignStoreType -StoreType $st
        }
    }
    if ((Assert-ValidSignCardNumber -CardNumber "1234567890123456") -cne "1234567890123456") {
        throw "Test 7a: Assert-ValidSignCardNumber failed on valid 16-digit card number."
    }
    foreach ($badCard in @("", "123456789012345", "12345678901234567", "123456789012345a", " 1234567890123456", "1234-5678-9012-3456")) {
        $c = $badCard
        Assert-Throws -Label "Test 7a: Assert-ValidSignCardNumber rejects '$c'" -Script {
            Assert-ValidSignCardNumber -CardNumber $c
        }
    }

    # 7b: Get-ValidatedTsaUrls anti-SSRF & mandatory -TsaUrls
    $okSingle = Get-ValidatedTsaUrls -TsaUrls "http://tsa.example.com"
    if ($okSingle.Count -ne 1 -or $okSingle[0] -cne "http://tsa.example.com") {
        throw "Test 7b: Get-ValidatedTsaUrls failed on valid single URL."
    }
    $okFour = Get-ValidatedTsaUrls -TsaUrls @(
        "http://tsa1.example.com:80",
        "https://tsa2.example.org:443/rfc3161",
        "http://a.b.example.net/ts/v1,https://tsa4.example.com"
    )
    if ($okFour.Count -ne 4) {
        throw "Test 7b: Get-ValidatedTsaUrls expected 4 validated URLs, got $($okFour.Count)."
    }

    $badTsaCases = @(
        @{ Input = @("http://127.0.0.1"); Label = "IPv4 loopback" },
        @{ Input = @("http://169.254.169.254/latest/meta-data"); Label = "cloud metadata IPv4" },
        @{ Input = @("http://2130706433"); Label = "decimal IPv4" },
        @{ Input = @("http://0x7f000001"); Label = "hex IPv4" },
        @{ Input = @("http://0177.0.0.1"); Label = "octal IPv4" },
        @{ Input = @("http://[::1]"); Label = "IPv6 loopback" },
        @{ Input = @("http://localhost"); Label = "bare localhost" },
        @{ Input = @("http://tsa.local"); Label = ".local domain" },
        @{ Input = @("http://tsa.localhost"); Label = ".localhost domain" },
        @{ Input = @("http://tsa.internal"); Label = ".internal domain" },
        @{ Input = @("http://metadata.google.internal"); Label = "metadata.google.internal" },
        @{ Input = @("http://tsa.home.arpa"); Label = ".home.arpa domain" },
        @{ Input = @("http://tsa.lan"); Label = ".lan domain" },
        @{ Input = @("http://tsa.corp"); Label = ".corp domain" },
        @{ Input = @("http://tsa.localdomain"); Label = ".localdomain domain" },
        @{ Input = @("http://u@tsa.example.com"); Label = "userinfo @" },
        @{ Input = @("http://tsa.example.com?a=1"); Label = "query string" },
        @{ Input = @("http://tsa.example.com#frag"); Label = "fragment" },
        @{ Input = @("file:///C:/Windows/win.ini"); Label = "file scheme" },
        @{ Input = @("ftp://tsa.example.com"); Label = "ftp scheme" },
        @{ Input = @("http://tsa.example.com:8080"); Label = "non-80/443 port :8080" },
        @{ Input = @("http://t1.example.com,http://t2.example.com,http://t3.example.com,http://t4.example.com,http://t5.example.com"); Label = "more than 4 URLs" },
        @{ Input = @(" http://tsa.example.com"); Label = "leading whitespace" },
        @{ Input = @("http://tsa.example.com "); Label = "trailing whitespace" },
        @{ Input = @("http://tsa1.example.com, http://tsa2.example.com"); Label = "embedded space" },
        @{ Input = @("http://tsa.example.com,"); Label = "trailing comma empty entry" },
        @{ Input = @("http://tsa1.example.com,,http://tsa2.example.com"); Label = "consecutive comma empty entry" },
        @{ Input = @(""); Label = "empty string" }
    )
    foreach ($tc in $badTsaCases) {
        $inUrls = $tc.Input
        Assert-Throws -Label ("Test 7b: Get-ValidatedTsaUrls rejects " + $tc.Label) -Script {
            Get-ValidatedTsaUrls -TsaUrls $inUrls
        }
    }
    Assert-Throws -Label "Test 7b: package-velopack -RequireSigned rejects omitted -TsaUrls" -MustContain "TSA URL" -Script {
        & $packageScript `
            -Rid "win-x64" `
            -OutputRoot (Join-Path $scratch "pkg-neg-no-tsa") `
            -DeploymentMode "Full" `
            -ExistingAppArtifactRoot $synthArtifactParent `
            -ExpectedGitSha $testGitSha `
            -SkipToolRestore `
            -SkipInstallerRestore `
            -RequireSigned `
            -SignProvider "SignToolCertStore" `
            -ExpectedCertSha1 $certAThumb
    }

    # 7c: Protect-SanitizedErrorMessage redacts two distinct equal-length secrets
    $eqSecret1 = "AlphaSecretToken1234"
    $eqSecret2 = "BravoSecretToken5678"
    if ($eqSecret1.Length -ne $eqSecret2.Length) {
        throw "Test 7c setup error: equal-length secrets differ in length."
    }
    $rawErrText = "signing failed: first=$eqSecret1 second=$eqSecret2 done"
    $sanitizedExtra = Protect-SanitizedErrorMessage -Message $rawErrText -ExtraSecrets @($eqSecret1, $eqSecret2)
    if ($sanitizedExtra -cne "signing failed: first=[REDACTED] second=[REDACTED] done") {
        throw "Test 7c: Protect-SanitizedErrorMessage failed to redact both equal-length secrets: '$sanitizedExtra'"
    }
    $sanitizedAlias = Remove-SecretFromText -Message $rawErrText -ExtraSecrets @($eqSecret1, $eqSecret2)
    if ($sanitizedAlias -cne $sanitizedExtra) {
        throw "Test 7c: Remove-SecretFromText diverged from Protect-SanitizedErrorMessage."
    }

    $prevStorePass = [System.Environment]::GetEnvironmentVariable("WIN_SIGN_STOREPASS")
    $prevTotp = [System.Environment]::GetEnvironmentVariable("WIN_SIGN_TOTP_SECRET")
    try {
        [System.Environment]::SetEnvironmentVariable("WIN_SIGN_STOREPASS", $eqSecret1)
        [System.Environment]::SetEnvironmentVariable("WIN_SIGN_TOTP_SECRET", $eqSecret2)
        $sanitizedEnv = Protect-SanitizedErrorMessage -Message $rawErrText
        if ($sanitizedEnv -cne "signing failed: first=[REDACTED] second=[REDACTED] done") {
            throw "Test 7c: env-backed equal-length secrets were not both redacted: '$sanitizedEnv'"
        }
    }
    finally {
        [System.Environment]::SetEnvironmentVariable("WIN_SIGN_STOREPASS", $prevStorePass)
        [System.Environment]::SetEnvironmentVariable("WIN_SIGN_TOTP_SECRET", $prevTotp)
    }

    # 7d: Format-WorkflowMaskLine & Write-WorkflowMask percent/CR/LF encoding
    $maskInput = "p%w`r`n100%"
    $expectedMaskLine = "::add-mask::p%25w%0D%0A100%25"
    $actualMaskLine = Format-WorkflowMaskLine -Value $maskInput
    if ($actualMaskLine -cne $expectedMaskLine) {
        throw "Test 7d: Format-WorkflowMaskLine mismatch: expected '$expectedMaskLine', got '$actualMaskLine'."
    }
    if ((Format-WorkflowMaskLine -Value "") -cne "") {
        throw "Test 7d: Format-WorkflowMaskLine must return empty string for empty input."
    }
    $origOut = [Console]::Out
    $sw = [System.IO.StringWriter]::new()
    try {
        [Console]::SetOut($sw)
        Write-WorkflowMask -Value $maskInput
        Write-WorkflowMask -Value ""
    }
    finally {
        [Console]::SetOut($origOut)
    }
    $capturedMaskOut = $sw.ToString().TrimEnd("`r", "`n")
    $sw.Dispose()
    if ($capturedMaskOut -cne $expectedMaskLine) {
        throw "Test 7d: Write-WorkflowMask stdout mismatch: expected '$expectedMaskLine', got '$capturedMaskOut'."
    }

    # 7e: Set-OwnerOnlyDirectoryAcl (icacls) + New-JsignArgFile + Remove-JsignArgFile fail-closed cleanup
    $aclCacheDir = Join-Path $scratch "jsign-acl-cache"
    Set-OwnerOnlyDirectoryAcl -Path $aclCacheDir

    $acl = Get-Acl -LiteralPath $aclCacheDir
    if (-not $acl.AreAccessRulesProtected) {
        throw "Test 7e: Set-OwnerOnlyDirectoryAcl did not disable ACL inheritance."
    }
    $currIdentity = [System.Security.Principal.WindowsIdentity]::GetCurrent()
    try {
        $currentSid = $currIdentity.User.Value
    }
    finally {
        $currIdentity.Dispose()
    }
    $allowedSids = @($currentSid, "S-1-5-18")
    $seenSids = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    foreach ($rule in $acl.Access) {
        $ruleSid = $rule.IdentityReference.Translate([System.Security.Principal.SecurityIdentifier]).Value
        if ($ruleSid -notin $allowedSids) {
            throw "Test 7e: Unexpected non-owner SID in ACL for '$aclCacheDir': $ruleSid"
        }
        if ($rule.AccessControlType -ne [System.Security.AccessControl.AccessControlType]::Allow) {
            throw "Test 7e: Unexpected Deny rule in owner-only ACL for '$aclCacheDir'."
        }
        $hasFull = (($rule.FileSystemRights -band [System.Security.AccessControl.FileSystemRights]::FullControl) `
            -eq [System.Security.AccessControl.FileSystemRights]::FullControl) -or `
            (([int]$rule.FileSystemRights -band 0x10000000) -ne 0)
        if (-not $hasFull) {
            throw "Test 7e: SID '$ruleSid' does not have FullControl on '$aclCacheDir'."
        }
        [void]$seenSids.Add($ruleSid)
    }
    foreach ($reqSid in $allowedSids) {
        if (-not $seenSids.Contains($reqSid)) {
            throw "Test 7e: Required SID '$reqSid' missing from owner-only ACL on '$aclCacheDir'."
        }
    }

    if ((Format-JavaArgFileToken -Token 'C:\a\b"c') -cne '"C:\\a\\b\"c"') {
        throw "Test 7e: Format-JavaArgFileToken escaping mismatch."
    }
    Assert-Throws -Label "Test 7e: Format-JavaArgFileToken rejects LF" -Script {
        Format-JavaArgFileToken -Token "line1`nline2"
    }

    $fakeJar = Join-Path $scratch "fake-jsign.jar"
    $fakeTarget = Join-Path $scratch "fake-target.dll"
    Set-Content -LiteralPath $fakeJar -Value "jar" -Encoding ascii
    Set-Content -LiteralPath $fakeTarget -Value "pe" -Encoding ascii
    $syntheticCard = "1234567890123456"
    $argFilePath = New-JsignArgFile `
        -JsignJar $fakeJar `
        -JsignCacheDir $aclCacheDir `
        -SignStoreType "CLOUD_HSM_TEST" `
        -ExpectedCertSha1 $certAThumb `
        -TsaUrls @("http://tsa1.example.com", "https://tsa2.example.org/rfc3161") `
        -FilePaths @($fakeTarget) `
        -CardNumber $syntheticCard `
        -Replace

    if (-not (Test-Path -LiteralPath $argFilePath -PathType Leaf)) {
        throw "Test 7e: New-JsignArgFile did not create argfile."
    }
    $argFileBytes = [System.IO.File]::ReadAllBytes($argFilePath)
    if ($argFileBytes.Length -ge 3 -and $argFileBytes[0] -eq 0xEF -and $argFileBytes[1] -eq 0xBB -and $argFileBytes[2] -eq 0xBF) {
        throw "Test 7e: Java argfile must be UTF-8 without BOM."
    }
    $argLines = @(Get-Content -LiteralPath $argFilePath)
    $expectedArgLines = @(
        '"-jar"',
        (Format-JavaArgFileToken -Token $fakeJar),
        '"--storetype"',
        '"CLOUD_HSM_TEST"',
        '"--storepass"',
        '"env:WIN_SIGN_STOREPASS"',
        '"--alias"',
        ('"{0}"' -f $certAThumb),
        '"--alg"',
        '"SHA-256"',
        '"--tsmode"',
        '"RFC3161"',
        '"--tsaurl"',
        '"http://tsa1.example.com,https://tsa2.example.org/rfc3161"',
        '"--tsretrywait"',
        '"1"',
        '"--keystore"',
        ('"{0}"' -f $syntheticCard),
        '"--replace"',
        (Format-JavaArgFileToken -Token $fakeTarget)
    )
    if ($argLines.Count -ne $expectedArgLines.Count) {
        throw "Test 7e: argfile token count mismatch: expected $($expectedArgLines.Count), got $($argLines.Count)."
    }
    for ($i = 0; $i -lt $expectedArgLines.Count; $i++) {
        if ($argLines[$i] -cne $expectedArgLines[$i]) {
            throw "Test 7e: argfile line $i mismatch: expected $($expectedArgLines[$i]), got $($argLines[$i])."
        }
    }
    $simulatedJavaArgv = @("-Djsign.cachedir=$aclCacheDir", "@$argFilePath") -join " "
    if ($simulatedJavaArgv.Contains($syntheticCard)) {
        throw "Test 7e: card number leaked into java argv."
    }

    # Fail-closed cleanup check: locking the argfile must make Remove-JsignArgFile throw
    $lockStream = [System.IO.File]::Open(
        $argFilePath,
        [System.IO.FileMode]::Open,
        [System.IO.FileAccess]::Read,
        [System.IO.FileShare]::None
    )
    try {
        Assert-Throws -Label "Test 7e: Remove-JsignArgFile fails closed when argfile is locked" -MustContain "Fail-closed cleanup error" -Script {
            Remove-JsignArgFile -ArgFilePath $argFilePath
        }
    }
    finally {
        $lockStream.Dispose()
    }
    Remove-JsignArgFile -ArgFilePath $argFilePath
    if (Test-Path -LiteralPath $argFilePath) {
        throw "Test 7e: Remove-JsignArgFile did not remove unlocked argfile."
    }

    # Unsigned files: --lazy so that a retry resumes, and never --replace. (The exact list
    # above proves the reverse for -Replace.)
    $lazyArgFilePath = New-JsignArgFile `
        -JsignJar $fakeJar `
        -JsignCacheDir $aclCacheDir `
        -SignStoreType "CLOUD_HSM_TEST" `
        -ExpectedCertSha1 $certAThumb `
        -TsaUrls @("http://tsa1.example.com") `
        -FilePaths @($fakeTarget) `
        -CardNumber $syntheticCard
    $lazyArgLines = @(Get-Content -LiteralPath $lazyArgFilePath)
    Remove-JsignArgFile -ArgFilePath $lazyArgFilePath
    if ($lazyArgLines -cnotcontains '"--lazy"' -or $lazyArgLines -ccontains '"--replace"') {
        throw "Test 7e: argfile for unsigned files must contain --lazy and must not contain --replace."
    }

    Assert-Throws -Label "Test 7e: New-JsignArgFile rejects a missing card" -MustContain "WIN_SIGN_CARD is required" -Script {
        New-JsignArgFile `
            -JsignJar $fakeJar `
            -JsignCacheDir $aclCacheDir `
            -SignStoreType "CLOUD_HSM_TEST" `
            -ExpectedCertSha1 $certAThumb `
            -TsaUrls @("http://tsa1.example.com") `
            -FilePaths @($fakeTarget) `
            -CardNumber ""
    }

    # 7f: Assert-VelopackReleaseSignatures rejects mandatory binary placed outside lib/app/
    $badNupkgReleases = Join-Path $scratch "neg-nupkg-bad-install-path"
    Copy-Item -LiteralPath $releasesDir -Destination $badNupkgReleases -Recurse -Force
    $badNupkgName = "Nyanako.Syrtis-{0}-win-x64-full.nupkg" -f $contract.SemanticVersion
    $badNupkgPath = Join-Path $badNupkgReleases $badNupkgName
    $badZip = [System.IO.Compression.ZipFile]::Open($badNupkgPath, [System.IO.Compression.ZipArchiveMode]::Update)
    try {
        $origEntry = $badZip.GetEntry("lib/app/Syrtis.App.exe")
        if ($null -eq $origEntry) {
            throw "Test 7f setup error: lib/app/Syrtis.App.exe not found in nupkg."
        }
        $ms = [System.IO.MemoryStream]::new()
        $origStream = $origEntry.Open()
        try {
            $origStream.CopyTo($ms)
        }
        finally {
            $origStream.Dispose()
        }
        $origEntry.Delete()

        $movedEntry = $badZip.CreateEntry("other/Syrtis.App.exe")
        $destStream = $movedEntry.Open()
        try {
            $ms.Position = 0
            $ms.CopyTo($destStream)
        }
        finally {
            $destStream.Dispose()
            $ms.Dispose()
        }
    }
    finally {
        $badZip.Dispose()
    }

    Assert-Throws -Label "Test 7f: nupkg rejects Syrtis.App.exe moved outside lib/app/" -MustContain "lib/app/Syrtis.App.exe" -Script {
        Assert-VelopackReleaseSignatures `
            -ReleasesRoot $badNupkgReleases `
            -Rid "win-x64" `
            -DeploymentMode "Full" `
            -ExpectedCertSha1 $certAThumb `
            -ExpectedInnerSetupSha256 $expectedInnerSha
    }

    # 7g: Invoke-NativeProcessCaptured [System.TimeoutException] + timeout retry/TSA failover
    $pwshExe = (Get-Process -Id $PID).Path
    $timeoutSw = [System.Diagnostics.Stopwatch]::StartNew()
    $timeoutEx = $null
    try {
        [void](Invoke-NativeProcessCaptured `
            -FileName $pwshExe `
            -Arguments @("-NoProfile", "-NonInteractive", "-Command", "Start-Sleep -Seconds 10") `
            -TimeoutSeconds 1)
    }
    catch [System.TimeoutException] {
        $timeoutEx = $_.Exception
    }
    $timeoutSw.Stop()
    if ($null -eq $timeoutEx) {
        throw "Test 7g: Invoke-NativeProcessCaptured did not throw [System.TimeoutException] on timeout."
    }
    if ($timeoutEx.Message -notlike "*timed out after 1s*") {
        throw ("Test 7g: unexpected timeout message: {0}" -f $timeoutEx.Message)
    }
    if ($timeoutSw.Elapsed.TotalSeconds -ge 6.0) {
        throw ("Test 7g: Invoke-NativeProcessCaptured timeout took too long ({0:N2}s); process tree may not have been killed." -f $timeoutSw.Elapsed.TotalSeconds)
    }

    # Verify Invoke-JsignCloudBatch and Invoke-SignToolCertStoreBatch catch [System.TimeoutException]
    # and advance through retries / fallback TSA URLs without leaking secrets or leaving @argfiles behind.
    $origInvokeNative = (Get-Item -LiteralPath "Function:\Invoke-NativeProcessCaptured").ScriptBlock
    $prevJsignPass = [System.Environment]::GetEnvironmentVariable("WIN_SIGN_STOREPASS")
    $prevJsignCard = [System.Environment]::GetEnvironmentVariable("WIN_SIGN_CARD")
    $prevPathEnv = [System.Environment]::GetEnvironmentVariable("PATH")
    $syntheticJsignSecret = "SyntheticJsignTimeoutSecret9876"
    $exampleTsas = @("http://tsa1.example.com", "https://tsa2.example.org/rfc3161")

    try {
        if ($null -eq (Get-Command "java" -ErrorAction SilentlyContinue)) {
            $fakeJavaBin = Join-Path $scratch "fake-java-bin"
            New-Item -ItemType Directory -Path $fakeJavaBin -Force | Out-Null
            Set-Content -LiteralPath (Join-Path $fakeJavaBin "java.cmd") -Value "@echo off" -Encoding ascii
            [System.Environment]::SetEnvironmentVariable("PATH", ("{0};{1}" -f $fakeJavaBin, $prevPathEnv))
        }

        [System.Environment]::SetEnvironmentVariable("WIN_SIGN_STOREPASS", $syntheticJsignSecret)
        [System.Environment]::SetEnvironmentVariable("WIN_SIGN_CARD", $syntheticCard)

        $script:timeoutDoubleState = @{
            OrigInvokeNative = $origInvokeNative
            CallCount = 0
            ObservedTimeouts = [System.Collections.Generic.List[int]]::new()
            FailUntilCall = 0
            TimeoutMessage = ""
            ObservedTsas = [System.Collections.Generic.List[string]]::new()
        }

        Set-Item -LiteralPath "Function:\Invoke-NativeProcessCaptured" -Value {
            param(
                [Parameter(Mandatory = $true)][string]$FileName,
                [Parameter(Mandatory = $true)][string[]]$Arguments,
                [Parameter(Mandatory = $false)][string]$WorkingDirectory = "",
                [Parameter(Mandatory = $false)][string[]]$ScrubEnvPrefixes = @(),
                [Parameter(Mandatory = $false)][int]$TimeoutSeconds = 300
            )

            if ([System.IO.Path]::GetFileName($FileName) -ieq "icacls.exe") {
                return (& $script:timeoutDoubleState.OrigInvokeNative @PSBoundParameters)
            }

            $script:timeoutDoubleState.CallCount++
            [void]$script:timeoutDoubleState.ObservedTimeouts.Add($TimeoutSeconds)
            $trIdx = [Array]::IndexOf($Arguments, "/tr")
            if ($trIdx -ge 0 -and ($trIdx + 1) -lt $Arguments.Count) {
                [void]$script:timeoutDoubleState.ObservedTsas.Add($Arguments[$trIdx + 1])
            }
            if ($script:timeoutDoubleState.CallCount -le $script:timeoutDoubleState.FailUntilCall) {
                throw [System.TimeoutException]::new($script:timeoutDoubleState.TimeoutMessage)
            }
            return [pscustomobject]@{
                ExitCode = 0
                StdOut = "ok"
                StdErr = ""
            }
        }

        # (i) JsignCloud: timeout on attempt 1 retries and succeeds on attempt 2, cleaning up @argfile
        $script:timeoutDoubleState.CallCount = 0
        $script:timeoutDoubleState.FailUntilCall = 1
        $script:timeoutDoubleState.TimeoutMessage = "Process timed out after 300s: java"
        $script:timeoutDoubleState.ObservedTsas.Clear()
        Invoke-JsignCloudBatch `
            -FilePaths @($fakeTarget) `
            -SignStoreType "CLOUD_HSM_TEST" `
            -ExpectedCertSha1 $certAThumb `
            -JsignJar $fakeJar `
            -JsignCacheDir $aclCacheDir `
            -TsaUrls $exampleTsas `
            -MaxAttempts 2
        if ($script:timeoutDoubleState.CallCount -ne 2) {
            throw ("Test 7g: Invoke-JsignCloudBatch expected 2 calls on timeout retry recovery, got {0}." -f $script:timeoutDoubleState.CallCount)
        }
        $leftoverArgFiles = @(Get-ChildItem -LiteralPath $aclCacheDir -Filter "jsign-args-*.argfile" -File -Force -ErrorAction SilentlyContinue)
        if ($leftoverArgFiles.Count -ne 0) {
            throw ("Test 7g: Invoke-JsignCloudBatch left {0} @argfile(s) after timeout retry recovery." -f $leftoverArgFiles.Count)
        }

        # (i-b) JsignCloud: the java timeout grows with the batch (16 files is a real Layer 1a batch)
        $script:timeoutDoubleState.CallCount = 0
        $script:timeoutDoubleState.FailUntilCall = 0
        $script:timeoutDoubleState.ObservedTimeouts.Clear()
        foreach ($batchSize in @(1, 16)) {
            Invoke-JsignCloudBatch `
                -FilePaths @(@($fakeTarget) * $batchSize) `
                -SignStoreType "CLOUD_HSM_TEST" `
                -ExpectedCertSha1 $certAThumb `
                -JsignJar $fakeJar `
                -JsignCacheDir $aclCacheDir `
                -TsaUrls $exampleTsas `
                -MaxAttempts 1
        }
        if (($script:timeoutDoubleState.ObservedTimeouts -join ",") -cne "390,1740") {
            throw ("Test 7g: expected java timeouts 390,1740 for 1 and 16 files, got {0}." -f `
                ($script:timeoutDoubleState.ObservedTimeouts -join ","))
        }

        # (i-c) JsignCloud: a missing card fails before java starts
        $script:timeoutDoubleState.CallCount = 0
        [System.Environment]::SetEnvironmentVariable("WIN_SIGN_CARD", $null)
        Assert-Throws -Label "Test 7g: Invoke-JsignCloudBatch rejects a missing card" -MustContain "WIN_SIGN_CARD is required" -Script {
            Invoke-JsignCloudBatch `
                -FilePaths @($fakeTarget) `
                -SignStoreType "CLOUD_HSM_TEST" `
                -ExpectedCertSha1 $certAThumb `
                -JsignJar $fakeJar `
                -JsignCacheDir $aclCacheDir `
                -TsaUrls $exampleTsas `
                -MaxAttempts 1
        }
        [System.Environment]::SetEnvironmentVariable("WIN_SIGN_CARD", $syntheticCard)
        if ($script:timeoutDoubleState.CallCount -ne 0) {
            throw ("Test 7g: java was started {0} time(s) without a card." -f $script:timeoutDoubleState.CallCount)
        }

        # (ii) JsignCloud: all attempts timing out fails closed, sanitizes secret, and cleans up @argfile
        $script:timeoutDoubleState.CallCount = 0
        $script:timeoutDoubleState.FailUntilCall = 2
        $script:timeoutDoubleState.TimeoutMessage = ("Process timed out after 300s: java secret={0}" -f $syntheticJsignSecret)
        $script:timeoutDoubleState.ObservedTsas.Clear()
        $jsignFailMsg = ""
        try {
            Invoke-JsignCloudBatch `
                -FilePaths @($fakeTarget) `
                -SignStoreType "CLOUD_HSM_TEST" `
                -ExpectedCertSha1 $certAThumb `
                -JsignJar $fakeJar `
                -JsignCacheDir $aclCacheDir `
                -TsaUrls $exampleTsas `
                -MaxAttempts 2
        }
        catch {
            $jsignFailMsg = [string]$_.Exception.Message
        }
        if ([string]::IsNullOrWhiteSpace($jsignFailMsg)) {
            throw "Test 7g: Invoke-JsignCloudBatch should have failed closed when all attempts timed out."
        }
        if ($jsignFailMsg -notlike "*JsignCloud signing failed after 2 attempts*" -or $jsignFailMsg -notlike "*timed out*") {
            throw ("Test 7g: unexpected JsignCloud timeout failure message: {0}" -f $jsignFailMsg)
        }
        if ($jsignFailMsg.Contains($syntheticJsignSecret)) {
            throw "Test 7g: Invoke-JsignCloudBatch timeout error message leaked WIN_SIGN_STOREPASS."
        }
        if ($script:timeoutDoubleState.CallCount -ne 2) {
            throw ("Test 7g: Invoke-JsignCloudBatch expected 2 calls on all-timeout failure, got {0}." -f $script:timeoutDoubleState.CallCount)
        }
        $leftoverArgFiles = @(Get-ChildItem -LiteralPath $aclCacheDir -Filter "jsign-args-*.argfile" -File -Force -ErrorAction SilentlyContinue)
        if ($leftoverArgFiles.Count -ne 0) {
            throw ("Test 7g: Invoke-JsignCloudBatch left {0} @argfile(s) after all-timeout failure." -f $leftoverArgFiles.Count)
        }

        # (iii) SignToolCertStore: timeouts advance to fallback TSA and next retry attempt before succeeding
        $script:timeoutDoubleState.CallCount = 0
        $script:timeoutDoubleState.FailUntilCall = 2
        $script:timeoutDoubleState.TimeoutMessage = "Process timed out after 300s: signtool"
        $script:timeoutDoubleState.ObservedTsas.Clear()
        Invoke-SignToolCertStoreBatch `
            -FilePaths @($fakeTarget) `
            -ExpectedCertSha1 $certAThumb `
            -TsaUrls $exampleTsas `
            -MaxAttempts 2
        if ($script:timeoutDoubleState.CallCount -ne 3) {
            throw ("Test 7g: Invoke-SignToolCertStoreBatch expected 3 calls (TSA1->TSA2 timeout, attempt 2 TSA1 ok), got {0}." -f $script:timeoutDoubleState.CallCount)
        }
        $expectedTsaSeq = @("http://tsa1.example.com", "https://tsa2.example.org/rfc3161", "http://tsa1.example.com")
        if ($script:timeoutDoubleState.ObservedTsas.Count -ne $expectedTsaSeq.Count) {
            throw ("Test 7g: SignToolCertStore TSA call count mismatch: expected {0}, got {1}." -f $expectedTsaSeq.Count, $script:timeoutDoubleState.ObservedTsas.Count)
        }
        for ($tIdx = 0; $tIdx -lt $expectedTsaSeq.Count; $tIdx++) {
            if ($script:timeoutDoubleState.ObservedTsas[$tIdx] -cne $expectedTsaSeq[$tIdx]) {
                throw ("Test 7g: SignToolCertStore TSA call {0} mismatch: expected '{1}', got '{2}'." -f `
                    $tIdx, $expectedTsaSeq[$tIdx], $script:timeoutDoubleState.ObservedTsas[$tIdx])
            }
        }

        # (iv) SignToolCertStore: all TSAs timing out across all attempts fails closed
        $script:timeoutDoubleState.CallCount = 0
        $script:timeoutDoubleState.FailUntilCall = 2
        $script:timeoutDoubleState.TimeoutMessage = "Process timed out after 300s: signtool"
        $script:timeoutDoubleState.ObservedTsas.Clear()
        Assert-Throws -Label "Test 7g: SignToolCertStore fails closed when all TSAs time out" -MustContain "timed out" -Script {
            Invoke-SignToolCertStoreBatch `
                -FilePaths @($fakeTarget) `
                -ExpectedCertSha1 $certAThumb `
                -TsaUrls $exampleTsas `
                -MaxAttempts 1
        }
        if ($script:timeoutDoubleState.ObservedTsas.Count -ne 2 -or
            $script:timeoutDoubleState.ObservedTsas[0] -cne "http://tsa1.example.com" -or
            $script:timeoutDoubleState.ObservedTsas[1] -cne "https://tsa2.example.org/rfc3161") {
            throw "Test 7g: SignToolCertStore did not try all fallback TSA URLs before failing closed on timeout."
        }
    }
    finally {
        Set-Item -LiteralPath "Function:\Invoke-NativeProcessCaptured" -Value $origInvokeNative
        [System.Environment]::SetEnvironmentVariable("WIN_SIGN_STOREPASS", $prevJsignPass)
        [System.Environment]::SetEnvironmentVariable("WIN_SIGN_CARD", $prevJsignCard)
        [System.Environment]::SetEnvironmentVariable("PATH", $prevPathEnv)
        Remove-Variable -Name "timeoutDoubleState" -Scope Script -ErrorAction SilentlyContinue
    }

    Write-Output "PASS Test 7: Option A1 safeguards (7a storetype/card, 7b anti-SSRF TSAs, 7c equal-length redaction, 7d workflow mask, 7e icacls+argfile+cleanup, 7f lib/app path guard, 7g timeout retry/TSA failover)"
    Write-Output "PASS ALL Authenticode signing and verification self-tests (Tests 1-7)"
    exit 0
}
finally {
    foreach ($rp in $reparseCleanups) {
        if (Test-Path -LiteralPath $rp) {
            try {
                $it = Get-Item -LiteralPath $rp -Force
                if ($it.PSIsContainer) {
                    [System.IO.Directory]::Delete($rp)
                }
                else {
                    [System.IO.File]::Delete($rp)
                }
            }
            catch {
                # Best-effort cleanup before recursive temp removal
            }
        }
    }
    foreach ($tp in $createdThumbprints) {
        Remove-CertByThumbprintFromStore `
            -Thumbprint $tp `
            -StoreName ([System.Security.Cryptography.X509Certificates.StoreName]::My) `
            -StoreLocation ([System.Security.Cryptography.X509Certificates.StoreLocation]::CurrentUser)
        Remove-CertByThumbprintFromStore `
            -Thumbprint $tp `
            -StoreName ([System.Security.Cryptography.X509Certificates.StoreName]::Root) `
            -StoreLocation ([System.Security.Cryptography.X509Certificates.StoreLocation]::LocalMachine)
    }
    if (Test-Path -LiteralPath $scratch) {
        Remove-Item -LiteralPath $scratch -Recurse -Force -ErrorAction SilentlyContinue
    }
}
