# Builds ALVRTuner.dll and installs it into the Beat Saber Plugins folder.
#
#   powershell -ExecutionPolicy Bypass -File build.ps1
#   powershell -ExecutionPolicy Bypass -File build.ps1 -BeatSaberDir "D:\Games\Beat Saber"
param(
    [string]$BeatSaberDir = $env:BEAT_SABER_DIR
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if (-not $BeatSaberDir) {
    $candidates = @(
        "C:\Program Files (x86)\Steam\steamapps\common\Beat Saber",
        "D:\SteamLibrary\steamapps\common\Beat Saber"
    )
    $BeatSaberDir = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
}

if (-not $BeatSaberDir -or -not (Test-Path $BeatSaberDir)) {
    throw "Beat Saber not found. Pass -BeatSaberDir or set BEAT_SABER_DIR."
}

if (-not (Test-Path (Join-Path $BeatSaberDir "Libs\IPA.Loader.dll"))) {
    throw "BSIPA is not installed in $BeatSaberDir (Libs\IPA.Loader.dll is missing)."
}

dotnet build -c Release "-p:BeatSaberDir=$BeatSaberDir"
if ($LASTEXITCODE -ne 0) { throw "dotnet build failed" }

$out = Join-Path $BeatSaberDir "Plugins\ALVRTuner"
New-Item -ItemType Directory -Force -Path $out | Out-Null
Copy-Item "bin\Release\netstandard2.1\ALVRTuner.dll" $out -Force
Copy-Item "manifest.json" $out -Force
Write-Host "Installed to $out"
