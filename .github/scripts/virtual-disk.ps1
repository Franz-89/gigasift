# Creates a virtual disk, runs ignored tests on it and throws it away.
# Only for runners hosted by GitHub: it refuses to run anywhere else.
param(
    [Parameter(Mandatory)][ValidateSet('NTFS', 'exFAT', 'FAT32', 'ReFS')][string]$FileSystem,
    [Parameter(Mandatory)][int]$Cluster,
    [Parameter(Mandatory)][string]$Tests,
    [ValidateSet('virtual_disk', 'bin')][string]$Binary = 'virtual_disk',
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
cargo test -p gigasift-win --test $Binary --no-run
if ($LASTEXITCODE -ne 0) { throw 'the tests do not build' }
# The program as it is shipped, for the tests that run it.
if ($Tests -split ',' -like 'program::*') {
    cargo build -p gigasift
    if ($LASTEXITCODE -ne 0) { throw 'the program does not build' }
    $env:GIGASIFT_TEST_PROGRAM = (Resolve-Path -LiteralPath 'target\debug\gigasift.exe').Path
}

# A folder of this run alone, for the image and the commands of diskpart. Fails if it exists.
$work = Join-Path $env:RUNNER_TEMP "gigasift-$([guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $work | Out-Null
$image = Join-Path $work 'disk.vhd'
$dataImage = Join-Path $work 'data.vhd'
# exFAT tells its volumes apart by nothing but their name: a second one of the same size, on which
# the same numbers stand for other files.
$twin = $FileSystem -eq 'exFAT' -and $Binary -eq 'bin'
$partitions = $twin ? @("create partition primary size=$SizeMB") * 2 : @('create partition primary')
$room = $twin ? 2 * $SizeMB + 16 : $SizeMB
$letter = 'TUVWXYZ'.ToCharArray() | Where-Object { -not (Test-Path "${_}:\") } | Select-Object -First 1
if (-not $letter) { throw 'no free drive letter' }

function Invoke-DiskPart([string[]]$Commands) {
    $script = Join-Path $work 'diskpart.txt'
    Set-Content -LiteralPath $script -Value $Commands -Encoding ascii
    diskpart /s $script | Out-Host
    return $LASTEXITCODE
}

try {
    $code = Invoke-DiskPart (@(
        "create vdisk file=`"$image`" maximum=$room type=expandable",
        "select vdisk file=`"$image`"",
        'attach vdisk'
    ) + $partitions)
    if ($code -ne 0) { throw "diskpart could not create the disk ($code)" }

    foreach ($number in 1..$partitions.Count) {
        $code = Invoke-DiskPart @(
            "select vdisk file=`"$image`"",
            "select partition $number",
            "format fs=$($FileSystem.ToLower()) unit=$Cluster label=GIGASIFTTST quick"
        )
        if ($code -ne 0) { throw "diskpart could not format the disk ($code)" }
    }

    $code = Invoke-DiskPart @(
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
        # The filter behind files compressed for programs attaches to the new disk by itself on
        # Windows 11, and not on the server images. Nothing is compressed in place without it.
        $attached = { (fltmc instances -v "${letter}:" | Out-String) -match '(?im)^\s*wof\b' }
        if (-not (& $attached)) {
            fltmc attach wof "${letter}:" | Out-Host
            if (-not (& $attached)) { throw 'the WOF filter does not attach' }
        }
    }

    $env:GIGASIFT_TEST_DRIVE = "${letter}:"
    $env:GIGASIFT_TEST_VOLUME = $volume[0]
    $env:GIGASIFT_TEST_FILE_SYSTEM = $FileSystem
    $env:GIGASIFT_TEST_CLUSTER = "$Cluster"
    if ($twin) {
        $other = Get-Partition -DiskNumber $disk.Number |
            Where-Object { $_.AccessPaths -notcontains $volume[0] }
        $name = @($other.AccessPaths | Where-Object { $_ -like '\\?\Volume{*' })
        if ($name.Count -ne 1) { throw 'no single name for the second volume' }
        $env:GIGASIFT_TEST_TWIN = $name[0]
    }
    # Where the tests of `operate` and of the program have their log: on the disk under
    # test, or on one of NTFS beside exFAT, which keeps no owner of a file and so takes no
    # log.
    $profileData = $env:LOCALAPPDATA
    if ($Binary -eq 'bin') {
        $dataLetter = $letter
        if ($FileSystem -eq 'exFAT') {
            $dataLetter = 'TUVWXYZ'.ToCharArray() |
                Where-Object { -not (Test-Path "${_}:\") } | Select-Object -First 1
            if (-not $dataLetter) { throw 'no free drive letter' }
            $code = Invoke-DiskPart @(
                "create vdisk file=`"$dataImage`" maximum=256 type=expandable",
                "select vdisk file=`"$dataImage`"",
                'attach vdisk',
                'create partition primary',
                'format fs=ntfs label=GIGASIFTDAT quick',
                "assign letter=$dataLetter"
            )
            if ($code -ne 0) { throw "diskpart could not make the disk of the log ($code)" }
            $data = Get-DiskImage -ImagePath $dataImage | Get-Disk
            $partition = Get-Partition -DriveLetter $dataLetter
            if ($null -eq $data.Number -or $partition.DiskNumber -ne $data.Number) {
                throw "${dataLetter}: is not on the disk of the log"
            }
        }
        $env:GIGASIFT_TEST_DATA = "${dataLetter}:\gigasift-data"
        $names = (Get-Partition -DriveLetter $dataLetter).AccessPaths
        $env:GIGASIFT_TEST_DATA_VOLUME = $names | Where-Object { $_ -like '\\?\Volume{*' }
        New-Item -ItemType Directory -Path $env:GIGASIFT_TEST_DATA | Out-Null
    }
    # One run for each name, so that a test that is not there cannot pass unnoticed.
    $failed = foreach ($name in $Tests -split ',') {
        $logs = $name -like 'operate::*' -or $name -like 'program::*'
        $env:LOCALAPPDATA = $logs ? $env:GIGASIFT_TEST_DATA : $profileData
        cargo test -p gigasift-win --test $Binary -- --ignored --exact --nocapture $name |
            Tee-Object -Variable output | Out-Host
        if ($LASTEXITCODE -ne 0 -or
            @($output -match '^test result: ok\. 1 passed; 0 failed').Count -ne 1) {
            $name
            continue
        }
        Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value "Passed on $FileSystem ($Cluster): $name"
    }
    if ($failed) { throw "failed or did not run: $failed" }
} finally {
    # Each is detached even if another cannot be, or cannot even be asked about.
    $attached = foreach ($file in $dataImage, $image) {
        try {
            if (-not (Test-Path -LiteralPath $file)) { continue }
            # One that cannot be asked about is detached all the same.
            $there = try { (Get-DiskImage -ImagePath $file).Attached } catch { $true }
            if ($there) {
                $code = Invoke-DiskPart @("select vdisk file=`"$file`"", 'detach vdisk')
                if ($code -ne 0 -or (Get-DiskImage -ImagePath $file).Attached) {
                    "$file ($code)"
                }
            }
        } catch {
            "$file ($_)"
        }
    }
    if ($attached) { throw "still attached: $attached" }
    Remove-Item -LiteralPath $work -Recurse -Force
}
# A native command that failed on the way, and was dealt with, must not fail the step.
exit 0
