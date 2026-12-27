<#
.SYNOPSIS
    Builds Velo (if needed) and runs the native Rust benchmark harness (`tools/velo-bench`),
    generating real Windows measurements, 12 Dark/Light SVG + @2x PNG charts, and syncing README.md.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts/benchmark.ps1 -Runs 5
    powershell -ExecutionPolicy Bypass -File scripts/benchmark.ps1 -Runs 3 -SimulateLowSpec -SyncReadme
#>
param(
    [int]$Runs = 3,
    [int]$IdleSecs = 20,
    [int]$S4Secs = 185,
    [switch]$SimulateLowSpec,
    [switch]$IncludeLiveWeb,
    [switch]$SyncReadme,
    [switch]$RenderOnly,
    [switch]$SkipBuild,
    [string]$Browsers = "velo,webview2,edge,chrome,brave,zen"
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot

try {
    $veloExe = Join-Path $repoRoot "target\release\velo.exe"
    $benchExe = Join-Path $repoRoot "target\release\velo-bench.exe"

    if (-not $SkipBuild) {
        if (-not $RenderOnly -and -not (Test-Path $veloExe)) {
            Write-Host "Building Velo release binary (velo-ui)..." -ForegroundColor Cyan
            cargo build --release -p velo-ui
            if ($LASTEXITCODE -ne 0) { throw "Failed to build velo-ui release binary." }
        }
        Write-Host "Building native benchmark harness (velo-bench)..." -ForegroundColor Cyan
        cargo build --release -p velo-bench
        if ($LASTEXITCODE -ne 0) { throw "Failed to build velo-bench." }
    }

    if (-not (Test-Path $benchExe)) {
        throw "velo-bench.exe not found at $benchExe. Run without -SkipBuild."
    }

    # On local x86_64-pc-windows-gnu toolchains, stage WebView2Loader.dll beside velo.exe if present.
    $targetLoader = Join-Path $repoRoot "target\release\WebView2Loader.dll"
    if ((Test-Path $veloExe) -and -not (Test-Path $targetLoader)) {
        $foundDll = Get-ChildItem (Join-Path $repoRoot "target\release\build") -Recurse -Filter "WebView2Loader.dll" -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match 'x64' } | Select-Object -First 1
        if ($foundDll) {
            Copy-Item $foundDll.FullName $targetLoader -Force
        }
    }

    $benchArgs = @(
        "--repo-root", $repoRoot,
        "--runs", "$Runs",
        "--idle-secs", "$IdleSecs",
        "--s4-secs", "$S4Secs",
        "--browsers", $Browsers
    )
    if (Test-Path $veloExe) {
        $benchArgs += @("--velo-bin", $veloExe)
    }
    if ($SimulateLowSpec) { $benchArgs += "--simulate-low-spec" }
    if ($IncludeLiveWeb)  { $benchArgs += "--include-live-web" }
    if ($SyncReadme)      { $benchArgs += "--sync-readme" }
    if ($RenderOnly)      { $benchArgs += "--render-only" }

    Write-Host "Running velo-bench $($benchArgs -join ' ')..." -ForegroundColor Cyan
    & $benchExe @benchArgs
    if ($LASTEXITCODE -ne 0) {
        throw "velo-bench exited with code $LASTEXITCODE"
    }

    Write-Host "Benchmark complete! Artifacts written under benchmarks/ and benchmarks/charts/." -ForegroundColor Green
}
finally {
    Pop-Location
}
