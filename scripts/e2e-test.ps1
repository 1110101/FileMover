<#
.SYNOPSIS
    End-to-end test of a built FileMover.exe through its real window.

.DESCRIPTION
    Drives the GUI with window messages and checks rule handling, manual moves,
    autostart, background monitoring and the tray icon with its menu.

    The executable runs in an isolated profile selected by FILEMOVER_PROFILE, so
    the settings and the autostart entry of a real installation stay untouched.
    The test process is stopped by its process id, never by its name.
#>
param(
    [string]$Exe = (Join-Path $PSScriptRoot "..\target\release\FileMover.exe")
)

$ErrorActionPreference = "Stop"
Add-Type @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public class FileMoverControl {
    public IntPtr Handle;
    public string ClassName;
    public int Left;
    public int Top;
}

public static class FileMoverWin32 {
    delegate bool EnumProc(IntPtr hWnd, IntPtr lParam);
    [StructLayout(LayoutKind.Sequential)] struct RECT { public int Left, Top, Right, Bottom; }

    [StructLayout(LayoutKind.Sequential)] struct NOTIFYICONIDENTIFIER { public int Size; public IntPtr Window; public int Id; public Guid Guid; }

    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc callback, IntPtr lParam);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint processId);
    [DllImport("shell32.dll")] static extern bool Shell_NotifyIconW(uint message, IntPtr data);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern uint RegisterWindowMessageW(string name);
    [DllImport("shell32.dll")] static extern int Shell_NotifyIconGetRect(ref NOTIFYICONIDENTIFIER identifier, out RECT location);
    [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr parent, EnumProc callback, IntPtr lParam);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassNameW(IntPtr hWnd, StringBuilder text, int max);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
    [DllImport("user32.dll")] static extern int GetDlgCtrlID(IntPtr hWnd);
    [DllImport("user32.dll")] static extern int GetWindowLongW(IntPtr hWnd, int index);
    [DllImport("user32.dll")] static extern IntPtr GetParent(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam);
    [DllImport("user32.dll")] static extern IntPtr SendMessageW(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr SendMessageW(IntPtr hWnd, uint msg, IntPtr wParam, string lParam);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr SendMessageW(IntPtr hWnd, uint msg, IntPtr wParam, StringBuilder lParam);

    const uint WM_SETTEXT = 0x000C, WM_GETTEXT = 0x000D, WM_GETTEXTLENGTH = 0x000E, WM_CLOSE = 0x0010;
    const uint WM_COMMAND = 0x0111, WM_LBUTTONDBLCLK = 0x0203;
    const uint LB_SETCURSEL = 0x0186, LB_GETTEXT = 0x0189, LB_GETTEXTLEN = 0x018A, LB_GETCOUNT = 0x018B;

    const uint WM_KEYDOWN = 0x0100, WM_LBUTTONUP = 0x0202, WM_RBUTTONUP = 0x0205;
    // Callback message of the tray icon as registered by native-windows-gui
    const uint TRAY_MESSAGE = 0x0400 + 102;
    const int VK_RETURN = 0x0D, VK_DOWN = 0x28;

    // Finds the main window even while it is hidden in the tray
    public static IntPtr FindMainWindow(int processId) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((hWnd, lParam) => {
            uint owner;
            GetWindowThreadProcessId(hWnd, out owner);
            if (owner == (uint)processId && GetText(hWnd) == "FileMover") { found = hWnd; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }

    public static bool HasTrayIcon(IntPtr window) {
        var identifier = new NOTIFYICONIDENTIFIER { Size = Marshal.SizeOf(typeof(NOTIFYICONIDENTIFIER)), Window = window, Id = 0 };
        RECT location;
        // S_FALSE is returned while the icon sits in the overflow area
        return Shell_NotifyIconGetRect(ref identifier, out location) >= 0;
    }

    // Leaves the application in the state it has after Explorer restarted: running without its icon
    public static void SimulateExplorerRestart(IntPtr window) {
        const int NotifyIconDataSize = 976;
        const uint NIM_DELETE = 2;
        IntPtr data = Marshal.AllocHGlobal(NotifyIconDataSize);
        try {
            for (int i = 0; i < NotifyIconDataSize; i++) { Marshal.WriteByte(data, i, 0); }
            Marshal.WriteInt32(data, 0, NotifyIconDataSize);
            Marshal.WriteIntPtr(data, 8, window);
            Shell_NotifyIconW(NIM_DELETE, data);
        } finally {
            Marshal.FreeHGlobal(data);
        }
    }

    public static void AnnounceTaskbarCreated(IntPtr window) {
        PostMessageW(window, RegisterWindowMessageW("TaskbarCreated"), IntPtr.Zero, IntPtr.Zero);
    }

    public static void ClickTrayIcon(IntPtr window, bool rightButton) {
        PostMessageW(window, TRAY_MESSAGE, IntPtr.Zero, (IntPtr)(rightButton ? WM_RBUTTONUP : WM_LBUTTONUP));
    }

    // Keys posted to the owner window are consumed by the open tray menu
    public static void ChooseMenuItem(IntPtr window, int position) {
        for (int i = 0; i < position; i++) { PostMessageW(window, WM_KEYDOWN, (IntPtr)VK_DOWN, IntPtr.Zero); }
        PostMessageW(window, WM_KEYDOWN, (IntPtr)VK_RETURN, IntPtr.Zero);
    }

    public static List<FileMoverControl> Children(IntPtr parent) {
        var result = new List<FileMoverControl>();
        EnumChildWindows(parent, (hWnd, lParam) => {
            var name = new StringBuilder(256);
            GetClassNameW(hWnd, name, name.Capacity);
            // Group frames are buttons by class but only decorate the window
            const int GWL_STYLE = -16, BS_TYPEMASK = 0xF, BS_GROUPBOX = 7;
            if (name.ToString() == "Button" && (GetWindowLongW(hWnd, GWL_STYLE) & BS_TYPEMASK) == BS_GROUPBOX) { return true; }
            RECT rect;
            GetWindowRect(hWnd, out rect);
            result.Add(new FileMoverControl { Handle = hWnd, ClassName = name.ToString(), Left = rect.Left, Top = rect.Top });
            return true;
        }, IntPtr.Zero);
        return result;
    }

    public static string GetText(IntPtr hWnd) {
        int length = (int)SendMessageW(hWnd, WM_GETTEXTLENGTH, IntPtr.Zero, IntPtr.Zero);
        var text = new StringBuilder(length + 1);
        SendMessageW(hWnd, WM_GETTEXT, (IntPtr)text.Capacity, text);
        return text.ToString();
    }

    public static void SetText(IntPtr hWnd, string text) {
        SendMessageW(hWnd, WM_SETTEXT, IntPtr.Zero, text);
    }

    // The button's parent receives the same notification a real click produces
    public static void Click(IntPtr button) {
        PostMessageW(GetParent(button), WM_COMMAND, (IntPtr)(GetDlgCtrlID(button) & 0xFFFF), button);
    }

    public static void Close(IntPtr window) {
        PostMessageW(window, WM_CLOSE, IntPtr.Zero, IntPtr.Zero);
    }

    public static string[] ListItems(IntPtr list) {
        int count = (int)SendMessageW(list, LB_GETCOUNT, IntPtr.Zero, IntPtr.Zero);
        var items = new string[Math.Max(count, 0)];
        for (int i = 0; i < items.Length; i++) {
            int length = (int)SendMessageW(list, LB_GETTEXTLEN, (IntPtr)i, IntPtr.Zero);
            var text = new StringBuilder(length + 1);
            SendMessageW(list, LB_GETTEXT, (IntPtr)i, text);
            items[i] = text.ToString();
        }
        return items;
    }

    public static void SelectAndDoubleClick(IntPtr list, int index, bool doubleClick) {
        SendMessageW(list, LB_SETCURSEL, (IntPtr)index, IntPtr.Zero);
        if (doubleClick) {
            PostMessageW(list, WM_LBUTTONDBLCLK, IntPtr.Zero, (IntPtr)((5 << 16) | 5));
        }
    }
}
"@

$Exe = (Resolve-Path $Exe).Path
$profileName = "e2e-$PID"
$configKey = "HKCU:\Software\FileMover-$profileName\Config"
$runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$autostartName = "FileMover-$profileName"
$workDir = Join-Path ([IO.Path]::GetTempPath()) "filemover-$profileName"
$source = Join-Path $workDir "Downloads"
$target = Join-Path $workDir "Sorted"
$script:process = $null
$script:passed = 0

function Assert-That([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw "FAILED: $Message" }
    $script:passed++
    Write-Host "  ok  $Message"
}

function Wait-Until([scriptblock]$Condition, [int]$TimeoutSeconds = 10) {
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        if (& $Condition) { return $true }
        Start-Sleep -Milliseconds 100
    }
    return [bool](& $Condition)
}

function Start-FileMover {
    $env:FILEMOVER_PROFILE = $profileName
    $script:process = Start-Process -FilePath $Exe -PassThru
}

function Stop-FileMover {
    if ($script:process -and -not $script:process.HasExited) {
        Stop-Process -Id $script:process.Id -Force
        $script:process.WaitForExit(5000) | Out-Null
    }
}

function Get-MainWindow {
    $script:process.Refresh()
    if ($script:process.HasExited) { throw "FileMover exited with code $($script:process.ExitCode)" }
    if ($script:process.MainWindowHandle -eq [IntPtr]::Zero) { return $null }
    return $script:process.MainWindowHandle
}

function Get-Controls($Window, [string]$ClassName) {
    return @([FileMoverWin32]::Children($Window) | Where-Object { $_.ClassName -eq $ClassName } |
            Sort-Object Top, Left | ForEach-Object { $_.Handle })
}

function Get-Control($Window, [string]$ClassName) {
    $control = Get-Controls $Window $ClassName | Select-Object -First 1
    if (-not $control) { throw "No control of class '$ClassName' found" }
    return $control
}

function Find-Button($Window, [string]$Name) {
    # Buttons may carry a leading symbol in front of their name
    $button = Get-Controls $Window "Button" |
        Where-Object { ([FileMoverWin32]::GetText($_) -replace '^[^A-Za-z]+', '') -eq $Name } |
        Select-Object -First 1
    if (-not $button) { throw "Button '$Name' not found" }
    return $button
}

function Invoke-Button($Window, [string]$Name) {
    [FileMoverWin32]::Click((Find-Button $Window $Name))
}

function Set-Text($Control, [string]$Text) { [FileMoverWin32]::SetText($Control, $Text) }
function Get-Text($Control) { return [FileMoverWin32]::GetText($Control) }
function Get-RuleItems($Window) { return @([FileMoverWin32]::ListItems((Get-Control $Window "ListBox"))) }
function Get-StatusText($Window) { return Get-Text (Get-Controls $Window "Static" | Select-Object -Last 1) }

try {
    New-Item -ItemType Directory -Force -Path $source, $target | Out-Null
    Write-Host "Testing $Exe"
    Write-Host "Profile $profileName, work folder $workDir"

    Write-Host "First start without rules"
    Start-FileMover
    Assert-That (Wait-Until { $null -ne (Get-MainWindow) }) "window opens when no rule exists"
    $window = Get-MainWindow
    Assert-That ((Get-Text $window) -eq "FileMover") "window title is FileMover"

    # Edit controls sorted from top to bottom: the rule form, the wait time and the activity log
    $sourceInput, $targetInput, $extensionsInput, $delayInput = Get-Controls $window "Edit"
    $logBox = Get-Control $window "RICHEDIT50W"
    Assert-That ((Get-Text $delayInput) -eq "5") "default wait time is 5 minutes"

    Write-Host "Rule validation"
    Invoke-Button $window "Add Rule"
    Assert-That (Wait-Until { (Get-StatusText $window) -match "fill in all rule fields" }) "empty form is rejected"

    Set-Text $sourceInput $source
    Set-Text $targetInput $source.ToUpper()
    Set-Text $extensionsInput "pdf"
    Invoke-Button $window "Add Rule"
    Assert-That (Wait-Until { (Get-StatusText $window) -match "cannot be identical" }) "identical folders are rejected"

    Write-Host "Adding a rule"
    Set-Text $targetInput "`"$target`""
    Set-Text $extensionsInput "*.pdf, JPG"
    Invoke-Button $window "Add Rule"
    Assert-That (Wait-Until { @(Get-RuleItems $window).Count -eq 1 }) "rule appears in the list"
    $expectedItem = "Rule 1: $source -> $target (.pdf, .jpg)"
    Assert-That (@(Get-RuleItems $window)[0] -eq $expectedItem) "list shows '$expectedItem'"
    $saved = (Get-ItemProperty $configKey).move_rules | ConvertFrom-Json
    Assert-That ($saved[0].source_folder -eq $source -and $saved[0].extensions -join "," -eq ".pdf,.jpg") `
        "rule is stored in the isolated registry profile"
    Assert-That ((Get-Text $logBox) -match "Added rule:") "activity log reports the new rule"

    Write-Host "Test run and manual move"
    Set-Content (Join-Path $source "invoice.pdf") "pdf"
    Set-Content (Join-Path $source "PHOTO.JPG") "jpg"
    Set-Content (Join-Path $source "notes.txt") "txt"
    Set-Content (Join-Path $target "invoice.pdf") "already there"

    Invoke-Button $window "Test Run"
    Assert-That (Wait-Until { (Get-Text $logBox) -match "Dry Run complete: 2 matching file\(s\) found" }) `
        "test run reports two matching files"
    Assert-That (Test-Path (Join-Path $source "invoice.pdf")) "test run leaves files in place"

    Invoke-Button $window "Move Now"
    Assert-That (Wait-Until { (Get-Text $logBox) -match "Complete: 2 file\(s\) moved immediately" }) `
        "manual move reports two moved files"
    Assert-That (Test-Path (Join-Path $target "PHOTO.JPG")) "matching file was moved"
    Assert-That ((Get-Content (Join-Path $target "invoice (1).pdf")) -eq "pdf") "name collision gets an index"
    Assert-That ((Get-Content (Join-Path $target "invoice.pdf")) -eq "already there") "existing target file is kept"
    Assert-That (Test-Path (Join-Path $source "notes.txt")) "non-matching file stays"
    $logLines = @((Get-Text $logBox) -split "\r?\n" | Where-Object { $_ })
    Assert-That (@($logLines | Where-Object { $_ -match "^=== .* ===$" }).Count -eq 4) "every log message has its own line"
    Assert-That (@($logLines | Where-Object { $_ -match "^\S+ Moved" }).Count -eq 2) "moved files are marked in the log"
    Assert-That (Wait-Until { [FileMoverWin32]::IsWindowEnabled((Find-Button $window "Move Now")) }) "Move Now button is enabled again"

    Write-Host "Editing a rule"
    $ruleList = Get-Control $window "ListBox"
    [FileMoverWin32]::SelectAndDoubleClick($ruleList, 0, $true)
    Assert-That (Wait-Until { (Get-StatusText $window) -match "Editing Rule 1" }) "double click starts editing"
    Assert-That ((Get-Text $sourceInput) -eq $source -and (Get-Text $extensionsInput) -eq ".pdf, .jpg") `
        "form shows the rule being edited"
    Assert-That ([FileMoverWin32]::IsWindowVisible((Find-Button $window "Cancel"))) "Cancel button is shown while editing"

    Set-Text $targetInput $source
    Invoke-Button $window "Save Changes"
    Assert-That (Wait-Until { (Get-StatusText $window) -match "cannot be identical" }) "invalid edit is rejected"
    Assert-That (@(Get-RuleItems $window)[0] -eq $expectedItem) "rule survives the rejected edit"

    Set-Text $targetInput $target
    Set-Text $extensionsInput "pdf, png"
    Invoke-Button $window "Save Changes"
    Assert-That (Wait-Until { @(Get-RuleItems $window)[0] -eq "Rule 1: $source -> $target (.pdf, .png)" }) `
        "saved edit replaces the rule"
    Assert-That ((Get-Text $sourceInput) -eq "") "form is cleared after saving"
    Assert-That (-not [FileMoverWin32]::IsWindowVisible((Find-Button $window "Cancel"))) "Cancel button is hidden again"
    [FileMoverWin32]::SelectAndDoubleClick($ruleList, 0, $false)

    Write-Host "Settings"
    Set-Text $delayInput "0"
    Invoke-Button $window "Save"
    Assert-That (Wait-Until { (Get-StatusText $window) -match "between 1 and 60" }) "wait time of 0 is rejected"
    Set-Text $delayInput "12"
    Invoke-Button $window "Save"
    Assert-That (Wait-Until { (Get-ItemProperty $configKey).delay_minutes -eq 12 }) "wait time is saved"

    Invoke-Button $window "AutoMove: ON"
    Assert-That (Wait-Until { (Get-ItemProperty $configKey).auto_move_enabled -eq 0 }) "AutoMove can be paused"
    Invoke-Button $window "AutoMove: OFF"
    Assert-That (Wait-Until { (Get-ItemProperty $configKey).auto_move_enabled -eq 1 }) "AutoMove can be resumed"

    Invoke-Button $window "Autostart: OFF"
    Assert-That (Wait-Until { (Get-ItemProperty $runKey).$autostartName -eq "`"$Exe`"" }) `
        "autostart entry points to the executable"
    Invoke-Button $window "Autostart: ON"
    Assert-That (Wait-Until { $null -eq (Get-ItemProperty $runKey).$autostartName }) "autostart entry is removed again"

    Invoke-Button $window "Show Waiting Files"
    Assert-That (Wait-Until { (Get-Text $logBox) -match "Queue is currently empty" }) "queue view reports an empty queue"

    Write-Host "Removing a rule"
    Invoke-Button $window "Remove Selected"
    Assert-That (Wait-Until { @(Get-RuleItems $window).Count -eq 0 }) "selected rule is removed from the list"
    Assert-That ((Get-ItemProperty $configKey).move_rules -eq "[]") "removal is saved"

    Write-Host "Closing to the tray"
    [FileMoverWin32]::Close($window)
    Assert-That (Wait-Until { $null -eq (Get-MainWindow) }) "close button hides the window"
    Start-Sleep -Milliseconds 500
    Assert-That (-not $script:process.HasExited) "process keeps running in the tray"
    Stop-FileMover

    Write-Host "Background monitoring after a restart"
    $rules = ConvertTo-Json -Compress @(@{ source_folder = $source; target_folder = $target; extensions = @(".zip") })
    Set-ItemProperty $configKey -Name move_rules -Value $rules
    Set-ItemProperty $configKey -Name delay_minutes -Value 0 -Type DWord
    Start-FileMover
    Start-Sleep -Seconds 2
    Assert-That ($null -eq (Get-MainWindow)) "start with existing rules stays hidden in the tray"

    $download = Join-Path $source "archive.zip.crdownload"
    Set-Content $download "zip"
    Start-Sleep -Milliseconds 300
    Rename-Item $download "archive.zip"
    Assert-That (Wait-Until { Test-Path (Join-Path $target "archive.zip") }) "finished download is moved automatically"
    Assert-That (-not (Test-Path (Join-Path $source "archive.zip"))) "download left the source folder"

    Write-Host "Second start"
    $second = Start-Process -FilePath $Exe -PassThru
    Assert-That ($second.WaitForExit(5000)) "second start exits instead of running twice"
    Assert-That (Wait-Until { $null -ne (Get-MainWindow) }) "second start shows the window of the running instance"
    [FileMoverWin32]::Close((Get-MainWindow))
    Assert-That (Wait-Until { $null -eq (Get-MainWindow) }) "window hides again"

    Write-Host "System tray"
    $hiddenWindow = [FileMoverWin32]::FindMainWindow($script:process.Id)
    Assert-That ($hiddenWindow -ne [IntPtr]::Zero -and [FileMoverWin32]::HasTrayIcon($hiddenWindow)) "tray icon is registered"
    [FileMoverWin32]::SimulateExplorerRestart($hiddenWindow)
    Assert-That (-not [FileMoverWin32]::HasTrayIcon($hiddenWindow)) "tray icon is gone after a simulated Explorer restart"
    [FileMoverWin32]::AnnounceTaskbarCreated($hiddenWindow)
    Assert-That (Wait-Until { [FileMoverWin32]::HasTrayIcon($hiddenWindow) }) "tray icon comes back when the taskbar is recreated"
    [FileMoverWin32]::ClickTrayIcon($hiddenWindow, $false)
    Assert-That (Wait-Until { $null -ne (Get-MainWindow) }) "click on the tray icon opens the window"
    Assert-That (@(Get-RuleItems $hiddenWindow)[0] -eq "Rule 1: $source -> $target (.zip)") "window shows the saved rule"

    [FileMoverWin32]::ClickTrayIcon($hiddenWindow, $true)
    Start-Sleep -Milliseconds 700
    [FileMoverWin32]::ChooseMenuItem($hiddenWindow, 2)
    Assert-That ($script:process.WaitForExit(5000)) "Quit in the tray menu ends the process"
    Assert-That ($script:process.ExitCode -eq 0) "process exits cleanly"

    Write-Host ""
    Write-Host "PASSED: $script:passed checks"
}
finally {
    Stop-FileMover
    Remove-ItemProperty $runKey -Name $autostartName -ErrorAction SilentlyContinue
    Remove-Item "HKCU:\Software\FileMover-$profileName" -Recurse -ErrorAction SilentlyContinue
    Remove-Item $workDir -Recurse -Force -ErrorAction SilentlyContinue
}
