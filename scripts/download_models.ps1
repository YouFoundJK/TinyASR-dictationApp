param(
    [string]$ModelsDir = (Join-Path (Split-Path -Parent $PSScriptRoot) "models")
)

$ErrorActionPreference = "Stop"

$BaseUrl = "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models"
$Files = @(
    @{ Remote = "en-ru-uk.tzf.gz";     Local = "en-ru-uk.tzf" },
    @{ Remote = "hi-mr-ur.tzf.gz";     Local = "hi-mr-ur.tzf" },
    @{ Remote = "ta-te-kn-ml.tzf.gz";  Local = "ta-te-kn-ml.tzf" },
    @{ Remote = "silero_vad.onnx.gz";  Local = "silero_vad.onnx" },
    @{ Remote = "tinylid.bin.gz";      Local = "tinylid.bin" }
)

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

Write-Host "Downloading TinyASR models to: $ModelsDir"

foreach ($item in $Files) {
    $destPath = Join-Path $ModelsDir $item.Local
    if ((Test-Path $destPath) -and ((Get-Item $destPath).Length -gt 0)) {
        $mb = [Math]::Round((Get-Item $destPath).Length / 1MB, 2)
        Write-Host "[SKIP] $($item.Local) already exists ($mb MiB)"
        continue
    }

    $url = "$BaseUrl/$($item.Remote)"
    $gzPath = Join-Path $ModelsDir "$($item.Remote).download"

    Write-Host "[GET]  $($item.Remote) ..."
    $ProgressPreference = 'SilentlyContinue'
    Invoke-WebRequest -Uri $url -OutFile $gzPath -UseBasicParsing
    $ProgressPreference = 'Continue'

    Write-Host "[UNZIP] $($item.Remote) -> $($item.Local) ..."
    Decompress-GzipFile -SourcePath $gzPath -DestinationPath $destPath
    Remove-Item -Path $gzPath -Force -ErrorAction SilentlyContinue

    $mb = [Math]::Round((Get-Item $destPath).Length / 1MB, 2)
    Write-Host "[DONE] $($item.Local) ($mb MiB)"
}

Write-Host ""
Write-Host "All TinyASR model files are ready in $ModelsDir"
Get-ChildItem $ModelsDir | Select-Object Name, @{Name="SizeMiB"; Expression={[Math]::Round($_.Length / 1MB, 2)}} | Format-Table -AutoSize
