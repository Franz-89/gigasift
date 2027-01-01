# Installs, updates and removes Gigasift for real, with the packages of target\package and with an
# older installer. It changes the PATH and the programs of the PC: only a machine of GitHub runs it.
param([Parameter(Mandatory)][string]$Older)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'This test is only for the machines of GitHub.' }

$package = Join-Path (Split-Path $PSScriptRoot) 'target\package'
$setup = (Get-ChildItem "$package\*-setup.exe").FullName
$version = (Split-Path $setup -Leaf) -replace '^Gigasift-(.+)-setup\.exe$', '$1'
$folder = "$env:ProgramFiles\Gigasift"
$shortcut = "$env:ProgramData\Microsoft\Windows\Start Menu\Programs\Gigasift.lnk"
$data = "$env:LOCALAPPDATA\Gigasift"
$environment = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment'

function Check([string]$What, [bool]$Good) {
    if (-not $Good) { throw "FAILED: $What" }
    Write-Host "ok: $What"
}

function Read-Path {
    $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey($environment)
    try { "$($key.GetValueKind('Path')) $($key.GetValue('Path', $null, 'DoNotExpandEnvironmentNames'))" }
    finally { $key.Dispose() }
}

function Write-Path([string]$Value) {
    $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey($environment, $true)
    try { $key.SetValue('Path', $Value, 'ExpandString') } finally { $key.Dispose() }
}

function Get-Entry {
    Get-ItemProperty 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*' |
        Where-Object { $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -like 'Gigasift*' }
}

function Install([string]$File, [string[]]$More = @()) {
    $arguments = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=$env:RUNNER_TEMP\setup.log") + $More
    (Start-Process $File $arguments -Wait -PassThru).ExitCode
}

# It goes on in a copy of itself: it is over when its folder is gone.
function Uninstall([string[]]$More = @()) {
    Start-Process "$folder\unins000.exe" (@('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART') + $More) -Wait
    for ($i = 0; $i -lt 60 -and ((Test-Path $folder) -or (Get-Process '_iu*' -ErrorAction Ignore)); $i++) {
        Start-Sleep -Milliseconds 500
    }
}

function New-Data {
    foreach ($name in 'scans', 'settings', 'fingerprints', 'journal') {
        New-Item -ItemType Directory -Force "$data\$name" | Out-Null
        Set-Content "$data\$name\file" 'x'
    }
}

# Longer than what setx keeps, with a variable, an empty entry and a name that only starts alike.
$first = (Read-Path) -replace '^\w+ ', ''
$long = (1..60 | ForEach-Object { "C:\A folder with a long name\number $_ of many" }) -join ';'
Write-Path "$first;;%SystemRoot%\Gigasift;$folder Two;$long"
$before = Read-Path
Check 'the PATH of the test is long' ($before.Length -gt 2500)

Check 'the older version is installed' ((Install $Older) -eq 0)
Check 'it says an older version' ((Get-Entry).DisplayVersion -ne $version)
Check 'the PATH got one entry at its end' ((Read-Path) -ceq "$before;$folder")
$there = (Get-ChildItem $folder -File).Name
foreach ($name in 'gigasift.exe', 'gigasift-ui.exe', 'LICENSE-MIT', 'LICENSE-APACHE', 'THIRD-PARTY-NOTICES.txt', 'RUST-LICENSES.html') {
    Check "$name is there" ($there -contains $name)
}
$target = (New-Object -ComObject WScript.Shell).CreateShortcut($shortcut).TargetPath
Check 'the Start menu opens the window' ($target -eq "$folder\gigasift-ui.exe")

# What both programs hold while they are open.
$name = New-Object Threading.Mutex($false, 'Global\Gigasift.Running')
try { Check 'an open program is not replaced' ((Install $setup) -ne 0) } finally { $name.Dispose() }
Check 'the older version is still whole' ((Get-Entry).DisplayVersion -ne $version)

Check 'the new version is installed over it' ((Install $setup) -eq 0)
Check 'there is one entry among the programs' (@(Get-Entry).Count -eq 1)
Check 'it says the new version' ((Get-Entry).DisplayVersion -eq $version)
Check 'the PATH did not get a second entry' ((Read-Path) -ceq "$before;$folder")
$env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine')
Check 'the command is found and says its version' ((gigasift --version) -eq "gigasift $version")
Check 'it works' ((gigasift volumes | Out-String) -match 'C:\\')

New-Data
Uninstall
Check 'the folder is gone' (-not (Test-Path $folder))
Check 'the shortcut is gone' (-not (Test-Path $shortcut))
Check 'the program is no longer listed' (-not (Get-Entry))
Check 'the PATH is as it was' ((Read-Path) -ceq $before)
Check 'nobody asked, so the data is there' ((Get-ChildItem $data).Count -eq 4)

Check 'it is installed again, without the command' ((Install $setup @('/MERGETASKS=!path')) -eq 0)
Check 'the PATH was not touched' ((Read-Path) -ceq $before)
Uninstall @('/REMOVEDATA')
Check 'only the log of the operations stays' (((Get-ChildItem $data).Name -join ' ') -eq 'journal')
Check 'the PATH is still as it was' ((Read-Path) -ceq $before)

# What a link leads to is not ours.
Remove-Item $data -Recurse -Force
$other = Join-Path $env:RUNNER_TEMP 'other'
New-Item -ItemType Directory "$other\scans" | Out-Null
New-Item -ItemType Junction -Path $data -Target $other | Out-Null
Check 'it is installed once more' ((Install $setup) -eq 0)
Uninstall @('/REMOVEDATA')
Check 'the data behind a link is there' (Test-Path "$other\scans")
[IO.Directory]::Delete($data)

Expand-Archive "$package\Gigasift-$version-portable-x64.zip" "$env:RUNNER_TEMP\portable"
$portable = "$env:RUNNER_TEMP\portable\Gigasift"
Check 'the portable copy works' ((& "$portable\gigasift.exe" --version) -eq "gigasift $version")
Check 'it carries the same files' (((Get-ChildItem $portable).Name -join ' ') -eq (($there | Where-Object { $_ -notlike 'unins*' } | Sort-Object) -join ' '))

foreach ($line in Get-Content "$package\SHA256SUMS.txt") {
    $sum, $file = $line -split '  '
    Check "the sum of $file is right" ((Get-FileHash "$package\$file").Hash -eq $sum)
}
Write-Path $first
