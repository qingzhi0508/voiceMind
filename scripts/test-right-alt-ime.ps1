$ErrorActionPreference = "Stop"

Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing

Add-Type @"
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public static class RightAltImeTest {
    public const int INPUT_KEYBOARD = 1;
    public const ushort VK_RMENU = 0xA5;
    public const uint KEYEVENTF_EXTENDEDKEY = 0x0001;
    public const uint KEYEVENTF_KEYUP = 0x0002;
    public const uint KEYEVENTF_SCANCODE = 0x0008;
    public const int SW_RESTORE = 9;

    [StructLayout(LayoutKind.Sequential)]
    public struct INPUT {
        public int type;
        public KEYBDINPUT ki;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct KEYBDINPUT {
        public ushort wVk;
        public ushort wScan;
        public uint dwFlags;
        public uint time;
        public UIntPtr dwExtraInfo;
    }

    public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
    public delegate bool EnumChildProc(IntPtr hWnd, IntPtr lParam);

    [DllImport("user32.dll", SetLastError=true)]
    public static extern uint SendInput(uint nInputs, INPUT[] pInputs, int cbSize);

    [DllImport("user32.dll")]
    public static extern void keybd_event(byte bVk, byte bScan, uint dwFlags, UIntPtr dwExtraInfo);

    [DllImport("user32.dll")]
    public static extern short GetAsyncKeyState(int vKey);

    [DllImport("user32.dll")]
    public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);

    [DllImport("user32.dll")]
    public static extern bool EnumChildWindows(IntPtr hWnd, EnumChildProc lpEnumFunc, IntPtr lParam);

    [DllImport("user32.dll")]
    public static extern bool IsWindowVisible(IntPtr hWnd);

    [DllImport("user32.dll")]
    public static extern int GetWindowText(IntPtr hWnd, StringBuilder lpString, int nMaxCount);

    [DllImport("user32.dll")]
    public static extern int GetClassName(IntPtr hWnd, StringBuilder lpClassName, int nMaxCount);

    [DllImport("user32.dll")]
    public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint processId);

    [DllImport("user32.dll")]
    public static extern IntPtr GetForegroundWindow();

    [DllImport("user32.dll")]
    public static extern IntPtr GetFocus();

    [DllImport("user32.dll")]
    public static extern IntPtr SetFocus(IntPtr hWnd);

    [DllImport("user32.dll")]
    public static extern bool SetForegroundWindow(IntPtr hWnd);

    [DllImport("user32.dll")]
    public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);

    [DllImport("kernel32.dll")]
    public static extern uint GetCurrentThreadId();

    [DllImport("user32.dll")]
    public static extern bool AttachThreadInput(uint idAttach, uint idAttachTo, bool fAttach);

    [DllImport("user32.dll")]
    public static extern IntPtr FindWindowEx(IntPtr hwndParent, IntPtr hwndChildAfter, string lpszClass, string lpszWindow);

    public class WindowInfo {
        public IntPtr Hwnd;
        public string Title;
        public string ClassName;
        public uint Pid;
        public override string ToString() {
            return String.Format("0x{0:X} pid={1} class={2} title={3}", Hwnd.ToInt64(), Pid, ClassName, Title);
        }
    }

    public static List<WindowInfo> SnapshotWindows() {
        var list = new List<WindowInfo>();
        EnumWindows((h, l) => {
            if (!IsWindowVisible(h)) return true;
            var title = new StringBuilder(512);
            var cls = new StringBuilder(256);
            GetWindowText(h, title, title.Capacity);
            GetClassName(h, cls, cls.Capacity);
            uint pid;
            GetWindowThreadProcessId(h, out pid);
            list.Add(new WindowInfo { Hwnd = h, Title = title.ToString(), ClassName = cls.ToString(), Pid = pid });
            return true;
        }, IntPtr.Zero);
        return list;
    }

    public static WindowInfo WindowInfoFor(IntPtr h) {
        var title = new StringBuilder(512);
        var cls = new StringBuilder(256);
        GetWindowText(h, title, title.Capacity);
        GetClassName(h, cls, cls.Capacity);
        uint pid;
        GetWindowThreadProcessId(h, out pid);
        return new WindowInfo { Hwnd = h, Title = title.ToString(), ClassName = cls.ToString(), Pid = pid };
    }

    public static WindowInfo ForegroundInfo() {
        return WindowInfoFor(GetForegroundWindow());
    }

    public static IntPtr FindVisibleWindowForProcess(uint pid) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            if (!IsWindowVisible(h)) return true;
            uint windowPid;
            GetWindowThreadProcessId(h, out windowPid);
            if (windowPid == pid) {
                found = h;
                return false;
            }
            return true;
        }, IntPtr.Zero);
        return found;
    }

    public static IntPtr FindFirstChildByClass(IntPtr parent, string className) {
        IntPtr found = IntPtr.Zero;
        EnumChildWindows(parent, (h, l) => {
            var cls = new StringBuilder(256);
            GetClassName(h, cls, cls.Capacity);
            if (String.Equals(cls.ToString(), className, StringComparison.OrdinalIgnoreCase)) {
                found = h;
                return false;
            }
            return true;
        }, IntPtr.Zero);
        return found;
    }

    public static bool ForceForegroundAndFocus(IntPtr main, IntPtr child) {
        ShowWindow(main, SW_RESTORE);
        uint targetThread;
        GetWindowThreadProcessId(main, out targetThread);
        uint currentThread = GetCurrentThreadId();
        AttachThreadInput(currentThread, targetThread, true);
        try {
            SetForegroundWindow(main);
            if (child != IntPtr.Zero) SetFocus(child);
        } finally {
            AttachThreadInput(currentThread, targetThread, false);
        }
        Thread.Sleep(350);
        return GetForegroundWindow() == main;
    }

    public static void SendInputVkHold(int holdMs) {
        INPUT down = new INPUT { type = INPUT_KEYBOARD, ki = new KEYBDINPUT { wVk = VK_RMENU, wScan = 0x38, dwFlags = KEYEVENTF_EXTENDEDKEY } };
        INPUT up = new INPUT { type = INPUT_KEYBOARD, ki = new KEYBDINPUT { wVk = VK_RMENU, wScan = 0x38, dwFlags = KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP } };
        SendInput(1, new INPUT[] { down }, Marshal.SizeOf(typeof(INPUT)));
        Thread.Sleep(holdMs);
        SendInput(1, new INPUT[] { up }, Marshal.SizeOf(typeof(INPUT)));
    }

    public static void SendInputScanHold(int holdMs, bool repeat) {
        INPUT down = new INPUT { type = INPUT_KEYBOARD, ki = new KEYBDINPUT { wVk = 0, wScan = 0x38, dwFlags = KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY } };
        INPUT up = new INPUT { type = INPUT_KEYBOARD, ki = new KEYBDINPUT { wVk = 0, wScan = 0x38, dwFlags = KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP } };
        SendInput(1, new INPUT[] { down }, Marshal.SizeOf(typeof(INPUT)));
        if (repeat) {
            int elapsed = 0;
            Thread.Sleep(280);
            elapsed += 280;
            while (elapsed < holdMs) {
                SendInput(1, new INPUT[] { down }, Marshal.SizeOf(typeof(INPUT)));
                Thread.Sleep(55);
                elapsed += 55;
            }
        } else {
            Thread.Sleep(holdMs);
        }
        SendInput(1, new INPUT[] { up }, Marshal.SizeOf(typeof(INPUT)));
    }

    public static void KeybdEventHold(int holdMs, bool repeat) {
        keybd_event((byte)VK_RMENU, 0x38, KEYEVENTF_EXTENDEDKEY, UIntPtr.Zero);
        if (repeat) {
            int elapsed = 0;
            Thread.Sleep(280);
            elapsed += 280;
            while (elapsed < holdMs) {
                keybd_event((byte)VK_RMENU, 0x38, KEYEVENTF_EXTENDEDKEY, UIntPtr.Zero);
                Thread.Sleep(55);
                elapsed += 55;
            }
        } else {
            Thread.Sleep(holdMs);
        }
        keybd_event((byte)VK_RMENU, 0x38, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP, UIntPtr.Zero);
    }

    public static bool IsRightAltDown() {
        return (GetAsyncKeyState(VK_RMENU) & unchecked((short)0x8000)) != 0;
    }
}
"@

