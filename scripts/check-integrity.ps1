$ErrorActionPreference = "Stop"

Add-Type @"
using System;
using System.Runtime.InteropServices;

public static class IntegrityProbe {
    public const UInt32 TOKEN_QUERY = 0x0008;
    public const int TokenIntegrityLevel = 25;

    [StructLayout(LayoutKind.Sequential)]
    public struct TOKEN_MANDATORY_LABEL {
        public SID_AND_ATTRIBUTES Label;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct SID_AND_ATTRIBUTES {
        public IntPtr Sid;
        public UInt32 Attributes;
    }

    [DllImport("advapi32.dll", SetLastError=true)]
    public static extern bool OpenProcessToken(IntPtr ProcessHandle, UInt32 DesiredAccess, out IntPtr TokenHandle);

    [DllImport("advapi32.dll", SetLastError=true)]
    public static extern bool GetTokenInformation(IntPtr TokenHandle, int TokenInformationClass, IntPtr TokenInformation, int TokenInformationLength, out int ReturnLength);

    [DllImport("advapi32.dll", SetLastError=true)]
    public static extern IntPtr GetSidSubAuthority(IntPtr pSid, UInt32 nSubAuthority);

    [DllImport("advapi32.dll", SetLastError=true)]
    public static extern IntPtr GetSidSubAuthorityCount(IntPtr pSid);

    [DllImport("kernel32.dll")]
    public static extern bool CloseHandle(IntPtr hObject);

    public static int GetIntegrityRid(IntPtr processHandle) {
        IntPtr token;
        if (!OpenProcessToken(processHandle, TOKEN_QUERY, out token)) return -1;
        try {
            int len = 0;
            GetTokenInformation(token, TokenIntegrityLevel, IntPtr.Zero, 0, out len);
            IntPtr buffer = Marshal.AllocHGlobal(len);
            try {
                if (!GetTokenInformation(token, TokenIntegrityLevel, buffer, len, out len)) return -1;
                TOKEN_MANDATORY_LABEL tml = (TOKEN_MANDATORY_LABEL)Marshal.PtrToStructure(buffer, typeof(TOKEN_MANDATORY_LABEL));
                IntPtr countPtr = GetSidSubAuthorityCount(tml.Label.Sid);
                int count = Marshal.ReadByte(countPtr);
                IntPtr ridPtr = GetSidSubAuthority(tml.Label.Sid, (UInt32)(count - 1));
                return Marshal.ReadInt32(ridPtr);
            } finally {
                Marshal.FreeHGlobal(buffer);
            }
        } finally {
            CloseHandle(token);
        }
    }
}
"@

function Label-Integrity($rid) {
  if ($rid -ge 0x3000) { return "High/Admin" }
  if ($rid -ge 0x2000) { return "Medium" }
  if ($rid -ge 0x1000) { return "Low" }
  return "Unknown"
}

Get-Process |
  Where-Object { $_.ProcessName -match 'voicemind|phpstorm64|Code|chrome|Weixin|WeChatAppEx|WindowsTerminal|powershell|Codex' } |
  Sort-Object ProcessName, Id |
  ForEach-Object {
    try {
      $rid = [IntegrityProbe]::GetIntegrityRid($_.Handle)
      [PSCustomObject]@{
        ProcessName = $_.ProcessName
        Id = $_.Id
        Integrity = Label-Integrity $rid
        Rid = ('0x{0:X}' -f $rid)
        Title = $_.MainWindowTitle
        Path = $_.Path
      }
    } catch {
      [PSCustomObject]@{
        ProcessName = $_.ProcessName
        Id = $_.Id
        Integrity = "Error"
        Rid = ""
        Title = $_.MainWindowTitle
        Path = $_.Path
      }
    }
  } | Format-Table -AutoSize
