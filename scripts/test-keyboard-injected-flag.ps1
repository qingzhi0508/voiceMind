$ErrorActionPreference = "Stop"

Add-Type @"
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Threading;

public static class KeyboardInjectedFlagTest {
    public const int WH_KEYBOARD_LL = 13;
    public const int WM_KEYDOWN = 0x0100;
    public const int WM_KEYUP = 0x0101;
    public const int WM_SYSKEYDOWN = 0x0104;
    public const int WM_SYSKEYUP = 0x0105;
    public const int INPUT_KEYBOARD = 1;
    public const ushort VK_RMENU = 0xA5;
    public const uint KEYEVENTF_EXTENDEDKEY = 0x0001;
    public const uint KEYEVENTF_KEYUP = 0x0002;
    public const uint KEYEVENTF_SCANCODE = 0x0008;
    public const uint LLKHF_EXTENDED = 0x01;
    public const uint LLKHF_INJECTED = 0x10;
    public const uint LLKHF_LOWER_IL_INJECTED = 0x02;
    public const uint LLKHF_UP = 0x80;

    public delegate IntPtr LowLevelKeyboardProc(int nCode, IntPtr wParam, IntPtr lParam);

    [StructLayout(LayoutKind.Sequential)]
    public struct KBDLLHOOKSTRUCT {
        public uint vkCode;
        public uint scanCode;
        public uint flags;
        public uint time;
        public UIntPtr dwExtraInfo;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct INPUT {
        public int type;
        public INPUTUNION u;
    }