function Get-ProcName($processIdValue) {
  try { return (Get-Process -Id $processIdValue -ErrorAction Stop).ProcessName } catch { return "" }
}

function Get-InterestingWindows($windows) {
  $windows | Where-Object {
    $_.Title -match "WeChat|Voice|Input|IME|微信|语音|输入|录音|听写|WeType" -or
    $_.ClassName -match "Wechat|WeChat|IME|Input|Popup|Qt|Chrome_WidgetWin|Flutter|Notepad|Edit"
  }
}

function Show-Windows($label, $windows) {
  Write-Host "`n[$label]"
  $items = @(Get-InterestingWindows $windows)
  if ($items.Count -eq 0) {
    Write-Host "  none"
    return
  }
  foreach ($w in $items) {
    Write-Host ("  {0} process={1}" -f $w.ToString(), (Get-ProcName $w.Pid))
  }
}

function Start-TestNotepad {
  $proc = Start-Process -FilePath notepad.exe -PassThru
  $deadline = (Get-Date).AddSeconds(5)
  $main = [IntPtr]::Zero
  while ((Get-Date) -lt $deadline -and $main -eq [IntPtr]::Zero) {
    Start-Sleep -Milliseconds 100
    $proc.Refresh()
    if ($proc.MainWindowHandle -ne 0) {
      $main = $proc.MainWindowHandle
    } else {
      $main = [RightAltImeTest]::FindVisibleWindowForProcess([uint32]$proc.Id)
    }
  }
  if ($main -eq [IntPtr]::Zero) {
    throw "Notepad did not create a main window."
  }
  $edit = [RightAltImeTest]::FindFirstChildByClass($main, "Edit")
  $ok = [RightAltImeTest]::ForceForegroundAndFocus($main, $edit)
  Write-Host ("notepad hwnd=0x{0:X} edit=0x{1:X} foreground_ok={2}" -f $main.ToInt64(), $edit.ToInt64(), $ok)
  return @{ Process = $proc; Main = $main; Edit = $edit }
}

