# Builds what people download, in target\package: the installer, a portable zip for each processor
# and their SHA-256 sums. It needs Inno Setup 6. Nothing is signed or published here.
#
# -Version is only for the tests, which install an older one first.
param([string]$Version)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3
$root = Split-Path $PSScriptRoot
Push-Location $root
try {
    function Invoke-Checked([string]$Program, [string[]]$Arguments) {
        & $Program @Arguments | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "$Program $($Arguments[0]) ended with $LASTEXITCODE" }
    }

    if (-not $Version) {
        $metadata = cargo metadata --format-version 1 --locked --no-deps | Out-String | ConvertFrom-Json
        $Version = ($metadata.packages | Where-Object name -eq 'gigasift').version
    }
    if ($Version -notmatch '^(\d+\.\d+\.\d+)(-[0-9A-Za-z.]+)?$') { throw "Not a version: '$Version'" }
    $numbers = "$($Matches[1]).0"

    $iscc = @("${env:ProgramFiles(x86)}", $env:ProgramFiles, "$env:LOCALAPPDATA\Programs") |
        ForEach-Object { Join-Path $_ 'Inno Setup 6\ISCC.exe' } |
        Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    if (-not $iscc) { throw 'Inno Setup 6 was not found' }

    $out = Join-Path $root 'target\package'
    if (Test-Path -LiteralPath $out) { Remove-Item -LiteralPath $out -Recurse -Force }
    $stage = Join-Path $out 'stage'
    $common = Join-Path $stage 'common'
    New-Item -ItemType Directory -Path $common | Out-Null

    Copy-Item LICENSE-MIT, LICENSE-APACHE $common
    Invoke-Checked cargo @('xtask', 'notices', "$common\THIRD-PARTY-NOTICES.txt")
    $rust = Join-Path (rustc --print sysroot) 'share\doc\rust\COPYRIGHT-library.html'
    Copy-Item -LiteralPath $rust "$common\RUST-LICENSES.html"

    $targets = [ordered]@{ x64 = 'x86_64-pc-windows-msvc'; arm64 = 'aarch64-pc-windows-msvc' }
    foreach ($processor in $targets.Keys) {
        $target = $targets[$processor]
        Invoke-Checked cargo @('build', '--release', '--locked', '--quiet', '--target', $target,
            '-p', 'gigasift', '-p', 'gigasift-ui')
        $folder = Join-Path $stage $processor
        New-Item -ItemType Directory -Path $folder | Out-Null
        Copy-Item "target\$target\release\gigasift.exe", "target\$target\release\gigasift-ui.exe" $folder
        # One folder in the zip, so that it does not scatter its files.
        $portable = Join-Path $stage "zip-$processor\Gigasift"
        New-Item -ItemType Directory -Path $portable | Out-Null
        Copy-Item "$folder\*", "$common\*" $portable
        Compress-Archive -LiteralPath $portable "$out\Gigasift-$Version-portable-$processor.zip"
    }

    Invoke-Checked $iscc @('/Qp', "/DVersion=$Version", "/DNumbers=$numbers", "/DStage=$stage",
        "/O$out", "$PSScriptRoot\installer.iss")
    Remove-Item -LiteralPath $stage -Recurse -Force

    $files = Get-ChildItem -LiteralPath $out -File | Sort-Object Name
    if ($files.Count -ne 3) { throw "Three files were expected: $($files.Name)" }
    $sums = $files | ForEach-Object { "$((Get-FileHash -LiteralPath $_ -Algorithm SHA256).Hash.ToLower())  $($_.Name)" }
    [IO.File]::WriteAllText("$out\SHA256SUMS.txt", ($sums -join "`n") + "`n")
    $files | ForEach-Object { '{0,10:N0} KB  {1}' -f ($_.Length / 1KB), $_.Name } | Out-Host
}
finally { Pop-Location }
