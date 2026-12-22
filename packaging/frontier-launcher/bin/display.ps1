# The monitor's mode as Windows has it set (real pixels and refresh), for the launcher's and launch.ps1's
# auto-detection. The primary monitor is the one Windows' Display settings mark "Make this my main display"
# (Screen.PrimaryScreen), not the first one listed and not the graphics card's mode, which on a card with
# several monitors is any of them. $device: a monitor's device name (\\.\DISPLAY2, the launcher's Monitor
# option), or '' / 'primary' for the primary one. Returns @(width, height, hz), or $null.
function Get-DisplayMode([string]$device) {
    if (-not ('VeloDisplay.Mode' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
namespace VeloDisplay {
    public static class Mode {
        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        struct DEVMODE {
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dmDeviceName;
            public short dmSpecVersion, dmDriverVersion, dmSize, dmDriverExtra;
            public int dmFields;
            public int dmPositionX, dmPositionY, dmDisplayOrientation, dmDisplayFixedOutput;
            public short dmColor, dmDuplex, dmYResolution, dmTTOption, dmCollate;
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dmFormName;
            public short dmLogPixels;
            public int dmBitsPerPel, dmPelsWidth, dmPelsHeight, dmDisplayFlags, dmDisplayFrequency;
            public int dmICMMethod, dmICMIntent, dmMediaType, dmDitherType, dmReserved1, dmReserved2, dmPanningWidth, dmPanningHeight;
        }
        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        static extern bool EnumDisplaySettingsW(string device, int mode, ref DEVMODE dm);
        public static int[] Get(string device) {
            var dm = new DEVMODE();
            dm.dmSize = (short)Marshal.SizeOf(typeof(DEVMODE));
            if (!EnumDisplaySettingsW(device, -1, ref dm)) return null;
            return new int[] { dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency };
        }
    }
}
'@
    }
    if (-not $device -or $device -eq 'primary') {
        try { Add-Type -AssemblyName System.Windows.Forms } catch { }
        $device = try { [System.Windows.Forms.Screen]::PrimaryScreen.DeviceName } catch { $null }
    }
    if (-not $device) { return $null }
    $m = [VeloDisplay.Mode]::Get($device)
    if ($m -and $m[0] -gt 0) { , $m } else { $null }
}
