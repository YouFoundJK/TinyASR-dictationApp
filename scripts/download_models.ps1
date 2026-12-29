param(
    [string[]]$Packs = @("en-ru-uk"),
    [switch]$WithLid,
    [string]$ModelsDir = (Join-Path (Split-Path -Parent $PSScriptRoot) "models")
)

$ErrorActionPreference = "Stop"

$BaseUrl = "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models"

if (-not (Test-Path $ModelsDir)) {
    New-Item -ItemType Directory -Path $ModelsDir -Force | Out-Null
}

function Decompress-GzipFile {
    param(
        [string]$SourcePath,
        [string]$DestinationPath
    )
    $tmpDest = "$DestinationPath.tmp"
    $inStream = [System.IO.File]::OpenRead($SourcePath)
    try {
        $gzStream = New-Object System.IO.Compression.GZipStream($inStream, [System.IO.Compression.CompressionMode]::Decompress)
        try {
            $outStream = [System.IO.File]::Create($tmpDest)
            try {
                $gzStream.CopyTo($outStream)
            } finally {
                $outStream.Dispose()
            }
        } finally {
            $gzStream.Dispose()
        }
    } finally {
        $inStream.Dispose()
    }
    Move-Item -Path $tmpDest -Destination $DestinationPath -Force
}

function Download-And-Unzip {
    param(
        [string]$Remote,
        [string]$Local
    )
    $destPath = Join-Path $ModelsDir $Local
    if ((Test-Path $destPath) -and ((Get-Item $destPath).Length -gt 0)) {
        $mb = [Math]::Round((Get-Item $destPath).Length / 1MB, 2)
        Write-Host "[SKIP] $Local already exists ($mb MiB)"
        return
    }

    $url = "$BaseUrl/$Remote"
    $gzPath = Join-Path $ModelsDir "$Remote.download"

    Write-Host "[GET]   $Remote ..."
    $ProgressPreference = 'SilentlyContinue'
    Invoke-WebRequest -Uri $url -OutFile $gzPath -UseBasicParsing
    $ProgressPreference = 'Continue'

    Write-Host "[UNZIP] $Remote -> $Local ..."
    Decompress-GzipFile -SourcePath $gzPath -DestinationPath $destPath
    Remove-Item -Path $gzPath -Force -ErrorAction SilentlyContinue

    $mb = [Math]::Round((Get-Item $destPath).Length / 1MB, 2)
    Write-Host "[DONE]  $Local ($mb MiB)"
}

Write-Host "Downloading TinyASR models to: $ModelsDir"

# Always fetch Silero VAD (required for speech segmentation)
Download-And-Unzip -Remote "silero_vad.onnx.gz" -Local "silero_vad.onnx"

# Normalize comma-separated pack arguments (e.g. -Packs "en-ru-uk,fr-de")
$normalizedPacks = @()
foreach ($entry in $Packs) {
    foreach ($part in ($entry -split ',')) {
        $p = $part.Trim()
        if ($p.EndsWith(".tzf.gz")) { $p = $p.Substring(0, $p.Length - 7) }
        elseif ($p.EndsWith(".tzf")) { $p = $p.Substring(0, $p.Length - 4) }
        if ($p) { $normalizedPacks += $p }
    }
}
$normalizedPacks = $normalizedPacks | Select-Object -Unique

foreach ($pack in $normalizedPacks) {
    Download-And-Unzip -Remote "$pack.tzf.gz" -Local "$pack.tzf"
}

# Automatically include tinylid.bin when downloading multiple packs or when -WithLid is specified
if ($WithLid -or $normalizedPacks.Count -gt 1) {
    Download-And-Unzip -Remote "tinylid.bin.gz" -Local "tinylid.bin"
}

Write-Host ""
Write-Host "Models ready in $ModelsDir"
Get-ChildItem $ModelsDir | Select-Object Name, @{Name="SizeMiB"; Expression={[Math]::Round($_.Length / 1MB, 2)}} | Format-Table -AutoSize
Write-Host "Tip: To add more languages later, re-run with e.g.:"
Write-Host "  .\scripts\download_models.ps1 -Packs en-ru-uk,fr-de,ja -WithLid"
