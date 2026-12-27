# Creates a virtual disk, runs the ignored tests of virtual_disk.rs on it and throws it away.
# Only for CI: it refuses to run anywhere else.
param(
    [Parameter(Mandatory)][ValidateSet('ntfs', 'exfat', 'refs')][string]$FileSystem,
    [int]$Cluster = 0,
    [Parameter(Mandatory)][string]$Tests,
    [int]$SizeMB = 2048
)

$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') {
    throw 'Virtual disks are created only in CI (GITHUB_ACTIONS is not "true").'
}
if (-not $env:RUNNER_TEMP -or -not (Test-Path -LiteralPath $env:RUNNER_TEMP)) {
    throw 'RUNNER_TEMP is not a folder.'
}

# Built first, so that the disk is attached only while the tests run.
cargo test -p unhoard-win --test virtual_disk --no-run
if ($LASTEXITCODE -ne 0) { throw 'the tests do not build' }

$image = Join-Path $env:RUNNER_TEMP "unhoard-$([guid]::NewGuid().ToString('N')).vhd"
$letter = 'TUVWXYZ'.ToCharArray() | Where-Object { -not (Test-Path "${_}:\") } | Select-Object -First 1
if (-not $letter) { throw 'no free drive letter' }

function Invoke-DiskPart([string[]]$Commands) {
    $script = Join-Path $env:RUNNER_TEMP 'unhoard-diskpart.txt'
    Set-Content -LiteralPath $script -Value $Commands -Encoding ascii
    diskpart /s $script | Out-Host
    return $LASTEXITCODE
}

try {
    $code = Invoke-DiskPart @(
        "create vdisk file=`"$image`" maximum=$SizeMB type=expandable",
        "select vdisk file=`"$image`"",
        'attach vdisk',
        'create partition primary'
    )
    if ($code -ne 0) { throw "diskpart could not create the disk ($code)" }

    $unit = if ($Cluster) { "unit=$Cluster" } else { '' }
    $code = Invoke-DiskPart @(
        "select vdisk file=`"$image`"",
        'select partition 1',
        "format fs=$FileSystem $unit label=UNHOARDTEST quick",
        "assign letter=$letter"
    )
    if ($code -ne 0) {
        if ($FileSystem -ne 'refs') { throw "diskpart could not format the disk ($code)" }
        $message = "ReFS is not available on this image (diskpart: $code): nothing was tested."
        Write-Host "::warning::$message"
        Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value $message
        return
    }

    if ($FileSystem -eq 'ntfs') {
        # The filter behind files compressed for programs does not attach to the new disk by
        # itself on the server image, and `compact /exe` needs it.
        fltmc attach wof "${letter}:" | Out-Host
    }

    $env:UNHOARD_TEST_DRIVE = "${letter}:"
    $names = $Tests -split ','
    cargo test -p unhoard-win --test virtual_disk -- --ignored --exact --nocapture --test-threads=1 @names
    if ($LASTEXITCODE -ne 0) { throw 'the tests failed' }
    Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value "Passed on $FileSystem ($Cluster): $Tests"
} finally {
    if (Test-Path -LiteralPath $image) {
        Invoke-DiskPart @("select vdisk file=`"$image`"", 'detach vdisk') | Out-Null
        Remove-Item -LiteralPath $image -Force
    }
}
# A native command that failed on the way, and was dealt with, must not fail the step.
exit 0
