<#
.SYNOPSIS
    Grant or revoke Windows "Lock pages in memory" (SeLockMemoryPrivilege) for 2 MB Large Pages.
.DESCRIPTION
    Calls Win32 Local Security Authority APIs directly (LsaOpenPolicy + LsaAddAccountRights /
    LsaRemoveAccountRights) on the current user's validated SID with zero temporary files.
    Resolves the non-elevated caller's SID before triggering UAC so standard users elevating
    with a separate Administrator account still receive the privilege.
.PARAMETER UserSid
    Optional explicit Windows SID (e.g. S-1-5-21-...-1001). Defaults to the current user's SID.
.PARAMETER Revoke
    Remove SeLockMemoryPrivilege from the user's SID instead of adding it.
.PARAMETER ElevatedChild
    Internal switch passed during self-elevation so errors pause before the elevated window closes.
#>
[CmdletBinding()]
param(
    [string]$UserSid,
    [switch]$Revoke,
    [switch]$ElevatedChild
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Test-ValidSid {
    param([Parameter(Mandatory)][string]$Sid)
    return ($Sid.Length -le 184) -and ($Sid -cmatch '^S-1-[0-9]+(-[0-9]+)*$')
}

function Wait-IfElevatedChild {
    if ($ElevatedChild -and [Environment]::UserInteractive) {
        try {
            if (-not [Console]::IsInputRedirected) {
                Write-Host ''
                Read-Host 'Press Enter to close this window' | Out-Null
            }
        } catch {
            # Non-interactive host without a console handle.
        }
    }
}

try {
    # 1. Resolve the real (non-elevated) user SID BEFORE triggering UAC.
    if ([string]::IsNullOrWhiteSpace($UserSid)) {
        $UserSid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    }
    $UserSid = $UserSid.Trim()
    if (-not (Test-ValidSid -Sid $UserSid)) {
        throw "Invalid Windows SID '$UserSid'. Expected format S-1-5-21-..."
    }

    # 2. Self-elevate via UAC while preserving -UserSid and -Revoke.
    $principal = New-Object System.Security.Principal.WindowsPrincipal(
        [System.Security.Principal.WindowsIdentity]::GetCurrent()
    )
    if (-not $principal.IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)) {
        if ([string]::IsNullOrWhiteSpace($PSCommandPath)) {
            throw 'Run this script from a saved .ps1 file so it can elevate cleanly.'
        }
        $exe = (Get-Process -Id $PID).Path
        $quotedScript = '"' + ($PSCommandPath -replace '"', '\"') + '"'
        $argList = @(
            '-NoProfile',
            '-ExecutionPolicy', 'Bypass',
            '-File', $quotedScript,
            '-UserSid', $UserSid,
            '-ElevatedChild'
        )
        if ($Revoke) {
            $argList += '-Revoke'
        }
        try {
            $proc = Start-Process -FilePath $exe -Verb RunAs -ArgumentList $argList -Wait -PassThru
        } catch {
            # Windows PowerShell 5.1 wraps Win32Exception in InvalidOperationException;
            # PowerShell 7 throws Win32Exception directly. Check both.
            $nativeCode = $null
            if ($_.Exception -is [System.ComponentModel.Win32Exception]) {
                $nativeCode = $_.Exception.NativeErrorCode
            } elseif ($null -ne $_.Exception.InnerException -and $_.Exception.InnerException -is [System.ComponentModel.Win32Exception]) {
                $nativeCode = $_.Exception.InnerException.NativeErrorCode
            }
            if ($nativeCode -eq 1223) {
                Write-Host 'Canceled - no system changes made.'
                exit 1223
            }
            throw
        }
        exit $proc.ExitCode
    }

    # 3. Direct Win32 LSA API call (additive by construction, zero temp files).
    $lsaTypeDef = @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;

public static class VeloLsaRights
{
    private const uint POLICY_CREATE_ACCOUNT = 0x00000010;
    private const uint POLICY_LOOKUP_NAMES = 0x00000800;

    [StructLayout(LayoutKind.Sequential)]
    private struct LSA_OBJECT_ATTRIBUTES
    {
        public uint Length;
        public IntPtr RootDirectory;
        public IntPtr ObjectName;
        public uint Attributes;
        public IntPtr SecurityDescriptor;
        public IntPtr SecurityQualityOfService;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct LSA_UNICODE_STRING
    {
        public ushort Length;
        public ushort MaximumLength;
        public IntPtr Buffer;
    }

    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool ConvertStringSidToSidW(string stringSid, out IntPtr sid);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr LocalFree(IntPtr hMem);

    [DllImport("advapi32.dll")]
    private static extern uint LsaOpenPolicy(
        IntPtr systemName,
        ref LSA_OBJECT_ATTRIBUTES objectAttributes,
        uint desiredAccess,
        out IntPtr policyHandle
    );

    [DllImport("advapi32.dll")]
    private static extern uint LsaAddAccountRights(
        IntPtr policyHandle,
        IntPtr accountSid,
        LSA_UNICODE_STRING[] userRights,
        uint countOfRights
    );

    [DllImport("advapi32.dll")]
    private static extern uint LsaRemoveAccountRights(
        IntPtr policyHandle,
        IntPtr accountSid,
        [MarshalAs(UnmanagedType.U1)] bool allRights,
        LSA_UNICODE_STRING[] userRights,
        uint countOfRights
    );

    [DllImport("advapi32.dll")]
    private static extern uint LsaClose(IntPtr objectHandle);

    [DllImport("advapi32.dll")]
    private static extern uint LsaNtStatusToWinError(uint status);

    public static void SetLockMemoryPrivilege(string sidString, bool revoke)
    {
        IntPtr sidPtr = IntPtr.Zero;
        IntPtr policyHandle = IntPtr.Zero;
        IntPtr privBuffer = IntPtr.Zero;
        try
        {
            if (!ConvertStringSidToSidW(sidString, out sidPtr) || sidPtr == IntPtr.Zero)
            {
                throw new Win32Exception(Marshal.GetLastWin32Error());
            }

            LSA_OBJECT_ATTRIBUTES attrs = new LSA_OBJECT_ATTRIBUTES();
            attrs.Length = (uint)Marshal.SizeOf(typeof(LSA_OBJECT_ATTRIBUTES));
            uint openStatus = LsaOpenPolicy(
                IntPtr.Zero,
                ref attrs,
                POLICY_CREATE_ACCOUNT | POLICY_LOOKUP_NAMES,
                out policyHandle
            );
            uint openWinErr = LsaNtStatusToWinError(openStatus);
            if (openWinErr != 0)
            {
                throw new Win32Exception((int)openWinErr);
            }

            const string privName = "SeLockMemoryPrivilege";
            privBuffer = Marshal.StringToHGlobalUni(privName);
            LSA_UNICODE_STRING[] rights = new LSA_UNICODE_STRING[1];
            rights[0].Buffer = privBuffer;
            rights[0].Length = (ushort)(privName.Length * 2);
            rights[0].MaximumLength = (ushort)((privName.Length + 1) * 2);

            uint opStatus = revoke
                ? LsaRemoveAccountRights(policyHandle, sidPtr, false, rights, 1)
                : LsaAddAccountRights(policyHandle, sidPtr, rights, 1);
            uint opWinErr = LsaNtStatusToWinError(opStatus);
            if (opWinErr != 0)
            {
                throw new Win32Exception((int)opWinErr);
            }
        }
        finally
        {
            if (privBuffer != IntPtr.Zero)
            {
                Marshal.FreeHGlobal(privBuffer);
            }
            if (policyHandle != IntPtr.Zero)
            {
                LsaClose(policyHandle);
            }
            if (sidPtr != IntPtr.Zero)
            {
                LocalFree(sidPtr);
            }
        }
    }
}
'@

    if (-not ('VeloLsaRights' -as [type])) {
        Add-Type -TypeDefinition $lsaTypeDef -Language CSharp
    }

    [VeloLsaRights]::SetLockMemoryPrivilege($UserSid, [bool]$Revoke)

    if ($Revoke) {
        Write-Host "Removed SeLockMemoryPrivilege for $UserSid."
        Write-Host 'Sign out or reboot Windows once for the change to take effect.'
    } else {
        Write-Host "Granted SeLockMemoryPrivilege ('Lock pages in memory') to $UserSid."
        Write-Host 'Sign out or reboot Windows once to activate 2 MB Large Pages.'
        Write-Host 'Note: On local Administrator accounts with default UAC ON, Windows strips'
        Write-Host 'Lock Pages in Memory from non-elevated tokens. Launch as Administrator'
        Write-Host 'after rebooting (or use a standard Windows user account for automatic 2 MB pages).'
    }
    Wait-IfElevatedChild
    exit 0
} catch {
    [Console]::Error.WriteLine("ERROR: $($_.Exception.Message)")
    Wait-IfElevatedChild
    exit 1
}
