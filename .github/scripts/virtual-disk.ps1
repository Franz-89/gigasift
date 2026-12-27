# Creates a virtual disk, runs ignored tests of virtual_disk.rs on it and throws it away.
# Only for runners hosted by GitHub: it refuses to run anywhere else.
param(
    [Parameter(Mandatory)][ValidateSet('NTFS', 'exFAT', 'ReFS')][string]$FileSystem,
    [Parameter(Mandatory)][int]$Cluster,
    [Parameter(Mandatory)][string]$Tests,
    [int]$SizeMB = 2048
)

$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'Virtual disks are created only on runners hosted by GitHub.'
}
if (-not $env:RUNNER_TEMP -or -not (Test-Path -LiteralPath $env:RUNNER_TEMP)) {
    throw 'RUNNER_TEMP is not a folder.'
}

# Built first, so that the disk is attached only while the tests run.
cargo test -p unhoard-win --test virtual_disk --no-run
if ($LASTEXITCODE -ne 0) { throw 'the tests do not build' }

# A folder of this run alone, for the image and the commands of diskpart. Fails if it exists.
$work = Join-Path $env:RUNNER_TEMP "unhoard-$([guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $work | Out-Null
$image = Join-Path $work 'disk.vhd'
$letter = 'TUVWXYZ'.ToCharArray() | Where-Object { -not (Test-Path "${_}:\") } | Select-Object -First 1
if (-not $letter) { throw 'no free drive letter' }

# Returns the exit code and what diskpart said.
function Invoke-DiskPart([string[]]$Commands) {
    $script = Join-Path $work 'diskpart.txt'
    Set-Content -LiteralPath $script -Value $Commands -Encoding ascii
    $said = (diskpart /s $script) -join "`n"
    $code = $LASTEXITCODE
    Write-Host $said
    return $code, $said
}

try {
    $code, $null = Invoke-DiskPart @(
        "create vdisk file=`"$image`" maximum=$SizeMB type=expandable",
        "select vdisk file=`"$image`"",
        'attach vdisk',
        'create partition primary'
    )
    if ($code -ne 0) { throw "diskpart could not create the disk ($code)" }

    $code, $said = Invoke-DiskPart @(
        "select vdisk file=`"$image`"",
        'select partition 1',
        "format fs=$($FileSystem.ToLower()) unit=$Cluster label=UNHOARDTEST quick"
    )
    if ($code -ne 0) {
        if ($FileSystem -eq 'ReFS' -and $said -match 'not supported') {
            $message = "ReFS is not supported on this image (diskpart: $code): nothing was tested."
            Write-Host "::warning::$message"
            Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value $message
            return
        }
        throw "diskpart could not format the disk ($code)"
    }

    $code, $null = Invoke-DiskPart @(
        "select vdisk file=`"$image`"",
        'select partition 1',
        "assign letter=$letter"
    )
    if ($code -ne 0) { throw "diskpart could not assign the letter ($code)" }

    # Nothing is written through the letter unless it leads to the disk of this image.
    $disk = Get-DiskImage -ImagePath $image | Get-Disk
    $partition = Get-Partition -DriveLetter $letter
    if ($null -eq $disk.Number -or $partition.DiskNumber -ne $disk.Number) {
        throw "${letter}: is not on the disk of the image"
    }
    $volume = @($partition.AccessPaths | Where-Object { $_ -like '\\?\Volume{*' })
    if ($volume.Count -ne 1) { throw "no single volume name for ${letter}:" }

    if ($FileSystem -eq 'NTFS') {
        # The filter behind files compressed for programs does not attach to the new disk by
        # itself on the server image, and `compact /exe` needs it.
        fltmc attach wof "${letter}:" | Out-Host
        if ($LASTEXITCODE -ne 0) { throw 'the WOF filter does not attach' }
    }

    $env:UNHOARD_TEST_DRIVE = "${letter}:"
    $env:UNHOARD_TEST_VOLUME = $volume[0]
    $env:UNHOARD_TEST_FILE_SYSTEM = $FileSystem
    $env:UNHOARD_TEST_CLUSTER = "$Cluster"
    # One run for each name, so that a test that is not there cannot pass unnoticed.
    foreach ($name in $Tests -split ',') {
        cargo test -p unhoard-win --test virtual_disk -- --ignored --exact --nocapture $name |
            Tee-Object -Variable output | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "$name failed" }
        if (@($output -match '^test result: ok\. 1 passed; 0 failed').Count -ne 1) {
            throw "$name did not run"
        }
        Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value "Passed on $FileSystem ($Cluster): $name"
    }
} finally {
    if (Test-Path -LiteralPath $image) {
        if ((Get-DiskImage -ImagePath $image).Attached) {
            $code, $null = Invoke-DiskPart @("select vdisk file=`"$image`"", 'detach vdisk')
            if ($code -ne 0 -or (Get-DiskImage -ImagePath $image).Attached) {
                throw "the virtual disk is still attached ($code)"
            }
        }
    }
    Remove-Item -LiteralPath $work -Recurse -Force
}
# A native command that failed on the way, and was dealt with, must not fail the step.
exit 0