function Start-TestInputWindow {
  try {
    return Start-TestNotepad
  } catch {
    Write-Host ("Notepad focus target unavailable: {0}" -f $_.Exception.Message)
    Write-Host "Falling back to an in-process WinForms text box."
  }

  $form = New-Object System.Windows.Forms.Form
  $form.Text = "VoiceMind RightAlt IME Test"
  $form.Width = 900
  $form.Height = 260
  $form.TopMost = $true
  $box = New-Object System.Windows.Forms.TextBox
  $box.Multiline = $true
  $box.Dock = "Fill"
  $box.Font = New-Object System.Drawing.Font("Segoe UI", 14)
  $box.Text = "VoiceMind Right Alt IME focus target"
  $form.Controls.Add($box)
  $form.Show()
  $form.Activate()
  $box.Focus()
  for ($i = 0; $i -lt 20; $i++) {
    [System.Windows.Forms.Application]::DoEvents()
    Start-Sleep -Milliseconds 50
  }
  $ok = [RightAltImeTest]::ForceForegroundAndFocus($form.Handle, $box.Handle)
  Write-Host ("winforms hwnd=0x{0:X} edit=0x{1:X} foreground_ok={2}" -f $form.Handle.ToInt64(), $box.Handle.ToInt64(), $ok)
  return @{ Process = $null; Main = $form.Handle; Edit = $box.Handle; Form = $form }
}

function Invoke-MethodTest($name, [scriptblock]$send, $notepadInfo) {
  Write-Host "`n===== $name ====="
  [void][RightAltImeTest]::ForceForegroundAndFocus($notepadInfo.Main, $notepadInfo.Edit)

  $before = [RightAltImeTest]::SnapshotWindows()
  Show-Windows "before" $before
  $fgBefore = [RightAltImeTest]::ForegroundInfo()
  Write-Host ("foreground before: {0} process={1}" -f $fgBefore.ToString(), (Get-ProcName $fgBefore.Pid))

  & $send
  Start-Sleep -Milliseconds 1200

  $after = [RightAltImeTest]::SnapshotWindows()
  Show-Windows "after" $after
  $fgAfter = [RightAltImeTest]::ForegroundInfo()
  Write-Host ("foreground after:  {0} process={1}" -f $fgAfter.ToString(), (Get-ProcName $fgAfter.Pid))
  Write-Host ("right alt down after release: {0}" -f ([RightAltImeTest]::IsRightAltDown()))

  $beforeKeys = @{}
  foreach ($w in $before) { $beforeKeys[$w.Hwnd.ToInt64()] = $true }
  $new = @($after | Where-Object { -not $beforeKeys.ContainsKey($_.Hwnd.ToInt64()) })
  if ($new.Count -gt 0) {
    Write-Host "new visible windows:"
    foreach ($w in $new) {
      Write-Host ("  {0} process={1}" -f $w.ToString(), (Get-ProcName $w.Pid))
    }
  } else {
    Write-Host "new visible windows: none"
  }
}

Write-Host "This test opens Notepad, forces focus into its edit control, then tries four Right Alt hold injection methods."
Write-Host "Please keep WeChat Input Method active for Notepad before or during the test if Windows does not select it automatically."

$notepadInfo = Start-TestInputWindow
try {
  Start-Sleep -Milliseconds 1000
  Invoke-MethodTest "SendInput VK_RMENU extended hold 1800ms" { [RightAltImeTest]::SendInputVkHold(1800) } $notepadInfo
  Invoke-MethodTest "SendInput scan-code right Alt hold 1800ms" { [RightAltImeTest]::SendInputScanHold(1800, $false) } $notepadInfo
  Invoke-MethodTest "SendInput scan-code right Alt hold+repeat 1800ms" { [RightAltImeTest]::SendInputScanHold(1800, $true) } $notepadInfo
  Invoke-MethodTest "keybd_event right Alt hold+repeat 1800ms" { [RightAltImeTest]::KeybdEventHold(1800, $true) } $notepadInfo
} finally {
  try {
    if ($notepadInfo.Form) {
      $notepadInfo.Form.Close()
    } elseif ($notepadInfo.Process) {
      $notepadInfo.Process.CloseMainWindow() | Out-Null
    }
  } catch {}
}
