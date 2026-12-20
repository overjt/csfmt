# Installer for csfmt — native pure-Rust C# formatter, linter, and LSP server.
#
# Usage:
#   irm https://raw.githubusercontent.com/overjt/csfmt/main/scripts/install.ps1 | iex
#
# Environment variables:
#   CSFMT_VERSION      Release tag to install (default: latest, e.g. v0.1.0)
#   CSFMT_INSTALL_DIR  Destination directory (default: %LOCALAPPDATA%\csfmt\bin)

param(
    [string]$Version = $env:CSFMT_VERSION,
    [string]$InstallDir = $env:CSFMT_INSTALL_DIR
)

$ErrorActionPreference = "Stop"

try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {
    # Ignore on modern .NET / PowerShell Core where TLS 1.2+ is the default.
}

if ([string]::IsNullOrWhiteSpace($Version)) {
    $Version = "latest"
}

if ([string]::IsNullOrWhiteSpace($InstallDir)) {
    if ([string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
        throw "LOCALAPPDATA environment variable is not set. Specify CSFMT_INSTALL_DIR explicitly."
    }
    $InstallDir = Join-Path $env:LOCALAPPDATA "csfmt\bin"
}

$RepoUrl = "https://github.com/overjt/csfmt"
$Target = "x86_64-pc-windows-msvc"
$Archive = "csfmt-$Target.zip"

if ($Version -eq "latest") {
    $BaseUrl = "$RepoUrl/releases/latest/download"
} else {
    $Tag = if ($Version.StartsWith("v")) { $Version } else { "v$Version" }
    $BaseUrl = "$RepoUrl/releases/download/$Tag"
}

$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("csfmt-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TempDir -Force | Out-Null

try {
    $ArchivePath = Join-Path $TempDir $Archive
    $ChecksumsPath = Join-Path $TempDir "SHA256SUMS.txt"

    Write-Host "Downloading $Archive ($Version)..."
    Invoke-WebRequest -Uri "$BaseUrl/$Archive" -OutFile $ArchivePath -UseBasicParsing
    Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS.txt" -OutFile $ChecksumsPath -UseBasicParsing

    $ExpectedHash = $null
    foreach ($line in Get-Content -Path $ChecksumsPath) {
        if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
            $hash = $Matches[1].ToLowerInvariant()
            $file = $Matches[2].Trim()
            if ($file -eq $Archive) {
                $ExpectedHash = $hash
                break
            }
        }
    }

    if (-not $ExpectedHash) {
        throw "Could not find SHA256 entry for '$Archive' in SHA256SUMS.txt."
    }

    $ActualHash = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ActualHash -ne $ExpectedHash) {
        throw "SHA256 checksum mismatch for '$Archive' (expected $ExpectedHash, got $ActualHash)."
    }
    Write-Host "SHA256 checksum verified."

    $ExtractDir = Join-Path $TempDir "extract"
    Expand-Archive -Path $ArchivePath -DestinationPath $ExtractDir -Force

    $Binary = Get-ChildItem -Path $ExtractDir -Recurse -File -Filter "csfmt.exe" | Select-Object -First 1
    if (-not $Binary) {
        throw "csfmt.exe not found inside $Archive."
    }

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    $InstallPath = Join-Path $InstallDir "csfmt.exe"
    Copy-Item -Path $Binary.FullName -Destination $InstallPath -Force

    Write-Host "Installed csfmt to $InstallPath"

    $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $NormalizedInstallDir = $InstallDir.TrimEnd('\')
    $PathEntries = @()
    if (-not [string]::IsNullOrWhiteSpace($UserPath)) {
        $PathEntries = $UserPath -split ';' | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
    }

    $AlreadyInPath = $false
    foreach ($entry in $PathEntries) {
        if ($entry.TrimEnd('\').Equals($NormalizedInstallDir, [System.StringComparison]::OrdinalIgnoreCase)) {
            $AlreadyInPath = $true
            break
        }
    }

    if (-not $AlreadyInPath) {
        $NewUserPath = if ([string]::IsNullOrWhiteSpace($UserPath)) {
            $InstallDir
        } else {
            "$UserPath;$InstallDir"
        }
        [Environment]::SetEnvironmentVariable("Path", $NewUserPath, "User")
        Write-Host "Added $InstallDir to your user PATH. Restart your terminal to pick up the change."
    }

    if ($env:Path -notlike "*$NormalizedInstallDir*") {
        $env:Path = "$InstallDir;$env:Path"
    }

    & $InstallPath --version
} finally {
    if (Test-Path $TempDir) {
        Remove-Item -Path $TempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
