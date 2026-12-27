$ErrorActionPreference = 'Stop'

$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$previewConfig = Join-Path $repo 'src\tauri.preview.conf.json'
$previewTargetDir = Join-Path $repo 'target\preview'
$previousTauriConfig = $env:TAURI_CONFIG
$previousTargetDir = $env:CARGO_TARGET_DIR
$previousBuildTarget = $env:CARGO_BUILD_TARGET
$previousOffline = $env:CARGO_NET_OFFLINE
$previousOptLevel = $env:CARGO_PROFILE_DEV_OPT_LEVEL
$previousDebug = $env:CARGO_PROFILE_DEV_DEBUG
$previousStrip = $env:CARGO_PROFILE_DEV_STRIP

function Invoke-BuildStep {
    param([string]$Program, [string[]]$Arguments)

    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Program $($Arguments -join ' ') exited with code $LASTEXITCODE."
    }
}

Push-Location $repo
try {
    $buildHost = rustc -vV | Select-String -SimpleMatch 'host: x86_64-pc-windows-msvc'
    if ($LASTEXITCODE -ne 0 -or -not $buildHost) {
        throw 'The preview installer requires the Windows x64 MSVC Rust toolchain.'
    }

    # Keep optimized preview artifacts isolated from target\debug so local
    # cargo check/clippy/test incremental caches stay intact.
    $env:CARGO_TARGET_DIR = $previewTargetDir
    $env:CARGO_BUILD_TARGET = $null
    if ([string]::IsNullOrEmpty($previousOffline)) {
        $env:CARGO_NET_OFFLINE = if ($env:CI -eq 'true') { 'false' } else { 'true' }
    }
    $env:CARGO_PROFILE_DEV_OPT_LEVEL = '2'
    $env:CARGO_PROFILE_DEV_DEBUG = 'none'
    $env:CARGO_PROFILE_DEV_STRIP = 'debuginfo'

    Invoke-BuildStep 'npm.cmd' @('run', 'build:ui', '--', '--production')
    $env:TAURI_CONFIG = $null
    Invoke-BuildStep 'cargo' @('build', '--locked', '-p', 'listrun', '--features', 'listrun/desktop-preview')
    (Get-Item -LiteralPath 'src\static').LastWriteTime = Get-Date
    $env:TAURI_CONFIG = Get-Content -LiteralPath $previewConfig -Raw
    Invoke-BuildStep 'cargo' @('build', '--locked', '-p', 'seelen-ui', '-p', 'sluhk', '--features', 'seelen-ui/desktop-preview')
    $tauriCli = Join-Path $repo 'node_modules\.bin\tauri.cmd'
    Push-Location (Join-Path $repo 'src')
    try {
        Invoke-BuildStep $tauriCli @(
            'bundle', '--debug', '--ci', '--no-sign',
            '--no-binary-patching', '--bundles', 'nsis', '--config', $previewConfig,
            '--features', 'desktop-preview'
        )
    }
    finally {
        Pop-Location
    }

    $version = (Get-Content -LiteralPath 'package.json' -Raw | ConvertFrom-Json).version
    $installerName = "MacDock-Win_${version}_x64-setup.exe"
    $installer = Get-Item -LiteralPath (Join-Path $previewTargetDir "debug\bundle\nsis\$installerName")
    $hash = (Get-FileHash -LiteralPath $installer.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    Set-Content -LiteralPath ($installer.FullName + '.sha256') -Value "$hash  $($installer.Name)" -Encoding ascii

    $standardBundleDir = Join-Path $repo 'target\debug\bundle\nsis'
    New-Item -ItemType Directory -Force -Path $standardBundleDir | Out-Null
    $standardInstaller = Join-Path $standardBundleDir $installerName
    Copy-Item -LiteralPath $installer.FullName -Destination $standardInstaller -Force
    Copy-Item -LiteralPath ($installer.FullName + '.sha256') -Destination ($standardInstaller + '.sha256') -Force

    Write-Host "Preview installer: $standardInstaller"
    Write-Host "Preview build output: $($installer.FullName)"
    Write-Host "SHA-256: $hash"
}
finally {
    $env:TAURI_CONFIG = $previousTauriConfig
    $env:CARGO_TARGET_DIR = $previousTargetDir
    $env:CARGO_BUILD_TARGET = $previousBuildTarget
    $env:CARGO_NET_OFFLINE = $previousOffline
    $env:CARGO_PROFILE_DEV_OPT_LEVEL = $previousOptLevel
    $env:CARGO_PROFILE_DEV_DEBUG = $previousDebug
    $env:CARGO_PROFILE_DEV_STRIP = $previousStrip
    Pop-Location
}
