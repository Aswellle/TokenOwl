param(
    [Parameter(Mandatory = $true)][int]$ProcessId,
    [Parameter(Mandatory = $true)][ValidateSet("open", "cancel")][string]$Action,
    [string]$Path
)

# Answers the common item dialog (class #32770) owned by the app's own process
# with plain window messages: "open" sets the file-name box to $Path and
# presses Open, "cancel" presses Cancel. Nothing here takes focus or sends
# keystrokes, so the developer's foreground window is left alone, and only a
# dialog that belongs to the test's isolated process is ever touched.

Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public static class TokenOwlDialog {
    public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc callback, IntPtr lParam);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint processId);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr hWnd, StringBuilder text, int count);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string className, string title);
    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr dialog, int id);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr SendMessage(IntPtr hWnd, uint message, IntPtr wParam, string lParam);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hWnd, uint message, IntPtr wParam, IntPtr lParam);
    [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr hWnd);
}
"@

function Find-Dialog {
    $script:found = [IntPtr]::Zero
    $callback = [TokenOwlDialog+EnumWindowsProc]{
        param([IntPtr]$handle, [IntPtr]$lParam)
        $owner = 0
        [void][TokenOwlDialog]::GetWindowThreadProcessId($handle, [ref]$owner)
        if ($owner -eq $ProcessId) {
            $class = New-Object System.Text.StringBuilder 64
            [void][TokenOwlDialog]::GetClassName($handle, $class, 64)
            if ($class.ToString() -eq "#32770") {
                $script:found = $handle
                return $false
            }
        }
        return $true
    }
    $deadline = (Get-Date).AddSeconds(20)
    while ((Get-Date) -lt $deadline) {
        [void][TokenOwlDialog]::EnumWindows($callback, [IntPtr]::Zero)
        if ($script:found -ne [IntPtr]::Zero) { return $script:found }
        Start-Sleep -Milliseconds 200
    }
    return [IntPtr]::Zero
}

$dialog = Find-Dialog
if ($dialog -eq [IntPtr]::Zero) {
    '{"ok":false,"reason":"dialog not found"}'
    exit 0
}

# The dialog builds its controls right after the window appears.
$deadline = (Get-Date).AddSeconds(10)
do {
    $combo = [TokenOwlDialog]::FindWindowEx($dialog, [IntPtr]::Zero, "ComboBoxEx32", $null)
    if ($combo -ne [IntPtr]::Zero) { break }
    Start-Sleep -Milliseconds 200
} while ((Get-Date) -lt $deadline)

if ($Action -eq "open") {
    # File-name box: ComboBoxEx32 > ComboBox > Edit, each the first child of
    # the previous one.
    $list = [TokenOwlDialog]::FindWindowEx($combo, [IntPtr]::Zero, "ComboBox", $null)
    $edit = [TokenOwlDialog]::FindWindowEx($list, [IntPtr]::Zero, "Edit", $null)
    if ($edit -eq [IntPtr]::Zero) {
        '{"ok":false,"reason":"file name box not found"}'
        exit 0
    }
    [void][TokenOwlDialog]::SendMessage($edit, 0x000C, [IntPtr]::Zero, $Path)
    $buttonId = 1
} else {
    $buttonId = 2
}

# WM_COMMAND with the button's id and BN_CLICKED (0) is what the button
# itself posts when clicked; it needs neither focus nor an active window.
$button = [TokenOwlDialog]::GetDlgItem($dialog, $buttonId)
if ($button -eq [IntPtr]::Zero) {
    '{"ok":false,"reason":"button not found"}'
    exit 0
}
[void][TokenOwlDialog]::PostMessage($dialog, 0x0111, [IntPtr]$buttonId, $button)

$deadline = (Get-Date).AddSeconds(15)
while ((Get-Date) -lt $deadline -and [TokenOwlDialog]::IsWindow($dialog)) {
    Start-Sleep -Milliseconds 200
}
if ([TokenOwlDialog]::IsWindow($dialog)) {
    '{"ok":false,"reason":"dialog stayed open"}'
    exit 0
}
'{"ok":true}'
