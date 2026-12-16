param([switch]$Offline)

$ErrorActionPreference = 'Stop'
Push-Location (Split-Path $PSScriptRoot -Parent)
try {
    $options = @('--locked')
    if ($Offline) { $options += '--offline' }
    $hostInfo = cargo -Vv
    if ($LASTEXITCODE -ne 0 -or $hostInfo -notcontains 'host: x86_64-pc-windows-msvc') {
        throw 'Use the Windows x64 MSVC toolchain.'
    }
    cargo build --workspace --release --target-dir target/commercial @options
    if ($LASTEXITCODE -ne 0) { throw 'Release build failed.' }

    $release = (Resolve-Path 'target/commercial/release').Path
    $exe = Join-Path $release 'opaste.exe'
    $version = [Diagnostics.FileVersionInfo]::GetVersionInfo($exe).ProductVersion
    if (!$version) { throw 'Missing Windows version resource.' }
    $smoke = Start-Process $exe -ArgumentList '--smoke-test' -PassThru -Wait
    if ($smoke.ExitCode -ne 0) { throw 'Isolated smoke test failed.' }

    # 仅打包明确列出的文件，不扫描用户数据目录，也不包含调试符号。
    $metadata = cargo metadata --format-version 1 --filter-platform x86_64-pc-windows-msvc @options | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or !$metadata) { throw 'Dependency metadata unavailable.' }
    $notices = Join-Path $release 'ThirdPartyNotices.txt'
    $dependencies = $metadata.packages | Where-Object source | Sort-Object name, version
    $licenses = foreach ($package in $dependencies) {
        "===== $($package.name) $($package.version) | $($package.license) ====="
        $root = Split-Path $package.manifest_path -Parent
        $files = Get-ChildItem -LiteralPath $root -File |
            Where-Object Name -Match '^(LICENSE|COPYING|NOTICE)([-_.]|$)' | Sort-Object Name
        if (!$files) { Write-Warning "Check notices manually for $($package.name)." }
        foreach ($file in $files) { Get-Content -LiteralPath $file.FullName -Raw -Encoding UTF8 }
    }
    $licenses | Set-Content -LiteralPath $notices -Encoding UTF8
    $ocr = Join-Path $release 'opaste-ocr.exe'
    $single = "target/opaste.exe"
    Copy-Item -LiteralPath $exe -Destination $single -Force
    $payload = [IO.File]::ReadAllBytes((Resolve-Path $ocr))
    $stream = [IO.File]::Open((Resolve-Path $single), 'Append')
    try {
        $stream.Write($payload, 0, $payload.Length)
        $length = [BitConverter]::GetBytes([uint64]$payload.Length)
        $stream.Write($length, 0, $length.Length)
        $magic = [Text.Encoding]::ASCII.GetBytes('OPASTEOCR')
        $stream.Write($magic, 0, $magic.Length)
    } finally {
        $stream.Dispose()
    }
    $archive = "target/OPaste-$version-win-x64-preview.zip"
    $files = @((Resolve-Path $single).Path, $ocr, 'docs/QuickStart.txt', $notices)
    Compress-Archive -LiteralPath $files -DestinationPath $archive -Force
    $hash = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash
    "$hash  $(Split-Path $archive -Leaf)" | Set-Content "$archive.sha256" -Encoding ASCII
    Write-Output "$archive  SHA256: $hash"
} finally {
    Pop-Location
}
