#Requires -Version 7.0
# Inert PE/CLR metadata helpers for hashing and extracting embedded installer
# payloads via System.Reflection.Metadata.PEReader (never loads CLR assemblies).
# Dot-source this file; do not execute it directly.

Add-Type -AssemblyName System.Reflection.Metadata

function Resolve-EmbeddedResourceSpan {
    param(
        [Parameter(Mandatory = $true)][System.IO.FileStream]$Stream,
        [Parameter(Mandatory = $true)][string]$PePath,
        [Parameter(Mandatory = $true)][string]$ResourceName
    )

    $peReader = $null
    try {
        $peReader = [System.Reflection.PortableExecutable.PEReader]::new(
            $Stream,
            [System.Reflection.PortableExecutable.PEStreamOptions]::LeaveOpen
        )

        if (-not $peReader.HasMetadata) {
            throw "PE file carries no CLR metadata: $PePath"
        }

        $corHeader = $peReader.PEHeaders.CorHeader
        if ($null -eq $corHeader) {
            throw "PE file carries no COR20 header: $PePath"
        }

        $resDir = $corHeader.ResourcesDirectory
        if ($resDir.RelativeVirtualAddress -le 0 -or $resDir.Size -le 0) {
            throw "PE file does not contain embedded payload resource '$ResourceName' (empty CLR resources directory): $PePath"
        }

        [int]$dirFileOffset = 0
        if (-not $peReader.PEHeaders.TryGetDirectoryOffset($resDir, [ref]$dirFileOffset) -or $dirFileOffset -lt 0) {
            throw "Could not resolve CLR resources directory file offset in '$PePath'."
        }

        [int64]$dirOffset64 = [int64]$dirFileOffset
        [int64]$dirSize64 = [int64]$resDir.Size
        if ($dirOffset64 + $dirSize64 -gt $Stream.Length) {
            throw "CLR resources directory extends past end of PE file '$PePath'."
        }

        $mdReader = [System.Reflection.Metadata.PEReaderExtensions]::GetMetadataReader($peReader)
        [int64]$matchedOffset = -1
        $matchCount = 0

        foreach ($handle in $mdReader.ManifestResources) {
            $res = $mdReader.GetManifestResource($handle)
            $name = $mdReader.GetString($res.Name)
            if ([string]::Equals($name, $ResourceName, [System.StringComparison]::Ordinal)) {
                if (-not $res.Implementation.IsNil) {
                    throw "Manifest resource '$ResourceName' in '$PePath' is external rather than embedded."
                }
                $matchedOffset = [int64]$res.Offset
                $matchCount++
            }
        }

        if ($matchCount -eq 0) {
            throw "PE file does not contain embedded payload resource '$ResourceName': $PePath"
        }
        if ($matchCount -gt 1) {
            throw "Manifest resource '$ResourceName' appears $matchCount times in '$PePath'; expected exactly 1."
        }
        if ($matchedOffset -lt 0 -or ($matchedOffset + [int64]4) -gt $dirSize64) {
            throw "Manifest resource '$ResourceName' offset ($matchedOffset) is out of bounds in '$PePath'."
        }

        $headerFileOffset = $dirOffset64 + $matchedOffset
        if ($headerFileOffset + [int64]4 -gt $Stream.Length) {
            throw "Manifest resource '$ResourceName' length prefix extends past EOF in '$PePath'."
        }

        [void]$Stream.Seek($headerFileOffset, [System.IO.SeekOrigin]::Begin)
        $lenBuf = [byte[]]::new(4)
        $readTotal = 0
        while ($readTotal -lt 4) {
            $n = $Stream.Read($lenBuf, $readTotal, 4 - $readTotal)
            if ($n -le 0) {
                throw "Unexpected EOF reading resource length prefix for '$ResourceName' in '$PePath'."
            }
            $readTotal += $n
        }
        if (-not [System.BitConverter]::IsLittleEndian) {
            [Array]::Reverse($lenBuf)
        }

        [int64]$payloadLength = [int64][System.BitConverter]::ToInt32($lenBuf, 0)
        if ($payloadLength -le 0) {
            throw "Embedded resource '$ResourceName' in '$PePath' has invalid length ($payloadLength)."
        }
        if (($matchedOffset + [int64]4 + $payloadLength) -gt $dirSize64) {
            throw "Embedded resource '$ResourceName' in '$PePath' exceeds CLR resources directory bounds."
        }

        [int64]$dataFileOffset = $headerFileOffset + [int64]4
        if (($dataFileOffset + $payloadLength) -gt $Stream.Length) {
            throw "Embedded resource '$ResourceName' in '$PePath' extends past EOF."
        }

        return [pscustomobject]@{
            PePath = $PePath
            ResourceName = $ResourceName
            DirectoryFileOffset = $dirOffset64
            DirectorySize = $dirSize64
            ResourceRelativeOffset = $matchedOffset
            DataFileOffset = $dataFileOffset
            Length = $payloadLength
        }
    }
    finally {
        if ($null -ne $peReader) {
            $peReader.Dispose()
        }
    }
}

