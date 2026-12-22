param(
    [switch]$Install,
    [switch]$SkipBuild,
    [string]$Version = "0.3.0"
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$Root = Resolve-Path (Join-Path $ScriptDir "..")
$DistDir = Join-Path $Root "dist"
$PkgName = "InstantScan-windows-x64"
$PkgDir = Join-Path $DistDir $PkgName
$ZipPath = Join-Path $DistDir "InstantScan-v$Version-windows-x64.zip"

$DesktopReleaseDir = Join-Path $Root "desktop\src-tauri\target\release"
$DesktopExe = Join-Path $DesktopReleaseDir "instant-scan-desktop.exe"
$WebViewDll = Join-Path $DesktopReleaseDir "WebView2Loader.dll"
$CliExe = Join-Path $Root "target\release\instant-scan.exe"
$ProbeExe = Join-Path $Root "target\release\v600-probe.exe"
$IconPath = Join-Path $Root "desktop\src-tauri\icons\icon.ico"

if (-not $SkipBuild) {
    Write-Host "==> Building release CLI binaries..."
    Push-Location $Root
    try {
        cargo build --release --bin instant-scan --bin v600-probe
        if ($LASTEXITCODE -ne 0) { throw "CLI release build failed ($LASTEXITCODE)" }
    } finally {
        Pop-Location
    }

    Write-Host "==> Building release desktop app..."
    Push-Location (Join-Path $Root "desktop\src-tauri")
    try {
        cargo build --release
        if ($LASTEXITCODE -ne 0) { throw "Desktop release build failed ($LASTEXITCODE)" }
    } finally {
        Pop-Location
    }
}

foreach ($req in @($DesktopExe, $WebViewDll, $CliExe, $ProbeExe)) {
    if (-not (Test-Path $req)) {
        throw "Required build artifact missing: $req"
    }
}

Write-Host "==> Staging portable bundle at $PkgDir..."
if (Test-Path $PkgDir) { Remove-Item -Recurse -Force $PkgDir }
New-Item -ItemType Directory -Force -Path $PkgDir | Out-Null

Copy-Item $DesktopExe (Join-Path $PkgDir "Instant Scan.exe")
Copy-Item $WebViewDll (Join-Path $PkgDir "WebView2Loader.dll")
Copy-Item $CliExe (Join-Path $PkgDir "instant-scan.exe")
Copy-Item $ProbeExe (Join-Path $PkgDir "v600-probe.exe")
if (Test-Path $IconPath) {
    Copy-Item $IconPath (Join-Path $PkgDir "icon.ico")
}
Copy-Item (Join-Path $Root "README.md") (Join-Path $PkgDir "README.md")

Write-Host "==> Creating release archive $ZipPath..."
if (Test-Path $ZipPath) { Remove-Item -Force $ZipPath }
Compress-Archive -Path (Join-Path $PkgDir "*") -DestinationPath $ZipPath -CompressionLevel Optimal
Write-Host "==> Built: $ZipPath"

if ($Install) {
    $InstallDir = Join-Path $env:LOCALAPPDATA "InstantScan"
    Write-Host "==> Installing to $InstallDir..."
    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    Copy-Item -Force (Join-Path $PkgDir "*") $InstallDir

    $TargetExe = Join-Path $InstallDir "Instant Scan.exe"
    $TargetIcon = Join-Path $InstallDir "icon.ico"
    $Wsh = New-Object -ComObject WScript.Shell

    $StartMenuDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
    $DesktopDir = [Environment]::GetFolderPath("Desktop")
    foreach ($lnkPath in @(
        (Join-Path $StartMenuDir "Instant Scan.lnk"),
        (Join-Path $DesktopDir "Instant Scan.lnk")
    )) {
        $sc = $Wsh.CreateShortcut($lnkPath)
        $sc.TargetPath = $TargetExe
        $sc.WorkingDirectory = $InstallDir
        $sc.Description = "Instant Scan — Polaroid & Instax Flatbed Scanner"
        if (Test-Path $TargetIcon) {
            $sc.IconLocation = "$TargetIcon,0"
        }
        $sc.Save()
        Write-Host "==> Created shortcut: $lnkPath"
    }
    Write-Host "==> Installed: $TargetExe"
}
