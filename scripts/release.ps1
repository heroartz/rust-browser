<#
.SYNOPSIS
    Synchronizes version across Cargo.toml and installer/velo.iss, verifies CHANGELOG.md,
    blocks accidental local profile/DB leaks, runs formatting/clippy/tests, commits,
    creates tag vX.Y.Z, and pushes main + tag to GitHub to trigger the automated Release workflow.

.EXAMPLE
    .\scripts\release.ps1 -Version 2.5.0
#>
param(
    [Parameter(Mandatory = $true)]
    [ValidatePattern('^\d+\.\d+\.\d+$')]
    [string]$Version,

    [switch]$SkipTests
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot

try {
    $tag = "v$Version"
    Write-Host "Preparing Velo release $tag..." -ForegroundColor Cyan

    # 1. Hygiene gate: fail if any local SQLite DB, WebView2 profile, or session artifact exists in repo.
    $forbidden = Get-ChildItem -Path $repoRoot -Recurse -Force -ErrorAction SilentlyContinue | Where-Object {
        $_.FullName -notmatch '\\(\.git|target|dist)\\' -and (
            $_.Name -match '\.(db|db-wal|db-shm|dat|log)$' -or
            $_.Name -in @('WebView2', 'EBWebView', 'VeloData', 'Velo-Dev', 'portable.flag')
        )
    }
    if ($forbidden) {
        $list = ($forbidden | ForEach-Object { $_.FullName }) -join "`n  "
        throw "Refusing to release: local profile/database artifacts detected in repository:`n  $list"
    }

    # 2. Verify CHANGELOG.md contains an explicit section for this version.
    $changelogPath = Join-Path $repoRoot "CHANGELOG.md"
    if (-not (Test-Path $changelogPath)) {
        throw "CHANGELOG.md not found at $changelogPath"
    }
    $escaped = [regex]::Escape($Version)
    $hasSection = Select-String -Path $changelogPath -Pattern "^##\s+\[$escaped\]" -Quiet
    if (-not $hasSection) {
        throw "CHANGELOG.md does not contain a '## [$Version]' heading. Add release notes before running this script."
    }

    # 3. Ensure tag does not already exist locally.
    $existingTag = git tag -l $tag
    if ($existingTag) {
        throw "Git tag '$tag' already exists locally."
    }

    # 4. Sync version in root Cargo.toml ([workspace.package]).
    $cargoPath = Join-Path $repoRoot "Cargo.toml"
    $cargoRaw = Get-Content -Raw -Path $cargoPath
    $updatedCargo = [regex]::Replace(
        $cargoRaw,
        '(\[workspace\.package\][\s\S]*?version\s*=\s*")([^"]+)(")',
        { param($m) $m.Groups[1].Value + $Version + $m.Groups[3].Value },
        1
    )
    if ($updatedCargo -ne $cargoRaw) {
        [System.IO.File]::WriteAllText($cargoPath, $updatedCargo, [System.Text.UTF8Encoding]::new($false))
        Write-Host "Updated Cargo.toml workspace version to $Version"
    }

    # 5. Sync default fallback version in installer/velo.iss.
    $issPath = Join-Path $repoRoot "installer\velo.iss"
    if (Test-Path $issPath) {
        $issRaw = Get-Content -Raw -Path $issPath
        $updatedIss = [regex]::Replace(
            $issRaw,
            '(#define\s+AppVersion\s+")([^"]+)(")',
            { param($m) $m.Groups[1].Value + $Version + $m.Groups[3].Value },
            1
        )
        if ($updatedIss -ne $issRaw) {
            [System.IO.File]::WriteAllText($issPath, $updatedIss, [System.Text.UTF8Encoding]::new($false))
            Write-Host "Updated installer/velo.iss AppVersion to $Version"
        }
    }

    # 6. Verify formatting, clippy lints, and unit tests before tagging.
    if (-not $SkipTests) {
        Write-Host "Running cargo fmt --all -- --check..." -ForegroundColor Cyan
        cargo fmt --all -- --check
        if ($LASTEXITCODE -ne 0) {
            throw "cargo fmt check failed with exit code $LASTEXITCODE"
        }

        Write-Host "Running cargo clippy --workspace --all-targets -- -D warnings..." -ForegroundColor Cyan
        cargo clippy --workspace --all-targets -- -D warnings
        if ($LASTEXITCODE -ne 0) {
            throw "cargo clippy failed with exit code $LASTEXITCODE"
        }

        Write-Host "Running cargo test --workspace..." -ForegroundColor Cyan
        cargo test --workspace
        if ($LASTEXITCODE -ne 0) {
            throw "cargo test failed with exit code $LASTEXITCODE"
        }
    }

    cargo build --release
    if ($LASTEXITCODE) { throw "Release build failed" }
    & "$PSScriptRoot/package.ps1" -Version $Version

    # 7. Commit any pending release/version changes, tag, and push main + tag.
    git add -A
    $status = git status --porcelain
    if ($status) {
        git commit -m "chore(release): prepare $tag"
        if ($LASTEXITCODE -ne 0) {
            throw "git commit failed."
        }
    }

    git tag -a $tag -m "Release $tag"
    if ($LASTEXITCODE -ne 0) {
        throw "git tag failed."
    }

    Write-Host "Pushing main and tag $tag to origin..." -ForegroundColor Cyan
    git push origin main
    if ($LASTEXITCODE -ne 0) {
        throw "git push origin main failed."
    }

    git push origin $tag
    if ($LASTEXITCODE -ne 0) {
        throw "git push origin $tag failed."
    }

    Write-Host "Done! GitHub Actions Release workflow is now building and publishing $tag." -ForegroundColor Green
}
finally {
    Pop-Location
}
