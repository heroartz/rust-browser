# Never package a profile or the build directory.
param([ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version='2.5.1',[switch]$RequireInstaller)
$ErrorActionPreference='Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $out = (New-Item -ItemType Directory -Force -Path "dist/v$Version").FullName
    $exe = (Resolve-Path 'target/release/velo.exe').Path
    $flag = (New-Item -ItemType File -Force -Path 'target/portable.flag').FullName
    $payload = @($exe,$flag)
    $loader = Get-ChildItem 'target/release/build/webview2-com-sys/*/out/x64/WebView2Loader.dll' |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if ($loader) {
        $staged = 'target/release/WebView2Loader.dll'
        if (!(Test-Path -LiteralPath $staged) -or
            (Get-FileHash -LiteralPath $staged).Hash -ne (Get-FileHash -LiteralPath $loader.FullName).Hash) {
            Copy-Item -LiteralPath $loader.FullName -Destination $staged -Force
        }
        $payload += $loader.FullName
    }
    $zip = Join-Path $out "Velo-$Version-windows-x64-portable.zip"
    Compress-Archive -LiteralPath $payload -DestinationPath $zip -Force
    $files = @($zip)
    $compiler = Get-Command ISCC.exe -ErrorAction SilentlyContinue
    $iscc = @($compiler.Source, 'C:\Program Files (x86)\Inno Setup 6\ISCC.exe',
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe", "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe") |
        Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1
    if ($iscc) {
        & $iscc "/DAppVersion=$Version" "/DBinaryPath=$exe" "/DOutputDirPath=$out" 'installer\velo.iss'
        if ($LASTEXITCODE) { throw 'ISCC failed' }
        $files += (Resolve-Path "$out/Velo-$Version-Setup.exe").Path
    } elseif ($RequireInstaller) { throw 'Inno Setup is missing' }
    $hashes = foreach ($file in $files) {
        $hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
        "$hash  $(Split-Path -Leaf $file)"
    }
    $hashes | Set-Content -LiteralPath "$out/SHA256SUMS.txt" -Encoding Ascii
    $changelog = Get-Content -LiteralPath CHANGELOG.md -Raw -Encoding UTF8
    $pattern = '(?ms)^## \[' + [regex]::Escape($Version) + '\][^\r\n]*\r?\n(.+?)(?=^## \[|\z)'
    $notes = [regex]::Match($changelog,$pattern).Groups[1].Value.Trim()
    if (!$notes) { throw "Missing release notes for $Version" }
    [IO.File]::WriteAllText("$out/RELEASE_NOTES.md",$notes,[Text.UTF8Encoding]::new($false))
    $hashes
} finally {
    Pop-Location
}