function Assert-RegularPeInputFile {
    param([Parameter(Mandatory = $true)][string]$PePath)

    if ([string]::IsNullOrWhiteSpace($PePath)) {
        throw "PE path cannot be empty."
    }
    if (-not (Test-Path -LiteralPath $PePath -PathType Leaf)) {
        throw "PE file is missing: $PePath"
    }

    $item = Get-Item -LiteralPath $PePath -Force
    if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "Refusing to read PE metadata through a reparse point: $PePath"
    }

    return $item.FullName
}

function Get-EmbeddedResourceBytesInfo {
    param(
        [Parameter(Mandatory = $true)][string]$PePath,
        [Parameter(Mandatory = $false)][string]$ResourceName = "Syrtis.Installer.payload.setup.exe"
    )

    $resolvedPe = Assert-RegularPeInputFile -PePath $PePath
    $fs = $null
    try {
        $fs = [System.IO.File]::Open(
            $resolvedPe,
            [System.IO.FileMode]::Open,
            [System.IO.FileAccess]::Read,
            [System.IO.FileShare]::Read
        )
        return Resolve-EmbeddedResourceSpan -Stream $fs -PePath $resolvedPe -ResourceName $ResourceName
    }
    finally {
        if ($null -ne $fs) {
            $fs.Dispose()
        }
    }
}

function Get-EmbeddedPayloadSha256 {
    param(
        [Parameter(Mandatory = $true)][string]$PePath,
        [Parameter(Mandatory = $false)][string]$ResourceName = "Syrtis.Installer.payload.setup.exe"
    )

    $resolvedPe = Assert-RegularPeInputFile -PePath $PePath
    $fs = $null
    $hasher = $null
    try {
        $fs = [System.IO.File]::Open(
            $resolvedPe,
            [System.IO.FileMode]::Open,
            [System.IO.FileAccess]::Read,
            [System.IO.FileShare]::Read
        )
        $span = Resolve-EmbeddedResourceSpan -Stream $fs -PePath $resolvedPe -ResourceName $ResourceName
        [void]$fs.Seek($span.DataFileOffset, [System.IO.SeekOrigin]::Begin)

        $hasher = [System.Security.Cryptography.IncrementalHash]::CreateHash(
            [System.Security.Cryptography.HashAlgorithmName]::SHA256
        )
        $buffer = [byte[]]::new(1048576)
        [int64]$remaining = $span.Length
        while ($remaining -gt 0) {
            [int]$toRead = if ($remaining -lt $buffer.Length) { [int]$remaining } else { $buffer.Length }
            $n = $fs.Read($buffer, 0, $toRead)
            if ($n -le 0) {
                throw "Unexpected EOF while hashing embedded resource '$ResourceName' in '$resolvedPe'."
            }
            $hasher.AppendData($buffer, 0, $n)
            $remaining -= $n
        }

        $digest = $hasher.GetHashAndReset()
        return ([System.BitConverter]::ToString($digest).Replace("-", "").ToUpperInvariant())
    }
    finally {
        if ($null -ne $hasher) {
            $hasher.Dispose()
        }
        if ($null -ne $fs) {
            $fs.Dispose()
        }
    }
}