    [StructLayout(LayoutKind.Explicit)]
    public struct INPUTUNION {
        [FieldOffset(0)]
        public MOUSEINPUT mi;
        [FieldOffset(0)]
        public KEYBDINPUT ki;
        [FieldOffset(0)]
        public HARDWAREINPUT hi;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct MOUSEINPUT {
        public int dx;
        public int dy;
        public uint mouseData;
        public uint dwFlags;
        public uint time;
        public UIntPtr dwExtraInfo;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct HARDWAREINPUT {
        public uint uMsg;
        public ushort wParamL;
        public ushort wParamH;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct KEYBDINPUT {
        public ushort wVk;
        public ushort wScan;
        public uint dwFlags;
        public uint time;
        public UIntPtr dwExtraInfo;
    }

    public class EventInfo {
        public int Message;
        public uint Vk;
        public uint Scan;
        public uint Flags;
        public override string ToString() {
            return String.Format("msg=0x{0:X} vk=0x{1:X} scan=0x{2:X} flags=0x{3:X} injected={4} lowerIL={5} extended={6} up={7}",
                Message, Vk, Scan, Flags,
                (Flags & LLKHF_INJECTED) != 0,
                (Flags & LLKHF_LOWER_IL_INJECTED) != 0,
                (Flags & LLKHF_EXTENDED) != 0,
                (Flags & LLKHF_UP) != 0);
        }
    }

    public static readonly List<EventInfo> Events = new List<EventInfo>();
    public static LowLevelKeyboardProc ProcRef = HookCallback;
    public static IntPtr Hook = IntPtr.Zero;

    [DllImport("user32.dll", SetLastError=true)]
    public static extern IntPtr SetWindowsHookEx(int idHook, LowLevelKeyboardProc lpfn, IntPtr hMod, uint dwThreadId);

    [DllImport("user32.dll", SetLastError=true)]
    public static extern bool UnhookWindowsHookEx(IntPtr hhk);

    [DllImport("user32.dll")]
    public static extern IntPtr CallNextHookEx(IntPtr hhk, int nCode, IntPtr wParam, IntPtr lParam);

    [DllImport("user32.dll", SetLastError=true)]
    public static extern uint SendInput(uint nInputs, INPUT[] pInputs, int cbSize);

    [DllImport("user32.dll")]
    public static extern void keybd_event(byte bVk, byte bScan, uint dwFlags, UIntPtr dwExtraInfo);

    public static IntPtr HookCallback(int nCode, IntPtr wParam, IntPtr lParam) {
        if (nCode >= 0) {
            var data = (KBDLLHOOKSTRUCT)Marshal.PtrToStructure(lParam, typeof(KBDLLHOOKSTRUCT));
            if (data.vkCode == VK_RMENU || data.scanCode == 0x38) {
                Events.Add(new EventInfo {
                    Message = wParam.ToInt32(),
                    Vk = data.vkCode,
                    Scan = data.scanCode,
                    Flags = data.flags
                });
            }
        }
        return CallNextHookEx(Hook, nCode, wParam, lParam);
    }

    public static void InstallHook() {
        Hook = SetWindowsHookEx(WH_KEYBOARD_LL, ProcRef, IntPtr.Zero, 0);
        if (Hook == IntPtr.Zero) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
    }

    public static void RemoveHook() {
        if (Hook != IntPtr.Zero) UnhookWindowsHookEx(Hook);
        Hook = IntPtr.Zero;
    }

    public static void ClearEvents() {
        Events.Clear();
    }

    public static void Pump(int ms) {
        var until = DateTime.UtcNow.AddMilliseconds(ms);
        while (DateTime.UtcNow < until) {
            System.Windows.Forms.Application.DoEvents();
            Thread.Sleep(10);
        }
    }

    public static uint LastSendInputResult = 0;
    public static int LastSendInputError = 0;

    public static uint SendOne(INPUT input) {
        LastSendInputResult = SendInput(1, new INPUT[] { input }, Marshal.SizeOf(typeof(INPUT)));
        LastSendInputError = Marshal.GetLastWin32Error();
        return LastSendInputResult;
    }

    public static string SendInputStatus() {
        return String.Format("SendInput result={0} lastError={1} inputSize={2}", LastSendInputResult, LastSendInputError, Marshal.SizeOf(typeof(INPUT)));
    }

    public static void SendInputScanHold(int holdMs) {
        INPUT down = new INPUT { type = INPUT_KEYBOARD, u = new INPUTUNION { ki = new KEYBDINPUT { wVk = 0, wScan = 0x38, dwFlags = KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY } } };
        INPUT up = new INPUT { type = INPUT_KEYBOARD, u = new INPUTUNION { ki = new KEYBDINPUT { wVk = 0, wScan = 0x38, dwFlags = KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP } } };
        SendOne(down);
        Pump(holdMs);
        SendOne(up);
    }

    public static void SendInputVkHold(int holdMs) {
        INPUT down = new INPUT { type = INPUT_KEYBOARD, u = new INPUTUNION { ki = new KEYBDINPUT { wVk = VK_RMENU, wScan = 0x38, dwFlags = KEYEVENTF_EXTENDEDKEY } } };
        INPUT up = new INPUT { type = INPUT_KEYBOARD, u = new INPUTUNION { ki = new KEYBDINPUT { wVk = VK_RMENU, wScan = 0x38, dwFlags = KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP } } };
        SendOne(down);
        Pump(holdMs);
        SendOne(up);
    }

    public static void KeybdEventHold(int holdMs) {
        keybd_event((byte)VK_RMENU, 0x38, KEYEVENTF_EXTENDEDKEY, UIntPtr.Zero);
        Pump(holdMs);
        keybd_event((byte)VK_RMENU, 0x38, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP, UIntPtr.Zero);
    }
}
"@ -ReferencedAssemblies System.Windows.Forms

function Show-Events($label) {
  Write-Host "`n[$label]"
  if ([KeyboardInjectedFlagTest]::Events.Count -eq 0) {
    Write-Host "  no right-alt events captured"
    return
  }
  foreach ($e in [KeyboardInjectedFlagTest]::Events) {
    Write-Host ("  {0}" -f $e.ToString())
  }
}

[KeyboardInjectedFlagTest]::InstallHook()
try {
  [KeyboardInjectedFlagTest]::Pump(200)

  [KeyboardInjectedFlagTest]::ClearEvents()
  [KeyboardInjectedFlagTest]::SendInputVkHold(300)
  [KeyboardInjectedFlagTest]::Pump(300)
  Write-Host ([KeyboardInjectedFlagTest]::SendInputStatus())
  Show-Events "SendInput VK_RMENU Right Alt"

  [KeyboardInjectedFlagTest]::ClearEvents()
  [KeyboardInjectedFlagTest]::SendInputScanHold(300)
  [KeyboardInjectedFlagTest]::Pump(300)
  Write-Host ([KeyboardInjectedFlagTest]::SendInputStatus())
  Show-Events "SendInput scan-code Right Alt"

  [KeyboardInjectedFlagTest]::ClearEvents()
  [KeyboardInjectedFlagTest]::KeybdEventHold(300)
  [KeyboardInjectedFlagTest]::Pump(300)
  Show-Events "keybd_event Right Alt"
} finally {
  [KeyboardInjectedFlagTest]::RemoveHook()
}
