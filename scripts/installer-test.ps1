<#
.SYNOPSIS
    Builds a throwaway installer, installs it, tests the installed application and uninstalls it.

.DESCRIPTION
    The test installer is compiled from installer.iss with its own name, AppId
    and executable name and installs for the current user only. A real FileMover
    installation, its running process and its settings are therefore not touched.
    The script fails if the production settings changed while it ran.

    Run the release build first: cargo build --release --locked
#>
param(
    [string]$Iscc
)

$ErrorActionPreference = "Stop"
$repo = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$appName = "FileMoverInstallTest"
$exeName = "$appName.exe"
$appId = "{7C0B6C0E-5E0A-4E53-9C0D-1B6F0E2A9D41}"
$workDir = Join-Path ([IO.Path]::GetTempPath()) "filemover-installer-test-$PID"
$installDir = Join-Path $workDir "app"
$uninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\${appId}_is1"
$runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$productionKey = "HKCU:\Software\FileMover\Config"
$startMenu = Join-Path ([Environment]::GetFolderPath("Programs")) $appName
$desktopIcon = Join-Path ([Environment]::GetFolderPath("Desktop")) "$appName.lnk"
$script:passed = 0

function Assert-That([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw "FAILED: $Message" }
    $script:passed++
    Write-Host "  ok  $Message"
}

function Get-ProductionSettings {
    if (-not (Test-Path $productionKey)) { return "<absent>" }
    $values = Get-ItemProperty $productionKey
    return "$($values.move_rules)|$($values.delay_minutes)|$($values.auto_move_enabled)"
}

function Invoke-AndWait([string]$FilePath, [string[]]$Arguments) {
    $process = Start-Process -FilePath $FilePath -ArgumentList $Arguments -PassThru -Wait
    return $process.ExitCode
}

if (-not $Iscc) {
    $Iscc = @(
        (Get-Command iscc -ErrorAction SilentlyContinue).Source,
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
    ) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
}
if (-not $Iscc) { throw "Inno Setup compiler (ISCC.exe) not found" }

$releaseExe = Join-Path $repo "target\release\FileMover.exe"
if (-not (Test-Path $releaseExe)) { throw "Release build missing: $releaseExe" }
$version = (Get-Item $releaseExe).VersionInfo.ProductVersion
$productionBefore = Get-ProductionSettings
$productionProcesses = @(Get-Process FileMover -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })

try {
    New-Item -ItemType Directory -Force -Path $workDir | Out-Null

    Write-Host "Compiling test installer for version $version"
    & $Iscc /Qp "/DMyAppName=$appName" "/DMyAppExeName=$exeName" "/DMyAppId={$appId" "/DMyPrivileges=lowest" `
        "/O$workDir" (Join-Path $repo "installer.iss")
    Assert-That ($LASTEXITCODE -eq 0) "installer compiles"
    $setup = Join-Path $workDir "$appName-$version-Setup.exe"
    Assert-That (Test-Path $setup) "setup file is named $appName-$version-Setup.exe"

    Write-Host "Installing silently"
    $installLog = Join-Path $workDir "install.log"
    $exitCode = Invoke-AndWait $setup @(
        "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/SP-",
        "/DIR=`"$installDir`"", "/TASKS=`"desktopicon,autostart`"", "/LOG=`"$installLog`"")
    Assert-That ($exitCode -eq 0) "setup exits with code 0"

    $installedExe = Join-Path $installDir $exeName
    Assert-That (Test-Path $installedExe) "executable is installed"
    Assert-That ((Get-FileHash $installedExe).Hash -eq (Get-FileHash $releaseExe).Hash) "installed executable is the release build"
    Assert-That ((Test-Path (Join-Path $installDir "README.md")) -and (Test-Path (Join-Path $installDir "LICENSE"))) `
        "README and LICENSE are installed"
    Assert-That (Test-Path (Join-Path $installDir "unins000.exe")) "uninstaller is installed"

    $entry = Get-ItemProperty $uninstallKey
    Assert-That ($entry.DisplayName -eq $appName -and $entry.DisplayVersion -eq $version) `
        "uninstall entry shows $appName $version"
    Assert-That (Test-Path (Join-Path $startMenu "$appName.lnk")) "Start menu shortcut exists"
    Assert-That (Test-Path $desktopIcon) "desktop shortcut exists"
    Assert-That ((Get-ItemProperty $runKey).$appName -eq "`"$installedExe`"") "autostart task registered the executable"

    Write-Host "Testing the installed application"
    & (Join-Path $PSScriptRoot "e2e-test.ps1") -Exe $installedExe
    $script:passed++

    Write-Host "Installing again over the existing installation"
    $exitCode = Invoke-AndWait $setup @("/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/SP-")
    Assert-That ($exitCode -eq 0) "second setup run exits with code 0"
    Assert-That (Test-Path $installedExe) "upgrade keeps the previous install folder"

    Write-Host "Uninstalling silently"
    $exitCode = Invoke-AndWait (Join-Path $installDir "unins000.exe") @("/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART")
    Assert-That ($exitCode -eq 0) "uninstaller exits with code 0"
    # The uninstaller finishes its cleanup from a temporary copy after the first process returned
    foreach ($i in 1..50) { if (-not (Test-Path $installDir)) { break }; Start-Sleep -Milliseconds 200 }
    Assert-That (-not (Test-Path $installDir)) "install folder is removed"
    Assert-That (-not (Test-Path $uninstallKey)) "uninstall entry is removed"
    Assert-That (-not (Test-Path $startMenu)) "Start menu shortcut is removed"
    Assert-That (-not (Test-Path $desktopIcon)) "desktop shortcut is removed"
    Assert-That ($null -eq (Get-ItemProperty $runKey).$appName) "autostart entry is removed"

    Write-Host "Checking that the real installation was left alone"
    Assert-That ((Get-ProductionSettings) -eq $productionBefore) "production settings are unchanged"
    $stillRunning = @(Get-Process FileMover -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
    Assert-That (-not (Compare-Object $productionProcesses $stillRunning)) "running FileMover processes are unchanged"

    Write-Host ""
    Write-Host "PASSED: $script:passed installer checks"
}
finally {
    $uninstaller = Join-Path $installDir "unins000.exe"
    if (Test-Path $uninstaller) {
        Invoke-AndWait $uninstaller @("/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART") | Out-Null
        Start-Sleep -Seconds 2
    }
    Remove-ItemProperty $runKey -Name $appName -ErrorAction SilentlyContinue
    Remove-Item $desktopIcon -ErrorAction SilentlyContinue
    Remove-Item $workDir -Recurse -Force -ErrorAction SilentlyContinue
}
