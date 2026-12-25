$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$version = if ($env:FLYDIVE_VERSION) { $env:FLYDIVE_VERSION } else { 'latest' }
$repo = 'https://github.com/plantrungnampl/flydive'
$base = if ($env:FLYDIVE_BASE_URL) {
    $env:FLYDIVE_BASE_URL.TrimEnd('/')
} elseif ($version -eq 'latest') {
    "$repo/releases/latest/download"
} else {
    "$repo/releases/download/$version"
}
$bin = if ($env:FLYDIVE_INSTALL_DIR) {
    $env:FLYDIVE_INSTALL_DIR
} else {
    Join-Path $env:LOCALAPPDATA 'FlyDive\bin'
}
$asset = 'flydive-x86_64-pc-windows-msvc.zip'
$bin = [IO.Directory]::CreateDirectory($bin).FullName
$stage = [IO.Directory]::CreateDirectory((Join-Path $bin ([IO.Path]::GetRandomFileName()))).FullName
try {
    $archive = Join-Path $stage $asset
    $manifest = Join-Path $stage 'SHA256SUMS'
    Invoke-WebRequest -UseBasicParsing -Uri "$base/$asset" -OutFile $archive
    Invoke-WebRequest -UseBasicParsing -Uri "$base/SHA256SUMS" -OutFile $manifest
    $pattern = '^([0-9a-fA-F]{64})\s+\*?(?:\./)?' + [regex]::Escape($asset) + '$'
    $expected = @(foreach ($line in Get-Content -LiteralPath $manifest) {
        if ($line -cmatch $pattern) { $Matches[1] }
    })
    if ($expected.Count -ne 1) { throw "Missing or invalid SHA256SUMS entry for $asset." }
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $archive).Hash
    if ($hash -ne $expected[0]) { throw "SHA256 mismatch for $asset." }
    Write-Output "SHA256 verified: $asset"

    $unpacked = Join-Path $stage 'unpacked'
    Expand-Archive -LiteralPath $archive -DestinationPath $unpacked
    $files = @(Get-ChildItem -LiteralPath $unpacked -Recurse -File -Filter 'flydive.exe')
    if ($files.Count -ne 1 -or $files[0].Length -eq 0) {
        throw "Expected one flydive.exe in $asset."
    }
    $destination = Join-Path $bin 'flydive.exe'
    if ([IO.File]::Exists($destination)) {
        [IO.File]::Replace($files[0].FullName, $destination, (Join-Path $stage 'previous.exe'))
    } else {
        [IO.File]::Move($files[0].FullName, $destination)
    }
    Write-Output "Installed $destination"
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force
}
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if (($userPath -split ';') -notcontains $bin) {
    Write-Warning 'The install directory is not on your user PATH. For this session, run:'
    Write-Output ('$env:Path = ''' + $bin.Replace("'", "''") + ';'' + $env:Path')
}
Write-Output 'Next step: flydive doctor'