function Export-EmbeddedPayloadResource {
    param(
        [Parameter(Mandatory = $true)][string]$PePath,
        [Parameter(Mandatory = $true)][string]$DestinationPath,
        [Parameter(Mandatory = $false)][string]$ResourceName = "Syrtis.Installer.payload.setup.exe",
        [Parameter(Mandatory = $false)][switch]$Force
    )

    $resolvedPe = Assert-RegularPeInputFile -PePath $PePath
    if ([string]::IsNullOrWhiteSpace($DestinationPath)) {
        throw "DestinationPath cannot be empty."
    }

    $destFull = [System.IO.Path]::GetFullPath($DestinationPath)
    if ((Test-Path -LiteralPath $destFull) -and -not $Force) {
        throw "Destination file already exists: $destFull"
    }

    $destDir = Split-Path -Parent $destFull
    if (-not [string]::IsNullOrWhiteSpace($destDir) -and -not (Test-Path -LiteralPath $destDir -PathType Container)) {
        New-Item -ItemType Directory -Path $destDir -Force | Out-Null
    }

    $tempPath = "{0}.tmp.{1}" -f $destFull, [guid]::NewGuid().ToString("n")
    $fs = $null
    $outStream = $null
    $hasher = $null
    try {
        $fs = [System.IO.File]::Open(
            $resolvedPe,
            [System.IO.FileMode]::Open,
            [System.IO.FileAccess]::Read,
            [System.IO.FileShare]::Read
        )
        $span = Resolve-EmbeddedResourceSpan -Stream $fs -PePath $resolvedPe -ResourceName $ResourceName
        [void]$fs.Seek($span.DataFileOffset, [System.IO.SeekOrigin]::Begin)

        $outStream = [System.IO.File]::Open(
            $tempPath,
            [System.IO.FileMode]::CreateNew,
            [System.IO.FileAccess]::Write,
            [System.IO.FileShare]::None
        )
        $hasher = [System.Security.Cryptography.IncrementalHash]::CreateHash(
            [System.Security.Cryptography.HashAlgorithmName]::SHA256
        )

        $buffer = [byte[]]::new(1048576)
        [int64]$remaining = $span.Length
        while ($remaining -gt 0) {
            [int]$toRead = if ($remaining -lt $buffer.Length) { [int]$remaining } else { $buffer.Length }
            $n = $fs.Read($buffer, 0, $toRead)
            if ($n -le 0) {
                throw "Unexpected EOF while exporting embedded resource '$ResourceName' from '$resolvedPe'."
            }
            $outStream.Write($buffer, 0, $n)
            $hasher.AppendData($buffer, 0, $n)
            $remaining -= $n
        }

        $outStream.Flush()
        $outStream.Dispose()
        $outStream = $null

        $digest = $hasher.GetHashAndReset()
        $sha256Upper = [System.BitConverter]::ToString($digest).Replace("-", "").ToUpperInvariant()

        [System.IO.File]::Move($tempPath, $destFull, [bool]$Force)
        $tempPath = $null

        return [pscustomobject]@{
            DestinationPath = $destFull
            Bytes = $span.Length
            Sha256 = $sha256Upper
        }
    }
    catch {
        if ($null -ne $outStream) {
            $outStream.Dispose()
            $outStream = $null
        }
        if (-not [string]::IsNullOrWhiteSpace($tempPath) -and (Test-Path -LiteralPath $tempPath)) {
            Remove-Item -LiteralPath $tempPath -Force -ErrorAction SilentlyContinue
        }
        throw
    }
    finally {
        if ($null -ne $hasher) {
            $hasher.Dispose()
        }
        if ($null -ne $outStream) {
            $outStream.Dispose()
        }
        if ($null -ne $fs) {
            $fs.Dispose()
        }
    }
}
