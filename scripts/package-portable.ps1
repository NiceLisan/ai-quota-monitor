param(
    [string]$Version = "",
    [string]$OutDir = "dist-artifacts"
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

if ([string]::IsNullOrWhiteSpace($Version)) {
    $pkg = Get-Content (Join-Path $repoRoot "package.json") -Raw -Encoding UTF8 | ConvertFrom-Json
    $Version = $pkg.version
}

$exePath = Join-Path $repoRoot "target\release\ai-quota-monitor.exe"
if (-not (Test-Path -LiteralPath $exePath)) {
    throw "Release binary not found: $exePath"
}

$artifactsDir = Join-Path $repoRoot $OutDir
$stagingDir = Join-Path $repoRoot "portable-staging\AIQuotaMonitor"

if (Test-Path -LiteralPath $stagingDir) {
    Remove-Item -LiteralPath (Split-Path -Parent $stagingDir) -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $stagingDir | Out-Null
New-Item -ItemType Directory -Force -Path $artifactsDir | Out-Null

# Copy executable, portable marker, docs & README
Copy-Item -LiteralPath $exePath -Destination (Join-Path $stagingDir "AIQuotaMonitor.exe") -Force
Set-Content -LiteralPath (Join-Path $stagingDir "portable.flag") -Value "portable=true" -Encoding UTF8
Copy-Item -LiteralPath (Join-Path $repoRoot "README.md") -Destination (Join-Path $stagingDir "README.md") -Force
Copy-Item -LiteralPath (Join-Path $repoRoot "docs\05-user-manual.md") -Destination (Join-Path $stagingDir "USER-MANUAL.md") -Force

$portableZip = Join-Path $artifactsDir "AIQuotaMonitor_${Version}_x64-portable.zip"
if (Test-Path -LiteralPath $portableZip) {
    Remove-Item -LiteralPath $portableZip -Force
}
Compress-Archive -Path (Join-Path $stagingDir "*") -DestinationPath $portableZip -CompressionLevel Optimal

# Collect NSIS / MSI bundles if present
$bundleRoot = Join-Path $repoRoot "target\release\bundle"
if (Test-Path -LiteralPath $bundleRoot) {
    Get-ChildItem -LiteralPath $bundleRoot -Recurse -File -Include "*.exe","*.msi" |
        Where-Object { $_.FullName -match '\\(nsis|msi)\\' } |
        ForEach-Object {
            $destName = $_.Name -replace '\s+', ''
            Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $artifactsDir $destName) -Force
        }
}

# Generate SHA256SUMS.txt
$hashLines = Get-ChildItem -LiteralPath $artifactsDir -File |
    Where-Object { $_.Name -ne "SHA256SUMS.txt" } |
    Sort-Object Name |
    ForEach-Object {
        $hash = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        "$hash  $($_.Name)"
    }
$shaFile = Join-Path $artifactsDir "SHA256SUMS.txt"
[System.IO.File]::WriteAllLines($shaFile, $hashLines, (New-Object System.Text.UTF8Encoding($false)))

Write-Output "=== Packaged artifacts in $artifactsDir ==="
Get-ChildItem -LiteralPath $artifactsDir -File | Select-Object Name, @{N="SizeMB";E={[math]::Round($_.Length/1MB,2)}} | Format-Table -AutoSize
