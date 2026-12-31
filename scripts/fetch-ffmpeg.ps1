$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
$ffDir = Join-Path $repoRoot "libs\ffmpeg"
$ffmpeg = Join-Path $ffDir "ffmpeg.exe"
$ffprobe = Join-Path $ffDir "ffprobe.exe"

if ((Test-Path $ffmpeg) -and (Test-Path $ffprobe)) {
    Write-Host "ffmpeg.exe and ffprobe.exe already exist in $ffDir"
    exit 0
}

New-Item -ItemType Directory -Force -Path $ffDir | Out-Null

$zip = Join-Path $ffDir "ffmpeg-essentials.zip"
$url = "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip"
Write-Host "Downloading FFmpeg essentials build (gyan.dev)..."
curl.exe -L --fail --silent --show-error -o $zip $url
if ($LASTEXITCODE -ne 0) { throw "Failed to download $url" }

$tmp = Join-Path $ffDir "_extract"
if (Test-Path $tmp) { Remove-Item -Recurse -Force $tmp }
New-Item -ItemType Directory -Force -Path $tmp | Out-Null

Write-Host "Extracting..."
Expand-Archive -Path $zip -DestinationPath $tmp -Force
if ($LASTEXITCODE -ne 0) { throw "Failed to extract $zip" }

$foundFfmpeg = Get-ChildItem $tmp -Recurse -Filter "ffmpeg.exe" | Select-Object -First 1
$foundFfprobe = Get-ChildItem $tmp -Recurse -Filter "ffprobe.exe" | Select-Object -First 1
if (-not $foundFfmpeg -or -not $foundFfprobe) {
    throw "ffmpeg.exe / ffprobe.exe not found in the downloaded archive"
}

Copy-Item $foundFfmpeg.FullName $ffmpeg -Force
Copy-Item $foundFfprobe.FullName $ffprobe -Force

Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
Remove-Item $zip -Force -ErrorAction SilentlyContinue

if (-not (Test-Path $ffmpeg) -or -not (Test-Path $ffprobe)) {
    throw "FFmpeg binaries not found after extraction!"
}
Write-Host "Done: $ffmpeg, $ffprobe"
