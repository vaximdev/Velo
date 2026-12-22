# The launcher: setup (game folder, NVIDIA Streamline, NVIDIA driver settings), every option of
# options.ini as choices, the mouse and keyboard keys of bindings.ini beside the controller's layout,
# then starts the game as series-x.cmd or series-s.cmd would. Started by launcher.cmd.
# Everything it changes is written to options.ini (its comments are kept) and bindings.ini, so the .cmd
# files and the window always agree.
param([string]$Root = (Split-Path -Parent $PSScriptRoot), [switch]$NoStart, [switch]$KeepConsole, [switch]$Hub, [string]$At = '')
# -Hub: the shared launcher (tracks.ps1, Sync-Hub), on the active track's install; its scripts are the hub's
# copy, the install's own files (velo.exe, options.ini, plugins...) are $Bin's.
if ($Hub) {
    . (Join-Path $PSScriptRoot 'tracks.ps1')
    $activeTrack = Get-ActiveTrack
    if (-not $activeTrack) {
        Add-Type -AssemblyName System.Windows.Forms
        [void][System.Windows.Forms.MessageBox]::Show("No velo install was found. Start launcher.cmd in the folder of an install once: it makes this launcher work on it.", 'velo', 'OK', 'Information')
        exit
    }
    $Root = Get-TrackFolder $activeTrack
}
$Bin = Join-Path $Root 'bin'
$ErrorActionPreference = 'Stop'
# No progress records: Windows PowerShell shows them as a "Copying..." window over the launcher and is many
# times slower with them (Expand-Archive reports every file; Invoke-WebRequest every block).
$ProgressPreference = 'SilentlyContinue'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
# An error that stops the launcher is shown in a message, not lost with the hidden console.
trap {
    # (And in logs\launcher-error.txt, for a report.)
    try { $logDir = Join-Path $Root 'logs'; New-Item -ItemType Directory -Force $logDir | Out-Null; Set-Content -LiteralPath (Join-Path $logDir 'launcher-error.txt') -Value @((Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $_.Exception.Message, $_.InvocationInfo.PositionMessage, $_.ScriptStackTrace) } catch { }
    try { [void][System.Windows.Forms.MessageBox]::Show("The launcher stopped: $($_.Exception.Message)`r`n`r`n$($_.InvocationInfo.PositionMessage)", 'velo launcher', 'OK', 'Error') } catch { }
    break
}
# An error inside a button, timer or other window event: Windows Forms showed .NET's own "Unhandled exception"
# box (in the player's language, without the script line), so a report could not say where. Now it is written to
# logs\launcher-error.txt with the line, said once in a message, and the launcher keeps going.
$script:eventErrorsShown = @{}
try { [System.Windows.Forms.Application]::SetUnhandledExceptionMode([System.Windows.Forms.UnhandledExceptionMode]::CatchException) } catch { }
[System.Windows.Forms.Application]::add_ThreadException({
    param($sender, $e)
    $ex = $e.Exception
    $where = ''
    try { if ($ex.ErrorRecord -and $ex.ErrorRecord.InvocationInfo) { $where = $ex.ErrorRecord.InvocationInfo.PositionMessage } } catch { }
    if (-not $where) { try { $where = $ex.StackTrace } catch { } }
    try {
        $logDir = Join-Path $Root 'logs'; New-Item -ItemType Directory -Force $logDir | Out-Null
        Add-Content -LiteralPath (Join-Path $logDir 'launcher-error.txt') -Value @("$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss') (window event, the launcher went on)", $ex.Message, $where, '')
    } catch { }
    $key = "$($ex.Message)|$where"
    if (-not $script:eventErrorsShown.ContainsKey($key)) {
        $script:eventErrorsShown[$key] = $true
        try { [void][System.Windows.Forms.MessageBox]::Show("Something in the launcher went wrong (it keeps running): $($ex.Message)`r`n`r`n$where`r`n`r`nWritten to logs\launcher-error.txt: please send it with a report.", 'velo launcher', 'OK', 'Warning') } catch { }
    }
})
# The console this runs in is hidden here, not by `-WindowStyle Hidden` in launcher.cmd: Windows
# hands that "hidden" to the first window the process shows, which could be this window.
Add-Type -Namespace VeloLauncher -Name Native -MemberDefinition @'
[DllImport("kernel32.dll")] public static extern System.IntPtr GetConsoleWindow();
[DllImport("user32.dll")] public static extern bool ShowWindow(System.IntPtr window, int show);
[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
[DllImport("uxtheme.dll", CharSet = CharSet.Unicode)] public static extern int SetWindowTheme(System.IntPtr window, string app, string idList);
[DllImport("user32.dll", EntryPoint = "GetWindowLongW")] public static extern int GetWindowLong(System.IntPtr window, int index);
[DllImport("user32.dll", EntryPoint = "SetWindowLongW")] public static extern int SetWindowLong(System.IntPtr window, int index, int value);
[DllImport("dwmapi.dll")] public static extern int DwmSetWindowAttribute(System.IntPtr window, int attribute, ref int value, int size);
[DllImport("user32.dll")] public static extern bool DestroyIcon(System.IntPtr icon);
'@
# Windows' dark scrollbar theme on a scrolling panel, where Windows gives it (they were white on the dark launcher;
# seen 10 Dec). uxtheme's undocumented ordinals (SetPreferredAppMode #135, AllowDarkModeForWindow #133) that forced
# it everywhere are gone: imports by ordinal made Kaspersky take launcher.ps1 for a trojan (RC9, 11 Dec).
function Set-DarkScroll($control) {
    $control.Add_HandleCreated({ try { [void][VeloLauncher.Native]::SetWindowTheme($this.Handle, 'DarkMode_Explorer', $null) } catch { } })
}
# The window's icon and title bar (11 Dec): an icon of our own drawing (a sunset over the sea with a palm, after
# the game's setting; no artwork of the game's), and the title bar in the launcher's purple (Windows 11's caption
# colour, DWMWA_CAPTION_COLOR 35, its text DWMWA_TEXT_COLOR 36; Windows 10 keeps its own bar).
function New-LauncherIcon {
    $bmp = New-Object System.Drawing.Bitmap(64, 64)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = 'AntiAlias'
    $g.Clear([System.Drawing.Color]::Transparent)
    $box = New-Object System.Drawing.Drawing2D.GraphicsPath
    $r = 14; $box.AddArc(0, 0, $r, $r, 180, 90); $box.AddArc(63 - $r, 0, $r, $r, 270, 90); $box.AddArc(63 - $r, 63 - $r, $r, $r, 0, 90); $box.AddArc(0, 63 - $r, $r, $r, 90, 90); $box.CloseFigure()
    $sky = New-Object System.Drawing.Drawing2D.LinearGradientBrush((New-Object System.Drawing.Rectangle(0, 0, 64, 64)), [System.Drawing.Color]::FromArgb(58, 18, 92), [System.Drawing.Color]::FromArgb(255, 70, 150), 90.0)
    $g.FillPath($sky, $box)
    $g.SetClip($box)
    $sun = New-Object System.Drawing.Drawing2D.LinearGradientBrush((New-Object System.Drawing.Rectangle(14, 12, 36, 36)), [System.Drawing.Color]::FromArgb(255, 214, 92), [System.Drawing.Color]::FromArgb(255, 92, 120), 90.0)
    $g.FillEllipse($sun, 14, 12, 36, 36)
    $band = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 70, 150))
    foreach ($y in 32, 37, 41, 44) { $g.FillRectangle($band, 12, $y, 40, [Math]::Max(1, ($y - 30) / 4)) }
    $sea = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(40, 14, 70))
    $g.FillRectangle($sea, 0, 46, 64, 18)
    $dark = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(20, 6, 30))
    $pen = New-Object System.Drawing.Pen($dark, 3.2); $pen.StartCap = 'Round'; $pen.EndCap = 'Round'
    $g.DrawBezier($pen, 46, 62, 47, 48, 44, 34, 40, 22)
    foreach ($leaf in @(@(40,22, 30,16, 22,20, 18,28), @(40,22, 33,12, 26,8, 20,10), @(40,22, 46,12, 54,12, 60,18), @(40,22, 50,18, 58,24, 60,32), @(40,22, 40,12, 44,6, 50,4))) {
        $lp = New-Object System.Drawing.Pen($dark, 2.6); $lp.StartCap = 'Round'; $lp.EndCap = 'Triangle'
        $g.DrawBezier($lp, $leaf[0], $leaf[1], $leaf[2], $leaf[3], $leaf[4], $leaf[5], $leaf[6], $leaf[7]); $lp.Dispose()
    }
    $g.Dispose()
    $h = $bmp.GetHicon()
    $icon = ([System.Drawing.Icon]::FromHandle($h)).Clone()
    [void][VeloLauncher.Native]::DestroyIcon($h)
    $bmp.Dispose()
    $icon
}
function Set-VeloWindow($window) {
    if ($script:launcherIcon) { $window.Icon = $script:launcherIcon }
    $window.Add_HandleCreated({
        try {
            $caption = 0x601840   # COLORREF 0x00BBGGRR: RGB(64, 24, 96), the launcher's purple
            $text = 0xF8F0FA
            [void][VeloLauncher.Native]::DwmSetWindowAttribute($this.Handle, 35, [ref]$caption, 4)
            [void][VeloLauncher.Native]::DwmSetWindowAttribute($this.Handle, 36, [ref]$text, 4)
        } catch { }
    })
}
if (-not $KeepConsole) { [void][VeloLauncher.Native]::ShowWindow([VeloLauncher.Native]::GetConsoleWindow(), 0) }
# Sharp at any Windows scaling: the window is sized by the launcher itself (Set-UiScale), not stretched by Windows.
try { [void][VeloLauncher.Native]::SetProcessDPIAware() } catch { }
# The icon after the DPI call: drawing it starts GDI+, and GDI+ started before it made the window's scale wrong.
$script:launcherIcon = try { New-LauncherIcon } catch { $null }
# A controller's buttons and sticks (XInput), for moving around the window with a pad (the pad block below).
Add-Type -Namespace VeloLauncher -Name PadApi -MemberDefinition @'
[StructLayout(LayoutKind.Sequential)] public struct State { public uint Packet; public ushort Buttons; public byte LT; public byte RT; public short LX; public short LY; public short RX; public short RY; }
[DllImport("xinput1_4.dll", EntryPoint = "XInputGetState")] static extern uint Get14(uint index, out State state);
[DllImport("xinput9_1_0.dll", EntryPoint = "XInputGetState")] static extern uint Get91(uint index, out State state);
static int which = 0;
// The first connected pad's state; false with none (or no XInput on this PC).
public static bool Read(out State state) {
    state = new State();
    for (uint i = 0; i < 4; i++) {
        uint r;
        try {
            if (which == 0) r = Get14(i, out state); else if (which == 1) r = Get91(i, out state); else return false;
        } catch (System.DllNotFoundException) { which++; return false; } catch (System.EntryPointNotFoundException) { which++; return false; }
        if (r == 0) return true;
    }
    return false;
}
'@
# The launcher's colours: dark panels, one accent for what has focus and what is chosen.
# Dusk neon palette: deep plum, neon pink, sunset orange, sea teal.
$Theme = @{
    Back       = [System.Drawing.Color]::FromArgb(16, 10, 24)
    Panel      = [System.Drawing.Color]::FromArgb(27, 16, 38)
    Field      = [System.Drawing.Color]::FromArgb(40, 25, 55)
    FieldHover = [System.Drawing.Color]::FromArgb(62, 37, 82)
    Focus      = [System.Drawing.Color]::FromArgb(118, 30, 96)
    Border     = [System.Drawing.Color]::FromArgb(88, 56, 110)
    Text       = [System.Drawing.Color]::FromArgb(250, 240, 248)
    Muted      = [System.Drawing.Color]::FromArgb(196, 170, 206)
    Heading    = [System.Drawing.Color]::FromArgb(255, 150, 92)
    Accent     = [System.Drawing.Color]::FromArgb(255, 46, 140)
    AccentHover = [System.Drawing.Color]::FromArgb(255, 102, 172)
    AccentDim  = [System.Drawing.Color]::FromArgb(104, 28, 86)
    Warn       = [System.Drawing.Color]::FromArgb(255, 108, 96)
    Good       = [System.Drawing.Color]::FromArgb(64, 222, 200)
}
# The display face: Bahnschrift's condensed cut (Windows' own, close to the game's titles), else Segoe UI.
function New-DisplayFont([float]$size) {
    foreach ($name in 'Bahnschrift SemiBold Condensed', 'Bahnschrift SemiBold', 'Bahnschrift') {
        $f = New-Object System.Drawing.Font($name, $size)
        if ($f.Name -eq $name) { return $f }
        $f.Dispose()
    }
    New-Object System.Drawing.Font('Segoe UI Semibold', $size)
}
[System.Windows.Forms.Application]::EnableVisualStyles()
. (Join-Path $PSScriptRoot 'setup.ps1')
# DLSS and Streamline versions from RHI's list (the Setup tab's row).
. (Join-Path $PSScriptRoot 'dlssversions.ps1')
. (Join-Path $PSScriptRoot 'gamesettings.ps1')
. (Join-Path $PSScriptRoot 'saves.ps1')
. (Join-Path $PSScriptRoot 'updater.ps1')
. (Join-Path $PSScriptRoot 'tracks.ps1')
. (Join-Path $PSScriptRoot 'hdrshots.ps1')
# The shader-build view (inside this window) and the setup pages' artwork backdrop.
. (Join-Path $PSScriptRoot 'buildview.ps1')

$ini = Join-Path $Root 'options.ini'
$state = Join-Path $Root 'launcher.ini'
$bindFile = Join-Path $Root 'bindings.ini'
# Mouse sensitivity as a multiplier, once (11 Dec: its range now goes from 0.0001, so a value under 0.2 can no longer
# be told from an older file's stick speed, 0.045 its 1.000). Converted here and in launch.ps1, then marked done.
$sensOnce = Join-Path $Root 'settings-backup\sensitivity-multiplier.done'
if (-not (Test-Path -LiteralPath $sensOnce)) {
    try {
        if (Test-Path -LiteralPath $bindFile) {
            $raw = [IO.File]::ReadAllText($bindFile)
            $fixed = [regex]::Replace($raw, '(?mi)^(\s*Sensitivity\s*=\s*)([0-9.]+)', {
                param($m); $v = 0.0
                if ([double]::TryParse($m.Groups[2].Value, [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$v) -and $v -gt 0 -and $v -lt 0.2) {
                    $m.Groups[1].Value + ($v / 0.045).ToString('0.0000', [Globalization.CultureInfo]::InvariantCulture)
                } else { $m.Value }
            })
            if ($fixed -ne $raw) { [IO.File]::WriteAllText($bindFile, $fixed, (New-Object System.Text.UTF8Encoding($false))) }
        }
        New-Item -ItemType Directory -Force (Split-Path -Parent $sensOnce) | Out-Null
        Set-Content -LiteralPath $sensOnce -Value (Get-Date -Format s) -Encoding ascii
    } catch { }
}
$presetDir = Join-Path $PSScriptRoot 'presets'
$envFile = Join-Path $Root 'env.ini'
$guideDone = Join-Path $Root 'guide.done'

# Back up settings once per update and add missing bindings without replacing user choices.
$lastBuildFile = Join-Path $Root 'last-build.txt'
function Merge-NewBindings([string]$file, [string]$presets) {
    # The keys of this build's scheme (bin\presets\<scheme>.ini) that bindings.ini has no line for, added at its
    # end. A line of the player's, taken out with a # in front, counts as there: their choice stays.
    if (-not (Test-Path -LiteralPath $file)) { return @() }
    $mine = [IO.File]::ReadAllLines($file)
    $scheme = 'default'
    foreach ($l in $mine) { if ($l -match '^\s*#\s*Scheme\s*=\s*(\w+)') { $scheme = $Matches[1].ToLowerInvariant(); break } }
    $pf = Join-Path $presets "$scheme.ini"
    if (-not (Test-Path -LiteralPath $pf)) { $pf = Join-Path $presets 'default.ini' }
    if (-not (Test-Path -LiteralPath $pf)) { return @() }
    $have = @{}
    foreach ($l in $mine) {
        if ($l -cmatch '^\s*#?\s*([A-Za-z][A-Za-z0-9_ ]*?)\s*=') { $have[($Matches[1] -replace '\s+', ' ').ToLowerInvariant()] = $true }
    }
    $add = [System.Collections.Generic.List[string]]::new(); $names = @()
    foreach ($l in [IO.File]::ReadAllLines($pf)) {
        $t = ($l -split '#', 2)[0].Trim()
        if ($t -cnotmatch '^([A-Za-z][A-Za-z0-9_ ]*?)\s*=') { continue }
        $k = ($Matches[1] -replace '\s+', ' ').ToLowerInvariant()
        if ($have.ContainsKey($k)) { continue }
        $have[$k] = $true
        $add.Add($t); $names += $Matches[1]
    }
    if ($add.Count) {
        $out = [System.Collections.Generic.List[string]]::new(); foreach ($l in $mine) { $out.Add($l) }
        $out.Add(''); $out.Add("# New in $(Split-Path -Leaf $pf) since your keys were set (added by the update; yours are kept):")
        foreach ($l in $add) { $out.Add($l) }
        [IO.File]::WriteAllLines($file, $out)
    }
    , $names
}
function Backup-UpdatedSettings {
    $vj = Join-Path $Bin 'version.json'
    $nowBuild = if (Test-Path -LiteralPath $vj) { [string](Get-Content -LiteralPath $vj -Raw | ConvertFrom-Json).version } else { '' }
    $wasBuild = if (Test-Path -LiteralPath $lastBuildFile) { ([string](Get-Content -LiteralPath $lastBuildFile -TotalCount 1)).Trim() } else { '' }
    # A fresh install has no earlier settings to back up.
    if ($nowBuild -and $wasBuild -ne $nowBuild -and ($wasBuild -or (Test-Path -LiteralPath $guideDone))) {
        $mods = Join-Path $Root 'mods.ini'; $hdrCal = Join-Path $Root 'hdr-calibration.ini'
        $gameSettings = Get-GameSettingsPath $Root
        $backup = Join-Path $Root ("settings-backup\{0}-{1}" -f $(if ($wasBuild) { $wasBuild } else { 'before-' + $nowBuild }), (Get-Date -Format 'yyyyMMdd-HHmmss'))
        New-Item -ItemType Directory -Force $backup | Out-Null
        foreach ($f in @($ini, $bindFile, $envFile, $mods, $hdrCal, $state)) {
            if (Test-Path -LiteralPath $f) { Copy-Item -LiteralPath $f (Join-Path $backup (Split-Path -Leaf $f)) -Force }
        }
        if (Test-Path -LiteralPath $gameSettings) { Copy-Item -LiteralPath $gameSettings (Join-Path $backup 'game-settings.ini') -Force }
        [void](Merge-NewBindings $bindFile (Join-Path $Bin 'presets'))
    }
    if ($nowBuild -and $wasBuild -ne $nowBuild) {
        Set-Content -LiteralPath $lastBuildFile -Value $nowBuild -Encoding ascii
    }
}
try { Backup-UpdatedSettings } catch {
    try { Add-Content -LiteralPath (Join-Path $Root 'logs\launcher-error.txt') -Value @("$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss') settings backup: $($_.Exception.Message)", '') } catch { }
}

# --- options.ini: read and write single `key = value` lines, keeping everything else ---
function Read-Options {
    $o = @{}
    if (Test-Path -LiteralPath $ini) {
        foreach ($line in Get-Content -LiteralPath $ini) {
            $t = ($line -replace '[;#].*$', '').Trim()
            if (-not $t) { continue }
            $k, $v = $t -split '=', 2 | ForEach-Object { $_.Trim().ToLowerInvariant() }
            if ($null -ne $v) { $o[$k] = $v }
        }
    }
    $o
}
function Write-Options($values) {
    # (A list made inside `if` comes out as a fixed-size array: made here, then filled.)
    $lines = [System.Collections.Generic.List[string]]::new()
    if (Test-Path -LiteralPath $ini) { foreach ($l in @(Get-Content -LiteralPath $ini)) { $lines.Add([string]$l) } }
    # An older install (the shared launcher on a rolled-back version): only the options its launch.ps1 takes.
    $takes = @(Get-InstallOptionNames $Root)
    foreach ($k in $values.Keys) {
        if ($takes.Count -and $k -notin $takes) { continue }
        # A key of one or two letters is no option (a list flattened somewhere, as "v = i" was on 10 Dec):
        # left out, and where it came from written to launcher-error.log so it can be found.
        if ("$k".Length -lt 3) {
            try { Add-Content -LiteralPath (Join-Path $Root 'launcher-error.log') -Value "$(Get-Date -Format s) options.ini: '$k = $($values[$k])' left out; from:`r`n$((Get-PSCallStack | Out-String))" } catch { }
            continue
        }
        $set = "$k = $($values[$k])"
        $at = -1
        for ($i = $lines.Count - 1; $i -ge 0; $i--) {
            if ($lines[$i] -match "^\s*$([regex]::Escape($k))\s*=") { $at = $i; break }
        }
        if ($at -ge 0) { $lines[$at] = $set } else { $lines.Add($set) }
    }
    # Options earlier packages wrote that no longer do anything.
    # (The weather fix is always on now: its old option goes.) And the lines of one or two
    # letters an older launcher wrote before 10 Dec ("v = i", "g = t": a list of mod names flattened), which every
    # save after kept and every update carried over, so launch.ps1 warned of them at each start (11 Dec).
    $kept = @($lines | Where-Object { $_.ToLowerInvariant() -cnotmatch '^\s*(opt_null_skip|weather)\s*=' -and $_ -cnotmatch '^\s*[A-Za-z0-9_]{1,2}\s*=' })
    Set-Content -LiteralPath $ini -Value $kept -Encoding utf8
}

# --- this PC ---
$card = try {
    # The card the game runs on: a dedicated one before a CPU's built-in graphics.
    $all = @(Get-Gpus)
    $builtIn = '^(AMD )?Radeon\(TM\) Graphics$|^AMD Radeon Graphics$|Radeon(\(TM\))? [0-9]+M|Vega [0-9]+ Graphics|Intel\(R\) (UHD|HD|Iris|Arc\(TM\) Graphics$)|^Intel\(R\) Graphics'
    $dedicated = @($all | Where-Object { $_.Name -notmatch $builtIn })
    if ($dedicated.Count -gt 0) { $dedicated | Select-Object -First 1 } else { $all | Select-Object -First 1 }
} catch { $null }
$systemAdapters = @($all)
$gpu = if ($card) { $card.Name } else { 'unknown' }
$driver = if ($card) { $card.DriverVersion } else { '' }
$isNvidia = $gpu -match 'NVIDIA'
$isAmd = $gpu -match 'AMD|Radeon'
$isIntel = $gpu -match 'Intel'
# An RTX 20 or 30 card (Turing, Ampere): DLSS frame generation only through DLSS Unlocked (the wizard's step for it).
$isRtx2030 = $gpu -match 'RTX\s*(20|30)[0-9]{2}'
# An NVIDIA card of 8 GB or less (as velo.exe tells it: crates\velo-gpu\src\host.rs): the NVIDIA fixes stay off on it.
# The card's own video memory (MB; 0 not known), for the defaults that go by it.
$script:cardMb = 0
try {
    foreach ($k in @(Get-ChildItem 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}' -ErrorAction SilentlyContinue)) {
        $p = Get-ItemProperty -LiteralPath $k.PSPath -ErrorAction SilentlyContinue
        if ($p -and $p.'HardwareInformation.qwMemorySize' -and $p.DriverDesc -notmatch 'Basic|Virtual|Remote') { $script:cardMb = [math]::Max($script:cardMb, [int64]$p.'HardwareInformation.qwMemorySize' / 1MB) }
    }
} catch { }
$script:smallCard = $false
if ($isNvidia) {
    try {
        $nvMb = 0
        foreach ($k in @(Get-ChildItem 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}' -ErrorAction SilentlyContinue)) {
            $p = Get-ItemProperty -LiteralPath $k.PSPath -ErrorAction SilentlyContinue
            if ($p -and $p.DriverDesc -match 'NVIDIA' -and $p.'HardwareInformation.qwMemorySize') { $nvMb = [math]::Max($nvMb, [int64]$p.'HardwareInformation.qwMemorySize' / 1MB) }
        }
        $script:smallCard = $nvMb -gt 0 -and $nvMb -le 8704
    } catch { }
}
# The primary monitor in real pixels, and its refresh (for the frame cap's "auto").
# (From the driver, in real pixels: this window is not DPI-aware, so Windows scales it as a whole.)
$shown = try { @(Get-CimInstance Win32_VideoController | Where-Object { $_.CurrentHorizontalResolution -gt 0 }) } catch { @() }
$main = if ($card -and $card.CurrentHorizontalResolution) { $card } else { $shown | Select-Object -First 1 }
$monitor = if ($main) { "$($main.CurrentHorizontalResolution)x$($main.CurrentVerticalResolution)" } else { 'unknown' }
$refresh = if ($main) { [int]$main.CurrentRefreshRate } else { 0 }
# The monitor the game opens on (the Monitor option, else Windows' primary one: "Make this my main display"),
# as Windows has it set (display.ps1). The graphics card's mode above is any of its monitors' and stays only
# where Windows cannot be asked.
. (Join-Path $PSScriptRoot 'display.ps1')
$script:gameMonitor = 'primary'
try {
    $mline = Select-String -LiteralPath $ini -Pattern '^\s*monitor\s*=\s*(\S+)' -ErrorAction Stop | Select-Object -First 1
    if ($mline) { $script:gameMonitor = $mline.Matches[0].Groups[1].Value }
} catch { }
$dm = try { Get-DisplayMode $script:gameMonitor } catch { $null }
if (-not $dm -and $script:gameMonitor -ne 'primary') { $dm = try { Get-DisplayMode 'primary' } catch { $null } }
if ($dm) { $monitor = "$($dm[0])x$($dm[1])"; if ($dm[2] -gt 1) { $refresh = [int]$dm[2] } }
$autoCap = if ($refresh -gt 0) { [Math]::Round($refresh - $refresh * ($refresh / 3600.0), 1) } else { 0 }

# Options the game's settings (F10) now own, moved there from options.ini once.
$gameIni = Get-GameSettingsPath $Root
try { Move-OptionsToGame $ini $gameIni | Out-Null } catch { }
$opt = Read-Options
function Get-Opt([string]$k, [string]$fallback) { if ($opt.ContainsKey($k)) { $opt[$k] } else { $fallback } }
# launcher.ini: the console (first line), and the window's zoom on top of the screen's own scale (zoom=1.1).
$console = 'x'
$script:zoom = 1.0
if (Test-Path -LiteralPath $state) {
    $stateLines = @(Get-Content -LiteralPath $state)
    if ($stateLines.Count -gt 0 -and $stateLines[0].Trim() -in 'x', 's') { $console = $stateLines[0].Trim() }
    foreach ($l in $stateLines) {
        $zv = 0.0
        if ($l -match '^\s*zoom\s*=\s*([0-9.]+)' -and [double]::TryParse($Matches[1], [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$zv)) {
            $script:zoom = [Math]::Min(2.0, [Math]::Max(0.6, $zv))
        }
    }
}

# --- the window ---
# A header, the sections down the left, the chosen section's page, and the buttons along the bottom. The
# pages are laid out at 96 DPI and the whole window is scaled once it is made (Set-UiScale): by the
# screen's DPI and size, and by Ctrl+Plus / Ctrl+Minus (kept in launcher.ini). It can be resized and
# maximised; a page larger than the window scrolls.
$W = 1180
# ---- The launcher's language: bin\lang\<tag>.json ("English text": "translation"), the Windows display language's
# by default (options.ini launcher_language: auto, en, de, fr, es, pt-BR, it, pl, tr, ru, ja, ko, zh-CN, zh-TW).
# Labels, buttons, tick boxes, tabs and list items whose whole text is a key are shown translated (Invoke-L10n, at
# the start and as pages and wizard steps open); anything else stays English. A control's English text is kept in
# its AccessibleName (Get-EnText), for the code that finds tabs and buttons by name.
$script:L10n = @{}
function Get-L10nTag {
    $want = Get-Opt 'launcher_language' 'auto'
    if ($want -eq 'en') { return 'en' }
    if ($want -eq 'auto' -or -not $want) { $want = [Globalization.CultureInfo]::CurrentUICulture.Name }
    $dir = Join-Path $Bin 'lang'
    $alias = @{ 'pt' = 'pt-BR'; 'pt-PT' = 'pt-BR'; 'zh' = 'zh-CN'; 'zh-Hans' = 'zh-CN'; 'zh-SG' = 'zh-CN'; 'zh-Hant' = 'zh-TW'; 'zh-HK' = 'zh-TW'; 'zh-MO' = 'zh-TW' }
    $c = $want
    while ($c) {
        if ($alias.ContainsKey($c)) { $c = $alias[$c] }
        if (Test-Path -LiteralPath (Join-Path $dir "$c.json")) { return $c }
        $c = if ($c -match '^(.+)-[^-]+$') { $Matches[1] } else { '' }
    }
    'en'
}
try {
    $l10nTag = Get-L10nTag
    if ($l10nTag -ne 'en') {
        $j = Get-Content -LiteralPath (Join-Path $Bin "lang\$l10nTag.json") -Raw -Encoding UTF8 | ConvertFrom-Json
        foreach ($pr in $j.PSObject.Properties) { $script:L10n[$pr.Name] = [string]$pr.Value }
    }
} catch { $script:L10n = @{} }
Write-Host "launcher language: $(if ($l10nTag) { $l10nTag } else { 'en' }) ($($script:L10n.Count) strings)"
$script:l10nLists = [System.Collections.Generic.HashSet[object]]::new()
function T([string]$s) { if ($s -and $script:L10n.ContainsKey($s)) { $script:L10n[$s] } else { $s } }
function Get-EnText($c) { if ($c.AccessibleName) { $c.AccessibleName } else { $c.Text } }
function Invoke-L10n($root) {
    if (-not $script:L10n.Count -or -not $root) { return }
    foreach ($c in @($root.Controls)) {
        if ($c -is [System.Windows.Forms.TextBoxBase] -or $c -is [System.Windows.Forms.NumericUpDown]) { continue }
        if ($c -is [System.Windows.Forms.ComboBox]) {
            # Shown translated through the list's Format event: its items (and so the selection and every handler
            # on it) stay the English ones.
            if (-not $script:l10nLists.Contains($c)) {
                [void]$script:l10nLists.Add($c)
                $c.FormattingEnabled = $true
                $c.Add_Format({ param($s, $e) $v = [string]$e.ListItem; if ($script:L10n.ContainsKey($v)) { $e.Value = $script:L10n[$v] } })
                $c.Invalidate()
            }
        } elseif ($c -is [System.Windows.Forms.Label] -or $c -is [System.Windows.Forms.ButtonBase] -or $c -is [System.Windows.Forms.TabPage] -or $c -is [System.Windows.Forms.GroupBox]) {
            $s = $c.Text
            if ($s -and $script:L10n.ContainsKey($s)) { if (-not $c.AccessibleName) { $c.AccessibleName = $s }; $c.Text = $script:L10n[$s] }
        }
        if ($c.Controls.Count) { Invoke-L10n $c }
    }
}
$form = New-Object System.Windows.Forms.Form
Set-VeloWindow $form
$form.Text = 'velo Launcher'
$form.StartPosition = 'Manual'
# (A restart in place, -At x,y: the shared launcher switching track or version.)
$script:atPoint = if ($At -match '^(-?\d+),(-?\d+)$') { New-Object System.Drawing.Point([int]$Matches[1], [int]$Matches[2]) } else { $null }
$form.FormBorderStyle = 'Sizable'
$form.MaximizeBox = $true
$form.AutoScaleMode = 'None'
$form.Font = New-Object System.Drawing.Font('Segoe UI', 9)
$form.BackColor = $Theme.Back
$form.ForeColor = $Theme.Text
$form.KeyPreview = $true
$form.ClientSize = New-Object System.Drawing.Size(1200, 790)

# (Docked in this order: the footer and header across the whole width, the sections between them.)
# The sections, as tabs across the top under the header (wrapping to a second row in a narrow window).
$sidebar = New-Object System.Windows.Forms.FlowLayoutPanel
$sidebar.Dock = 'Top'
$sidebar.FlowDirection = 'LeftToRight'
$sidebar.WrapContents = $true
$sidebar.AutoSize = $true
$sidebar.AutoSizeMode = 'GrowAndShrink'
$sidebar.BackColor = $Theme.Panel
$sidebar.Padding = New-Object System.Windows.Forms.Padding(12, 0, 12, 8)
$form.Controls.Add($sidebar)

$header = New-Object System.Windows.Forms.Panel
$header.Dock = 'Top'
$header.Height = 56
$header.BackColor = $Theme.Panel
# A sunset across the header, as the game's art has it: night plum on the left, through neon pink, to orange.
$header.Add_Paint({
    param($s, $e)
    $r = $s.ClientRectangle
    if ($r.Width -lt 2 -or $r.Height -lt 2) { return }
    $brush = New-Object System.Drawing.Drawing2D.LinearGradientBrush($r, [System.Drawing.Color]::Black, [System.Drawing.Color]::Black, 0.0)
    $blend = New-Object System.Drawing.Drawing2D.ColorBlend(4)
    $blend.Colors = @([System.Drawing.Color]::FromArgb(27, 16, 38), [System.Drawing.Color]::FromArgb(58, 18, 74), [System.Drawing.Color]::FromArgb(196, 30, 118), [System.Drawing.Color]::FromArgb(255, 128, 64))
    $blend.Positions = @(0.0, 0.35, 0.78, 1.0)
    $brush.InterpolationColors = $blend
    $e.Graphics.FillRectangle($brush, $r)
    $brush.Dispose()
})
$header.Add_Resize({ $this.Invalidate() })
$form.Controls.Add($header)
$brand = New-Object System.Windows.Forms.Label
$brand.Text = 'velo'
$brand.AutoSize = $true
$brand.BackColor = [System.Drawing.Color]::Transparent
$brand.Location = New-Object System.Drawing.Point(18, 10)
$brand.Font = New-DisplayFont 18
$brand.ForeColor = $Theme.Text
$header.Controls.Add($brand)
$headerInfo = New-Object System.Windows.Forms.Label
$headerInfo.AutoSize = $true
$headerInfo.Location = New-Object System.Drawing.Point(214, 21)
$headerInfo.ForeColor = $Theme.Muted
$headerInfo.BackColor = [System.Drawing.Color]::Transparent
$headerInfo.Text = "$gpu" + $(if ($driver) { "   driver $driver" } else { '' }) + "   $monitor" + $(if ($refresh) { " at $refresh Hz" } else { '' })
$header.Controls.Add($headerInfo)

$footer = New-Object System.Windows.Forms.Panel
$footer.Dock = 'Bottom'
$footer.Height = 60
$footer.BackColor = $Theme.Panel
$footer.Padding = New-Object System.Windows.Forms.Padding(10, 11, 10, 11)
$form.Controls.Add($footer)
$footLeft = New-Object System.Windows.Forms.FlowLayoutPanel
$footLeft.Dock = 'Left'
# As wide as its buttons (they outgrew a fixed 300 and lay over the middle).
$footLeft.AutoSize = $true; $footLeft.AutoSizeMode = 'GrowAndShrink'
$footLeft.WrapContents = $false
$footRight = New-Object System.Windows.Forms.FlowLayoutPanel
$footRight.Dock = 'Right'
$footRight.Width = 330
$footRight.FlowDirection = 'RightToLeft'
$footRight.WrapContents = $false
# Saved or not: on the header's right (the footer's buttons left it no room: "Save / d at / 192", seen 10 Dec),
# dark on the header's orange end.
$saveState = New-Object System.Windows.Forms.Label
$saveState.Dock = 'Right'; $saveState.Width = 300
$saveState.TextAlign = 'MiddleRight'
$saveState.Padding = New-Object System.Windows.Forms.Padding(0, 0, 18, 0)
$saveState.BackColor = [System.Drawing.Color]::Transparent
$saveState.ForeColor = [System.Drawing.Color]::FromArgb(40, 14, 40)
$saveState.Text = 'Changes are saved as you make them.'
$header.Controls.Add($saveState)
$footer.Controls.Add($footLeft)
$footer.Controls.Add($footRight)

$content = New-Object System.Windows.Forms.Panel
$content.Dock = 'Fill'
$content.BackColor = $Theme.Back
$content.Padding = New-Object System.Windows.Forms.Padding(6, 6, 4, 4)
$form.Controls.Add($content)
# Docked outermost first: the header and the footer across the whole window, the tabs under the header,
# the page in what is left.
$sidebar.SendToBack(); $footer.SendToBack(); $header.SendToBack()
$content.BringToFront()

# The pages, one per section; their own tab strip is hidden (the sections on the left choose them).
$tabs = New-Object System.Windows.Forms.TabControl
$tabs.Dock = 'Fill'
$tabs.Appearance = 'FlatButtons'
$tabs.ItemSize = New-Object System.Drawing.Size(0, 1)
$tabs.SizeMode = 'Fixed'
$tabs.TabStop = $false
$content.Controls.Add($tabs)
function New-Page([string]$text) {
    $p = New-Object System.Windows.Forms.TabPage
    $p.Text = $text
    $p.AutoScroll = $true; Set-DarkScroll $p
    $p.UseVisualStyleBackColor = $false
    $p.BackColor = $Theme.Back
    $p.ForeColor = $Theme.Text
    [void]$tabs.TabPages.Add($p)
    $p
}
$script:page = $null
$techStatus = $null
$developerModeLink = $null
$script:y = 12
$script:col = 0      # left position of the current column of choices
$choices = [ordered]@{}   # options.ini key -> its ComboBox (items in .Tag)
$choiceDefaults = @{}     # options.ini key -> the value it has in a fresh options.ini

function Add-Label([string]$text, [int]$top, [int]$left = 10, [int]$width = 1100, [bool]$dim = $false, [int]$height = 18) {
    $l = New-Object System.Windows.Forms.Label
    $l.Text = $text
    $l.Location = New-Object System.Drawing.Point($left, $top)
    $l.Size = New-Object System.Drawing.Size($width, $height)
    $l.ForeColor = if ($dim) { $Theme.Muted } else { $Theme.Text }
    $script:page.Controls.Add($l)
    # A text longer than the room given is not cut off: the label grows to hold all of it.
    if ($text -and $height -gt 18) {
        $need = (Measure-LabelHeight $text $l.Font $width)
        if ($need -gt $height) { $l.Height = $need }
    }
    $l
}
# The height a label of `width` needs for all of `text` in `font`, wrapped as a label wraps it, with a
# little room to spare.
# `width` and the result are in the layout's units, the font in its own pixels: before the window is scaled
# (Set-UiScale) a font is drawn at the screen's DPI while the layout is at 96, so the text was measured too
# tall by the DPI's factor (and wrapped too short), and the window's scaling then made that taller again:
# notes covered the rows under them on a high-DPI screen. Measured in the font's pixels and brought back.
# ($f: the font's pixels to a layout unit, where the caller knows it better: controls made at layout size
# after the window was scaled, with fonts already at the window's scale, are scaled with it afterwards.)
function Measure-LabelHeight([string]$text, $font, [int]$width, [double]$f = 0) {
    if (-not $script:measureDpi) {
        $g = $form.CreateGraphics(); $script:measureDpi = $g.DpiX / 96.0; $g.Dispose()
    }
    if ($f -le 0) { $f = if ($script:fontScale -and $script:uiScale) { $script:fontScale / $script:uiScale } else { $script:measureDpi } }
    if ($f -le 0) { $f = 1.0 }
    $flags = [System.Windows.Forms.TextFormatFlags]'WordBreak, TextBoxControl'
    $s = [System.Windows.Forms.TextRenderer]::MeasureText($text, $font, (New-Object System.Drawing.Size([int]($width * $f), 100000)), $flags)
    [int][Math]::Ceiling($s.Height / $f) + 4
}
# The explanation under a choice: all of it shown; returns how far the next row goes down.
function Add-Hint([string]$hint) {
    $l = Add-Label $hint ($script:y + 27) ($script:col + 10) 525 $true 46
    27 + [Math]::Max(46, $l.Height) + 3
}
# A group of rows shown or hidden together (HDR's with HDR on, DLSS 5's with DLSS): the page's controls
# added between Start-Group and Stop-Group.
function Start-Group { $script:groupFrom = $script:page.Controls.Count }
function Stop-Group {
    $g = [System.Collections.Generic.List[object]]::new()
    for ($i = $script:groupFrom; $i -lt $script:page.Controls.Count; $i++) { $g.Add($script:page.Controls[$i]) }
    , $g
}
function Set-GroupVisible($group, [bool]$on) { foreach ($c in $group) { $c.Visible = $on } }
function Add-Heading([string]$text) {
    $l = Add-Label $text $script:y ($script:col + 10) 540
    $l.Font = New-DisplayFont 11.5
    $l.ForeColor = $Theme.Heading
    $script:y += 26
}
# A choice for options.ini's `key`: items are @(label, value). A value in options.ini that is not among
# them (shader hashes, a number) is kept as a "Custom" item.
# A choice for options.ini's `key`: items are @(label, value). A value in options.ini that is not among
# them (shader hashes, a number) is kept as a "Custom" item. (Each maker's options are on its own tab.)
# A slider beside a list of whole numbers (11 Dec, the user's: "granular slides for anything with an integer"):
# one step a notch from the list's lowest to its highest, the list's words (Auto, Off...) left to the list. A
# value between the list's own is its one Custom entry (Set-ChoiceValue). $null when the list has fewer than two
# whole numbers, or any number with a fraction.
$script:numberSliders = [System.Collections.Generic.List[object]]::new()
$script:sliderHooked = [System.Collections.Generic.HashSet[string]]::new()
function Sync-NumberSliders {
    if ($script:sliderSyncing) { return }
    $script:sliderSyncing = $true
    try {
        foreach ($bar in $script:numberSliders) {
            $n = 0
            $t = $bar.Tag
            $v = if ($t.Game) { Get-GameValue $t.Key } else { Get-Choice $t.Key }
            $list = if ($t.Game) { $gameChoices[$t.Key] } else { $choices[$t.Key] }
            if ([int]::TryParse([string]$v, [ref]$n)) { $bar.Value = [Math]::Min($bar.Maximum, [Math]::Max($bar.Minimum, $n)) }
            # (A word chosen (Auto, Off...), or a held row: the slider rests.)
            $bar.Enabled = $list.Enabled -and [int]::TryParse([string]$v, [ref]$n)
        }
    } finally { $script:sliderSyncing = $false }
}
function New-NumberSlider($parent, [string]$key, [int]$x, [int]$y, [int]$w, [switch]$Game) {
    $src = if ($Game) { $gameChoices } else { $choices }
    # (Not a monitor's number, nor the wave width: only 32 or 64.)
    if ($key -in 'monitor', 'wave_lanes') { return $null }
    $nums = @(); foreach ($i in $src[$key].Tag) { $v = [string]$i[1]; if ($v -match '^-?\d+$') { $nums += [int]$v } elseif ($v -match '^-?\d*[.,]\d+$') { return $null } }
    if ($nums.Count -lt 2) { return $null }
    $lo = ($nums | Measure-Object -Minimum).Minimum; $hi = ($nums | Measure-Object -Maximum).Maximum
    if ($hi -le $lo) { return $null }
    $bar = New-Object System.Windows.Forms.TrackBar
    $bar.AutoSize = $false; $bar.TickStyle = 'None'
    $bar.Location = New-Object System.Drawing.Point($x, ($y - 2)); $bar.Size = New-Object System.Drawing.Size($w, 28)
    $bar.Minimum = $lo; $bar.Maximum = $hi; $bar.SmallChange = 1; $bar.LargeChange = [Math]::Max(1, [int](($hi - $lo) / 20))
    $bar.BackColor = $Theme.Back; $bar.Tag = [pscustomobject]@{ Key = $key; Game = [bool]$Game }
    $bar.Add_Scroll({ if (-not $script:sliderSyncing) { if ($this.Tag.Game) { Set-GameChoice $this.Tag.Key ([string]$this.Value) } else { Set-ChoiceValue $this.Tag.Key ([string]$this.Value) } } })
    $parent.Controls.Add($bar)
    $script:numberSliders.Add($bar)
    # (Once a list: every slider of its key follows it, the DualSense rows' too.)
    $hook = "$([int][bool]$Game):$key"
    if (-not $script:sliderHooked.Contains($hook)) { [void]$script:sliderHooked.Add($hook); $src[$key].Add_SelectedIndexChanged({ Sync-NumberSliders }) }
    Sync-NumberSliders
    if ($tips) { $tips.SetToolTip($bar, "$lo to $hi, a step of 1 (arrow keys too)") }
    $bar
}
function Add-Choice([string]$key, [string]$label, [object[]]$items, [string]$fallback, [string]$hint) {
    $value = Get-Opt $key $fallback
    $list = [System.Collections.Generic.List[object]]::new()
    foreach ($i in $items) { $list.Add($i) }
    $at = -1
    for ($i = 0; $i -lt $list.Count; $i++) { if ($list[$i][1] -eq $value) { $at = $i; break } }
    if ($at -lt 0 -and $value) { $list.Add(@("Custom: $value", $value)); $at = $list.Count - 1 }
    $caption = Add-Label $label ($script:y + 3) ($script:col + 10) 180
    $caption.UseMnemonic = $false
    $c = New-Object System.Windows.Forms.ComboBox
    $c.DropDownStyle = 'DropDownList'
    $c.Location = New-Object System.Drawing.Point(($script:col + 195), $script:y)
    $c.Size = New-Object System.Drawing.Size(340, 24)
    foreach ($i in $list) { [void]$c.Items.Add($i[0]) }
    $c.SelectedIndex = [Math]::Max(0, $at)
    $c.Tag = $list
    $script:page.Controls.Add($c)
    $choices[$key] = $c
    $choiceDefaults[$key] = $fallback
    # Whole numbers: the list narrower, a slider beside it.
    if (New-NumberSlider $script:page $key ($script:col + 375) $script:y 160) { $c.Width = 175 }
    if ($hint) { $script:y += Add-Hint $hint } else { $script:y += 32 }
    $c
}
# An editable list put back on its item $value (Set-ChoiceValue comes later in the script), its typed text cleared.
function Reset-EditableChoice($c, [string]$value) {
    for ($i = 0; $i -lt $c.Tag.Count; $i++) { if ($c.Tag[$i][1] -eq $value) { $c.SelectedIndex = $i; $c.Text = [string]$c.Items[$i]; return } }
}
function Get-Choice([string]$key) {
    $c = $choices[$key]
    # (A translated launcher shows an editable list's item in its language, through the Format event: that text is
    # the item too, not something typed. Before 11 Dec it was taken as typed: "Nessuno" became a shader to leave out.)
    if ($c.DropDownStyle -ne 'DropDown' -or ($c.SelectedIndex -ge 0 -and ($c.Text -eq [string]$c.Items[$c.SelectedIndex] -or $c.Text -eq (T ([string]$c.Items[$c.SelectedIndex]))))) { return $c.Tag[$c.SelectedIndex][1] }
    # A box typed into (Shaders left out): its text, without spaces or a "Custom:" in front.
    $t = (($c.Text -replace '^\s*Custom:\s*', '') -replace '\s', '').ToLowerInvariant()
    if (-not $t -or $t -eq 'none') { 'none' } else { $t }
}

# --- the game's own settings (data\<title_id>\settings.ini): the same values F10 shows and changes ---
$gameRows = Read-GameSettings $gameIni
# The ray-tracing rows, by key: a settings file the game wrote before it had its own [ray_tracing] section
# (it moves them there at its next start) still shows them together here.
$rtKeys = @('rt_preset', 'bvh_quality', 'rt_directional_shadows', 'rt_local_shadows', 'rt_lod_light_shadows', 'rt_dynamic_shadows',
    'global_illumination_quality', 'reflection_quality', 'mirror_quality', 'directional_shadow_quality', 'local_shadow_quality',
    'shadow_soft_shadows', 'directional_screen_space_shadow_quality')
foreach ($r in $gameRows) { if ($r.Key -in $rtKeys) { $r.Section = 'ray_tracing' } }
if ($gameRows.Count -gt 0 -and -not ($gameRows | Where-Object { $_.Key -eq 'rt_preset' })) {
    $gameRows.Insert(0, [pscustomobject]@{ Section = 'ray_tracing'; Key = 'rt_preset'; Value = 'default'; Label = 'All ray tracing'
        About = 'Sets every row of this section (Low to Ultra) to one level, the switches on above Low; Default puts every one back to the game''s own (the console''s).'
        Items = @('default', 'low', 'medium', 'high', 'ultra'); When = 'Takes effect at once.' })
}
# In the order the game lists them (the preset first).
$gameRows = [System.Collections.Generic.List[object]]@(@($gameRows | Where-Object { $_.Section -ne 'ray_tracing' }) +
    @($rtKeys | ForEach-Object { $k = $_; $gameRows | Where-Object { $_.Key -eq $k } }))
# RT sun shadows are held at Low by default (settings.rs floor(); Debugging options lets them run): said in
# the label so every list (In-game tab, the wizard's ray tracing) shows it. Sun shadows and soft shadows pass
# through unclamped by default (#96, #116).
foreach ($r in $gameRows) {
    if ($r.Key -eq 'rt_directional_shadows') { $r.Label = 'RT sun shadows (held at Low)' }   # (the long name ran out of the In-game tab's column)
}
$gameChoices = [ordered]@{}   # settings.ini key -> its ComboBox (items in .Tag, first value in .AccessibleName)
# The settings velo holds whatever is asked (settings.rs held() and floor()): the value each is kept at
# ('default': the game's own), the Debugging option (env.ini line) that lets it run, and why. Greyed out here
# and in F10; velo writes them back at their held value at every start.
$heldGame = @{
    rt_directional_shadows = @('low', 'VELO_RT_SUN_ABOVE_LOW', 'Held at Low: above it hair glows in sunlight.')
    tree_quality           = @('default', 'VELO_TREES_ABOVE_RETAIL', 'Held at the game''s own: above it trees vanish.')
    imposter_quality       = @('default', 'VELO_TREES_ABOVE_RETAIL', 'Held at the game''s own: above it trees vanish.')
    alpha_transmission     = @('default', 'VELO_THIN_LIGHT_ABOVE_RETAIL', 'Held at the game''s own: at Ultra faces fill with coloured noise.')
    rt_local_shadows       = @('default', 'VELO_RT_LOCAL_SHADOWS_ABOVE_RETAIL', 'Held at the game''s own: above it lamps cast blocky tiles.')
}
# The hold on `key` (value, variable, why), or $null where it has none or its Debugging option lets it run.
function Get-HeldGame([string]$key) {
    if (-not $heldGame.ContainsKey($key)) { return $null }
    $h = $heldGame[$key]
    $free = (Test-Path -LiteralPath $envFile) -and [bool](Select-String -LiteralPath $envFile -Pattern ('^\s*' + $h[1] + '\s*=\s*1\s*(#.*)?$') -Quiet)
    if ($free) { $null } else { ,$h }
}
$tips = New-Object System.Windows.Forms.ToolTip
$tips.AutoPopDelay = 30000
function Get-GameRow([string]$key) { foreach ($r in $gameRows) { if ($r.Key -eq $key) { return $r } }; $null }
# A choice for settings.ini's `key`: items @(label, value); $compact: one row with the about text as a tooltip.
function Add-GameChoice([string]$key, [string]$label, [object[]]$items, [string]$hint, [bool]$compact = $false) {
    $row = Get-GameRow $key
    $value = if ($row) { $row.Value } else { 'default' }
    $list = [System.Collections.Generic.List[object]]::new()
    foreach ($i in $items) { $list.Add($i) }
    $at = -1
    for ($i = 0; $i -lt $list.Count; $i++) { if ($list[$i][1] -eq $value) { $at = $i; break } }
    if ($at -lt 0 -and $value) { $list.Add(@("Custom: $value", $value)); $at = $list.Count - 1 }
    $l = Add-Label $label ($script:y + 3) ($script:col + 10) 180
    $c = New-Object System.Windows.Forms.ComboBox
    $c.DropDownStyle = 'DropDownList'
    $c.Location = New-Object System.Drawing.Point(($script:col + 195), $script:y)
    $c.Size = New-Object System.Drawing.Size(340, 24)
    foreach ($i in $list) { [void]$c.Items.Add($i[0]) }
    $held = Get-HeldGame $key
    if ($held) {
        # At its held value, and not changeable (velo keeps it there whatever the file says).
        $at = -1
        for ($i = 0; $i -lt $list.Count; $i++) { if ($list[$i][1] -eq $held[0]) { $at = $i; break } }
        $c.Enabled = $false
        if ($l.Text -notlike '*held*') { $l.Text = "$label (held)" }
        $hint = if ($hint) { "$($held[2]) $hint" } else { $held[2] }
    }
    $c.SelectedIndex = [Math]::Max(0, $at)
    $c.Tag = $list
    $c.AccessibleName = $list[[Math]::Max(0, $at)][1]
    $script:page.Controls.Add($c)
    $gameChoices[$key] = $c
    # Whole numbers: the list narrower, a slider beside it (as Add-Choice's).
    if (New-NumberSlider $script:page $key ($script:col + 375) $script:y 160 -Game) { $c.Width = 175 }
    if ($compact) {
        if ($hint) { $tips.SetToolTip($c, $hint); $tips.SetToolTip($l, $hint) }
        $script:y += 30
    } elseif ($hint) {
        $script:y += Add-Hint $hint
    } else { $script:y += 32 }
    $gameChoices[$key] = $c
    $c
}
function Get-GameChoice([string]$key) { $c = $gameChoices[$key]; $c.Tag[$c.SelectedIndex][1] }
function Set-GameChoice([string]$key, [string]$value) {
    if (Get-HeldGame $key) { return }   # held: stays at its held value (presets, maker tabs, the wizard)
    $c = $gameChoices[$key]
    for ($i = 0; $i -lt $c.Tag.Count; $i++) { if ($c.Tag[$i][1] -eq $value) { $c.SelectedIndex = $i; return } }
    # A value the game's settings file does not list yet (written by an older velo.exe, refreshed at
    # the next start): added, so that a maker tab's pick of it is kept.
    if ($c.Tag -is [System.Collections.Generic.List[object]]) {
        # One custom entry, replaced each time (a slider's drag gave one a step).
        for ($i = 0; $i -lt $c.Tag.Count; $i++) { if ($c.Tag[$i].Count -gt 2 -and $c.Tag[$i][2] -eq 'custom') { $c.Tag[$i] = @($value, $value, 'custom'); $c.Items[$i] = $value; $c.SelectedIndex = $i; return } }
        $c.Tag.Add(@($value, $value, 'custom')); [void]$c.Items.Add($value); $c.SelectedIndex = $c.Items.Count - 1
    }
}
# The value a game setting's list holds now ($null where the game's settings file has no such row).
function Get-GameValue([string]$key) {
    if (-not $gameChoices.Contains($key)) { return $null }
    $c = $gameChoices[$key]
    if ($c.SelectedIndex -lt 0 -or $c.SelectedIndex -ge $c.Tag.Count) { return $null }
    [string]$c.Tag[$c.SelectedIndex][1]
}
$onOff = @(@('On', 'on'), @('Off', 'off'))
function Start-Column([int]$left) { $script:col = $left; $script:y = 12 }

# ================= What's new =================
# bin\whats-new.md: this build's release notes (tools\package.ps1 copies package\RELEASE-NOTES.md there), only
# what changed in this build; shown as plain text on the first screen (Setup tab, and the wizard's Play screen).
function Get-BuildName {
    try {
        $vj = Join-Path $Bin 'version.json'
        if (Test-Path -LiteralPath $vj) {
            $j = Get-Content -LiteralPath $vj -Raw | ConvertFrom-Json
            # An experimental build says the RC it came after.
            if ($j.version) { return [string]$j.version + $(if ([string]$j.version -match 'exp' -and $j.rc) { " (experimental, after $($j.rc))" } else { '' }) }
        }
    } catch { }
    try {
        $b = Join-Path $Root 'BUILD.txt'
        if (Test-Path -LiteralPath $b) { $l = [string](Get-Content -LiteralPath $b -TotalCount 1); if ($l -match '\bv?(\d{4}\.\d{2}\.\d{2}[^\s,]*)') { return $Matches[1] } }
    } catch { }
    ''
}
function Get-WhatsNewText {
    $f = Join-Path $Bin 'whats-new.md'
    if (-not (Test-Path -LiteralPath $f)) { return 'No notes for this build (bin\whats-new.md is missing).' }
    $lines = foreach ($l in (Get-Content -LiteralPath $f -Encoding UTF8)) {
        $t = $l -replace '\*\*', '' -replace '`', '' -replace '\[([^\]]+)\]\([^)]+\)', '$1'
        if ($t -match '^#\s') { continue }
        if ($t -match '^##+\s+(.*)') { ''; $Matches[1].ToUpperInvariant(); continue }
        if ($t -match '^>\s?(.*)') { $Matches[1]; continue }
        if ($t -match '^\s*-\s+(.*)') { [string][char]0x2022 + ' ' + $Matches[1]; continue }
        $t
    }
    ((@($lines) -join "`r`n").Trim())
}
function New-WhatsNewBox([int]$x, [int]$y, [int]$w, [int]$h) {
    $b = New-Object System.Windows.Forms.TextBox
    $b.Multiline = $true; $b.ReadOnly = $true; $b.ScrollBars = 'Vertical'; $b.WordWrap = $true
    $b.Location = New-Object System.Drawing.Point($x, $y)
    $b.Size = New-Object System.Drawing.Size($w, $h)
    $b.BackColor = $Theme.Field; $b.ForeColor = $Theme.Text
    $name = Get-BuildName
    $b.Text = $(if ($name) { "velo $name`r`n`r`n" } else { '' }) + (Get-WhatsNewText)
    $b.Select(0, 0)
    $b
}

# ================= Setup =================
# ================= the newest of each track (the landing cards) =================
# A card per track on the first page (the Setup tab's top, the wizard's Play screen): the newest Release
# Candidate and the newest Experimental build on the configured update host, what this PC has of each, and a button that
# gets the newest, whatever the update check offered (it missed newer builds of the other track).
$script:landingCards = @()
$script:landingReleases = $null
function New-ReleaseCard($parent, [string]$track, [int]$x, [int]$y, [int]$w, [int]$h) {
    $c = New-Object System.Windows.Forms.Panel
    $c.Location = New-Object System.Drawing.Point($x, $y)
    $c.Size = New-Object System.Drawing.Size($w, $h)
    $c.BackColor = $Theme.Field
    $t = New-Object System.Windows.Forms.Label
    $t.Location = New-Object System.Drawing.Point(10, 6)
    $t.Size = New-Object System.Drawing.Size(($w - 230), 22)
    $t.Font = New-Object System.Drawing.Font('Segoe UI', 10, [System.Drawing.FontStyle]::Bold)
    $t.ForeColor = $Theme.Heading
    $t.Text = if (Test-UpdateApiConfigured) { "$($TrackNames[$track]): checking..." } else { "$($TrackNames[$track]): manual updates" }
    $c.Controls.Add($t)
    $d = New-Object System.Windows.Forms.Label
    $d.Location = New-Object System.Drawing.Point(10, 30)
    $d.Size = New-Object System.Drawing.Size(($w - 230), ($h - 34))
    $d.ForeColor = $Theme.Text
    $d.AutoEllipsis = $true   # a long install path ran out of the card: "...", the whole on pointing
    if (-not (Test-UpdateApiConfigured)) { $d.Text = 'Auto-updates disabled; check GitHub releases (existing shader cache is preserved).' }
    $c.Controls.Add($d)
    $b = New-Object System.Windows.Forms.Button
    $b.Location = New-Object System.Drawing.Point(($w - 212), 4)
    $b.Size = New-Object System.Drawing.Size(202, 30)
    $b.FlatStyle = 'Flat'; $b.BackColor = $Theme.AccentDim; $b.ForeColor = [System.Drawing.Color]::White
    $b.Text = "Get the newest $(if ($track -eq 'rc') { 'RC' } else { 'Experimental' })"
    $b.Enabled = $false
    $b.Tag = $track
    $b.Add_Click({ Get-NewestOfTrack ([string]$this.Tag) })
    $c.Controls.Add($b)
    # Switch to this track (the shared launcher, in place) and roll back to a version kept (RC8.2 on).
    $sw = New-Object System.Windows.Forms.Button
    $sw.Location = New-Object System.Drawing.Point(($w - 212), 38)
    $sw.Size = New-Object System.Drawing.Size(99, 26)
    $sw.FlatStyle = 'Flat'; $sw.BackColor = $Theme.Field; $sw.ForeColor = $Theme.Text
    $sw.Text = 'Switch to'
    $sw.Tag = $track
    $sw.Add_Click({ Switch-LauncherTrack ([string]$this.Tag) })
    $c.Controls.Add($sw)
    $rb = New-Object System.Windows.Forms.Button
    $rb.Location = New-Object System.Drawing.Point(($w - 109), 38)
    $rb.Size = New-Object System.Drawing.Size(99, 26)
    $rb.FlatStyle = 'Flat'; $rb.BackColor = $Theme.Field; $rb.ForeColor = $Theme.Text
    $rb.Text = 'Roll back...'
    $rb.Tag = $track
    $rb.Add_Click({ Show-Rollback ([string]$this.Tag) })
    $c.Controls.Add($rb)
    $parent.Controls.Add($c)
    $script:landingCards += [pscustomobject]@{ Track = $track; Title = $t; Detail = $d; Button = $b; Switch = $sw; Rollback = $rb }
    $c
}
# The cards' text from the releases (or why there are none).
function Update-ReleaseCards([string]$failed = '') {
    $installed = Get-InstalledBuild $Root
    $apiReady = Test-UpdateApiConfigured
    foreach ($card in $script:landingCards) {
        $track = $card.Track
        $name = $TrackNames[$track]
        if (-not $apiReady) {
            $card.Title.Text = "$($name): manual updates"
            $card.Detail.Text = 'Auto-updates disabled; check GitHub releases (existing shader cache is preserved).'
            $card.Button.Text = 'Manual updates'
            $card.Button.Enabled = $false
            $card.Switch.Enabled = $false
            $card.Rollback.Enabled = $false
            continue
        }
        $here = Get-TrackRow $track
        $card.Switch.Enabled = [bool]$here.Folder -and -not $here.Mine
        $card.Switch.Text = $(if ($here.Mine) { 'In use' } else { 'Switch to' })
        $nHist = @(Get-TrackHistory $track).Count
        $card.Rollback.Enabled = [bool]$here.Folder
        $card.Rollback.Text = $(if ($nHist) { "Roll back ($nHist)" } else { 'Roll back...' })
        if ($failed) { $card.Title.Text = "$($name): newest not known"; $card.Detail.Text = "Update host not reached ($failed)."; $card.Button.Enabled = $false; continue }
        if (-not $script:landingReleases) { continue }
        $r = Select-TrackRelease $script:landingReleases $track
        if (-not $r) { $card.Title.Text = "$($name): none yet"; $card.Detail.Text = 'No build of this track has a package.'; $card.Button.Enabled = $false; continue }
        $when = (Get-ReleaseTime $r).ToLocalTime().ToString('d MMM HH:mm')
        # (The date in the tip: with it the title ran past the card.)
        $card.Title.Text = "$($name): $($r.tag_name)$(if ($track -eq 'experimental' -and (Get-ExperimentalBehind $r.tag_name)) { ' (behind the RC)' })"
        $tips.SetToolTip($card.Title, "$($r.tag_name), released $when")
        $mineTrack = $installed -and (Get-BuildTrack $installed.Version) -eq $track
        $row = Get-TrackRow $track
        $have = if ($mineTrack) { $installed.Version } elseif ($row.Folder) { $b = Read-BuildJson $row.Folder; if ($b -and $b.version) { [string]$b.version } else { '' } } else { '' }
        if ($have -and $have -eq $r.tag_name) {
            $card.Detail.Text = "You have it$(if ($mineTrack) { ' (this install)' } else { " (in $($row.Folder))" })."
            $card.Button.Text = $(if ($mineTrack) { 'Up to date' } else { 'Switch to it' })
            $card.Button.Enabled = -not $mineTrack
        } elseif ($have) {
            $card.Detail.Text = "You have $have$(if ($mineTrack) { ' (this install)' } else { " in $($row.Folder)" }): $($r.tag_name) is newer."
            $card.Button.Text = "Update to $($r.tag_name)"
            $card.Button.Enabled = $true
        } else {
            $card.Detail.Text = "Not installed. Installs into a folder of its own beside this one, with your settings copied."
            $card.Button.Text = "Install $($r.tag_name)"
            $card.Button.Enabled = $true
        }
    }
}
$landingTimer = New-Object System.Windows.Forms.Timer
$landingTimer.Interval = 250
$script:landingFetch = $null
function Start-ReleaseCards {
    if (-not (Test-UpdateApiConfigured)) { Update-ReleaseCards; return }
}
$landingTimer.Add_Tick({
    $f = $script:landingFetch
    if (-not $f -or -not $f.Task.IsCompleted) { return }
    $landingTimer.Stop()
    $script:landingFetch = $null
    try {
        if ($f.Task.Status -ne 'RanToCompletion') { throw $(if ($f.Task.Exception) { $f.Task.Exception.GetBaseException().Message } else { 'timed out' }) }
        $script:landingReleases = @($f.Task.Result | ConvertFrom-Json | ForEach-Object { $_ })
        Update-ReleaseCards
    } catch { Update-ReleaseCards ([string]$_) } finally { try { $f.Client.Dispose() } catch { } }
})
# The card's button: this install updated when it is of the track; another install of the track updated
# (or its launcher opened when it is the newest already); else the newest installed in a folder of its own.
# The shared launcher started again in place on $track's install (its current version, or $folder after
# a rollback): one window for both tracks. From an install's own launcher too: it opens the shared one.
function Restart-InLauncher([string]$track) {
    if ($track) { Set-ActiveTrack $track }
    try { [void](Save-Choices) } catch { }
    foreach ($l in @(Sync-Hub $Root)) { $out.AppendText("$l`r`n") }
    $hubLauncher = Join-Path $HubDir 'bin\launcher.ps1'
    $script_ = if (Test-Path -LiteralPath $hubLauncher) { $hubLauncher } else { Join-Path $PSScriptRoot 'launcher.ps1' }
    $at = "$($form.Location.X),$($form.Location.Y)"
    Start-Process powershell -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-STA', '-File', "`"$script_`"", '-Hub', '-At', $at)
    $form.Close()
}
function Switch-LauncherTrack([string]$track) {
    if (-not (Get-TrackFolder $track)) { Get-NewestOfTrack $track; return }
    if (@(Get-GameProcesses).Count) { [void][System.Windows.Forms.MessageBox]::Show('The game is running: close it, then switch.', 'velo'); return }
    if ($track -eq 'experimental') {
        $bj = Read-BuildJson (Get-TrackFolder $track)
        if ($bj -and $bj.version -and -not (Confirm-ExperimentalBehind ([string]$bj.version))) { return }
    }
    Restart-InLauncher $track
}
# Rollback: one of the versions of $track kept (the last $RollbackKeep updates since RC8.2), chosen from a list.
function Show-Rollback([string]$track) {
    $hist = @(Get-TrackHistory $track)
    if (-not $hist.Count) {
        [void][System.Windows.Forms.MessageBox]::Show("No older version of $($TrackNames[$track]) is kept yet.`r`n`r`nRollback starts with RC8.2: from its next update on, the last $RollbackKeep versions of each track are kept, each in a folder of its own with its settings and shader cache, and you can go back to any of them here.", 'Roll back', 'OK', 'Information')
        return
    }
    if (@(Get-GameProcesses).Count) { [void][System.Windows.Forms.MessageBox]::Show('The game is running: close it, then roll back.', 'velo'); return }
    $f = New-Object System.Windows.Forms.Form
    Set-VeloWindow $f
    $f.Text = "Roll back $($TrackNames[$track])"
    $f.FormBorderStyle = 'FixedDialog'; $f.MaximizeBox = $false; $f.MinimizeBox = $false
    $f.StartPosition = 'CenterParent'; $f.BackColor = $Theme.Back; $f.ForeColor = $Theme.Text
    $f.ClientSize = New-Object System.Drawing.Size(620, 250)
    $cur = Read-BuildJson (Get-TrackFolder $track)
    $l = New-Object System.Windows.Forms.Label
    $l.Text = "Now: $(if ($cur) { $cur.version } else { 'its current build' }). Go back to one of these (its own settings, shader cache and logs as they were; the current one is kept and offered here too):"
    $l.Location = New-Object System.Drawing.Point(12, 10); $l.Size = New-Object System.Drawing.Size(596, 36)
    $f.Controls.Add($l)
    $list = New-Object System.Windows.Forms.ListBox
    $list.Location = New-Object System.Drawing.Point(12, 50); $list.Size = New-Object System.Drawing.Size(596, 140)
    $list.BackColor = $Theme.Field; $list.ForeColor = $Theme.Text
    foreach ($h in $hist) { $bj = Read-BuildJson $h; [void]$list.Items.Add("$(if ($bj) { $bj.version } else { '?' })    $h") }
    $list.SelectedIndex = 0
    $f.Controls.Add($list)
    $ok = New-Object System.Windows.Forms.Button
    $ok.Text = 'Roll back'; $ok.DialogResult = 'OK'; $ok.Size = New-Object System.Drawing.Size(140, 30)
    $ok.Location = New-Object System.Drawing.Point(314, 204)
    $no = New-Object System.Windows.Forms.Button
    $no.Text = 'Cancel'; $no.DialogResult = 'Cancel'; $no.Size = New-Object System.Drawing.Size(140, 30)
    $no.Location = New-Object System.Drawing.Point(468, 204)
    $f.Controls.AddRange(@($ok, $no)); $f.AcceptButton = $ok; $f.CancelButton = $no
    $answer = $f.ShowDialog($form); $i = $list.SelectedIndex; $f.Dispose()
    if ($answer -ne 'OK' -or $i -lt 0) { return }
    foreach ($line in @(Switch-TrackVersion $track $hist[$i])) { $out.AppendText("$line`r`n") }
    Restart-InLauncher $track
}

# An Experimental build older than the newest Release Candidate (by release time on the configured update host) lacks the
# stable build's fixes: installing, switching to or playing it waits for a warning the user ticks and accepts,
# once per build (experimental-behind-ok.txt beside bin\). $releases: the release list ($null: the landing
# cards', if fetched; not known: not blocked).
$expBehindOk = Join-Path $Root 'experimental-behind-ok.txt'
function Get-ExperimentalBehind([string]$tag, [object[]]$releases = $null) {
    if (-not $releases) { $releases = $script:landingReleases }
    if (-not $tag -or -not $releases -or (Get-BuildTrack $tag) -ne 'experimental') { return $null }
    $rc = Select-TrackRelease $releases 'rc'
    $exp = @($releases | Where-Object { $_.tag_name -eq $tag })[0]
    if (-not $rc -or -not $exp) { return $null }
    if ((Get-ReleaseTime $exp) -lt (Get-ReleaseTime $rc)) { return $rc }
    $null
}
function Confirm-ExperimentalBehind([string]$tag, [object[]]$releases = $null) {
    $rc = Get-ExperimentalBehind $tag $releases
    if (-not $rc) { return $true }
    try { if ((Test-Path -LiteralPath $expBehindOk) -and (@(Get-Content -LiteralPath $expBehindOk) -contains $tag)) { return $true } } catch { }
    $f = New-Object System.Windows.Forms.Form
    Set-VeloWindow $f
    $f.Text = 'Experimental is behind the Release Candidate'
    $f.FormBorderStyle = 'FixedDialog'; $f.MaximizeBox = $false; $f.MinimizeBox = $false
    $f.StartPosition = 'CenterParent'; $f.BackColor = $Theme.Back; $f.ForeColor = $Theme.Text
    $f.ClientSize = New-Object System.Drawing.Size(600, 250)
    $l = New-Object System.Windows.Forms.Label
    $l.Text = "Experimental $tag is older than the stable Release Candidate $($rc.tag_name).`r`n`r`nIt does not have the Release Candidate's fixes and changes, and may have problems they solved. Unless you were asked to test this build, use the Release Candidate.`r`n`r`nTo go on with Experimental, tick the box below."
    $l.Location = New-Object System.Drawing.Point(14, 12); $l.Size = New-Object System.Drawing.Size(572, 130)
    $f.Controls.Add($l)
    $cb = New-Object System.Windows.Forms.CheckBox
    $cb.Text = "I understand $tag is behind the stable release ($($rc.tag_name))"
    $cb.Location = New-Object System.Drawing.Point(14, 150); $cb.Size = New-Object System.Drawing.Size(572, 26)
    $cb.ForeColor = $Theme.Warn
    $f.Controls.Add($cb)
    $ok = New-Object System.Windows.Forms.Button
    $ok.Text = 'Continue'; $ok.DialogResult = 'OK'; $ok.Size = New-Object System.Drawing.Size(140, 30)
    $ok.Location = New-Object System.Drawing.Point(296, 204); $ok.Enabled = $false
    $cb.Tag = $ok
    $cb.Add_CheckedChanged({ $this.Tag.Enabled = $this.Checked })
    $no = New-Object System.Windows.Forms.Button
    $no.Text = 'Cancel'; $no.DialogResult = 'Cancel'; $no.Size = New-Object System.Drawing.Size(140, 30)
    $no.Location = New-Object System.Drawing.Point(446, 204)
    $f.Controls.AddRange(@($ok, $no)); $f.CancelButton = $no
    $answer = $f.ShowDialog($form); $ticked = $cb.Checked; $f.Dispose()
    if ($answer -ne 'OK' -or -not $ticked) { return $false }
    try { Add-Content -LiteralPath $expBehindOk -Value $tag -Encoding ascii } catch { }
    $true
}
function Get-NewestOfTrack([string]$track) {
    if (-not (Test-UpdateApiConfigured)) {
        if ($out) { $out.AppendText("Auto-updates disabled; check GitHub releases.`r`n") }
        return
    }
    if (-not $script:landingReleases) { return }
    $r = Select-TrackRelease $script:landingReleases $track
    if (-not $r) { return }
    if ($track -eq 'experimental' -and -not (Confirm-ExperimentalBehind $r.tag_name)) { return }
    $installed = Get-InstalledBuild $Root
    if ($installed -and (Get-BuildTrack $installed.Version) -eq $track) {
        if ($installed.Version -eq $r.tag_name) { return }
        $json = ''
        $vj = @($r.assets | Where-Object { $_.name -eq 'version.json' })[0]
        if ($vj) { try { $json = [string](Invoke-WebRequest -UseBasicParsing -TimeoutSec 10 -Uri $vj.browser_download_url -Headers @{ 'User-Agent' = 'velo-launcher' }).Content } catch { } }
        $script:pendingUpdate = [pscustomobject]@{ Release = $r; Verdict = (Get-ShaderVerdict $json $installed) }
        Invoke-Update
        return
    }
    $row = Get-TrackRow $track
    if ($row.Folder -and -not $row.Mine) {
        $b = Read-BuildJson $row.Folder
        if ($b -and [string]$b.version -eq $r.tag_name) { Invoke-Track $track; return }
        $asset = Get-PackageAssets $r
        $q = "Update the $($TrackNames[$track]) install in`r`n$($row.Folder)`r`nfrom $(if ($b) { $b.version } else { 'its build' }) to $($r.tag_name)? A {0:N0} MB download. Its settings, saves, shader cache and mods are kept." -f ($asset.Size / 1MB)
        if ($null -eq (Show-TrackQuestion "Update $($TrackNames[$track])" $q '' 'Update')) { return }
        $form.Cursor = [System.Windows.Forms.Cursors]::WaitCursor
        try {
            # (RC8.2 on: a version folder of its own; the version it had stays for rollback.)
            $target = New-TrackFolderPath $track $r.tag_name $true
            $lines = Install-TrackBuild $track $r $target $row.Folder
            $out.AppendText((@($lines) -join "`r`n") + "`r`n")
            Update-Tracks; Update-ReleaseCards
            if ([System.Windows.Forms.MessageBox]::Show("$($TrackNames[$track]) is now $($r.tag_name) in $target.`r`n`r`nSwitch to it now?", 'velo', 'YesNo') -eq 'Yes') {
                Restart-InLauncher $track
            }
        } catch {
            $out.AppendText("$($TrackNames[$track]): not updated: $($_.Exception.Message)`r`n")
            if ($wizard -and $wizard.Visible) { $wzHomeState.Text = "Not updated: $($_.Exception.Message)" }
        } finally { $form.Cursor = [System.Windows.Forms.Cursors]::Default }
        return
    }
    Invoke-Track $track
    Update-ReleaseCards
}

$script:page = New-Page 'Setup'
$cardText = "Graphics card: $gpu" + $(if ($driver) { " (driver $driver)" } else { '' }) + "    Monitor: $monitor" + $(if ($refresh) { " at $refresh Hz" } else { '' })
$cl = Add-Label $cardText 12
$cl.Font = New-Object System.Drawing.Font('Segoe UI', 9, [System.Drawing.FontStyle]::Bold)
$setupHint = Add-Label 'This replaces configure.cmd. Choose the game''s folder once; the other steps are for NVIDIA cards and can be done at any time.' 34 10 1100 $true
# The newest Release Candidate and Experimental build, each with a button to get it.
New-ReleaseCard $script:page 'rc' 10 58 555 70 | Out-Null
New-ReleaseCard $script:page 'experimental' 575 58 555 70 | Out-Null

$script:y = 142
Add-Label 'Title folder (the one with MicrosoftGame.config)' ($script:y + 3) 10 330 | Out-Null
$gameBox = New-Object System.Windows.Forms.TextBox
$gameBox.Location = New-Object System.Drawing.Point(345, $script:y)
$gameBox.Size = New-Object System.Drawing.Size(560, 24)
# The game found on this PC (setup.ps1 Find-GameDir) when no folder is set yet, or the set one is gone: set
# at once (it holds MicrosoftGame.config), said on the Setup tab.
$script:gameFound = ''
if (-not ((Get-GameDir) -and (Test-GameDir (Get-GameDir)))) {
    try { $script:gameFound = Find-GameDir } catch { }
    if ($script:gameFound) { try { [void](Set-GameDir $script:gameFound 6>$null) } catch { $script:gameFound = '' } }
}
$gameBox.Text = [string](Get-GameDir)
$script:page.Controls.Add($gameBox)
$browse = New-Object System.Windows.Forms.Button
$browse.Text = 'Browse...'
$browse.Location = New-Object System.Drawing.Point(915, ($script:y - 1))
$browse.Size = New-Object System.Drawing.Size(90, 26)
$script:page.Controls.Add($browse)
$useDir = New-Object System.Windows.Forms.Button
$useDir.Text = 'Use this folder'
$useDir.Location = New-Object System.Drawing.Point(1010, ($script:y - 1))
$useDir.Size = New-Object System.Drawing.Size(120, 26)
$script:page.Controls.Add($useDir)
$script:y += 40

# Status rows: a label that says how it is now, and a button that does the step.
$status = @{}
function Add-Step([string]$name, [string]$title, [string]$button) {
    Add-Label $title ($script:y + 5) 10 330 | Out-Null
    $s = Add-Label '' ($script:y + 5) 345 560
    # A long state ends in "..." with the whole of it on pointing (paths and version lists ran out of the row).
    $s.AutoEllipsis = $true
    $b = New-Object System.Windows.Forms.Button
    $b.Text = $button
    $b.Location = New-Object System.Drawing.Point(915, $script:y)
    $b.Size = New-Object System.Drawing.Size(215, 28)
    $script:page.Controls.Add($b)
    $status[$name] = $s
    $script:y += 36
    $b
}
$bStream = Add-Step 'streamline' 'NVIDIA Streamline (DLSS frame generation)' 'Download Streamline'
$bHeap = Add-Step 'heap' 'NVIDIA shader heap (REQUIRED: 2048 MiB)' 'Apply 2048 MiB Shader Heap (Admin)'
$bPref = Add-Step 'pref' 'Windows graphics preference for velo.exe' 'Use high-performance GPU'
$bHags = Add-Step 'hags' 'Hardware-accelerated GPU scheduling' 'Open graphics settings'
$bNr = Add-Step 'nr' 'DLSS 5 model (not included)' 'Add DLSS 5 model...'
$bNr.Visible = $false
$bDlssVer = Add-Step 'dlssver' 'DLSS and Streamline versions (installed)' 'View versions...'
$bDlssVer.Add_Click({ Show-DlssVersions; $status['dlssver'].Text = Get-DlssVersionsText })
$bVise = Add-Step 'plugins' 'Optional plugins (mods\ folder)' 'Open mods folder'
# External plugins are user-supplied in the mods\ folder.
$bVise.Visible = $false
$bSaves = Add-Step 'saves' 'Game saves from other builds' 'Import saves...'
$bUpdate = Add-Step 'update' 'Updates' 'Disabled (local build)'
$status['update'].Text = 'Auto-updates disabled; check GitHub releases'
$bUpdate.Visible = $false
$trackButtons = @{}
$trackButtons['rc'] = Add-Step 'track_rc' 'Release Candidate track' 'Disabled'
$trackButtons['experimental'] = Add-Step 'track_experimental' 'Experimental track' 'Disabled'
$trackButtons['rc'].Visible = $false
$trackButtons['experimental'].Visible = $false
# The start: which console, the movies, the shaders before the game, updates (left, then right).
$script:y += 10
$startTop = $script:y
$script:col = 0
Add-Heading 'Start'
$consoles = @(@('Xbox Series X (best picture, 12 GB+ video memory)', 'x'), @('Xbox Series S (for cards with 8 GB)', 's'))
$cConsole = Add-Choice '_console' 'Console' $consoles $console 'Which Xbox the game thinks it runs on. Series X: full detail and textures (12 GB+ of video memory). Series S: lower detail for 8 GB cards. Ultrawide and 16:10 sizes need the Series X.'
Add-Choice 'movies' 'Intro and movies' @(@('Play them (the game''s)', 'off'), @('Skip the intro', 'intro'), @('Skip logos and intros', 'once'), @('Skip every movie', 'all')) 'off' 'Skip the intro: straight to the menu, no later movie skipped. Logos and intros: startup logos and intro only (keeps in-world TVs playing). Every movie: the looping menu backgrounds too, which then stay dark. Controls Bink movie playback.' | Out-Null
$leftEnd = $script:y
$script:col = 570; $script:y = $startTop + 26
Start-Group
Add-Choice 'precompile' 'Precompile before start' $onOff 'off' '' | Out-Null
Add-Choice 'updates' 'Updates' @(@('Disabled (local build)', 'off')) 'off' '' | Out-Null
Set-GroupVisible (Stop-Group) $false
Add-Choice 'launcher_language' 'Launcher language' @(@('Windows'' language (default)', 'auto'), @('English', 'en'), @('Deutsch', 'de'), @('Français', 'fr'), @('Español', 'es'), @('Português (Brasil)', 'pt-BR'), @('Italiano', 'it'), @('Polski', 'pl'), @('Türkçe', 'tr'), @('Русский', 'ru'), @('日本語', 'ja'), @('한국어', 'ko'), @('简体中文', 'zh-CN'), @('繁體中文', 'zh-TW')) 'auto' 'The launcher''s labels, buttons and lists in this language (the longer explanations stay English); taken at the launcher''s next start. The game''s F10 menu has its own: F10 > Interface > Language.' | Out-Null
$script:y = [Math]::Max($leftEnd, $script:y) + 6
$script:col = 0
Add-Label 'Output' $script:y 10 200 | Out-Null
$script:y += 20
$out = New-Object System.Windows.Forms.TextBox
$out.Multiline = $true
$out.ReadOnly = $true
$out.ScrollBars = 'Vertical'
$out.Font = New-Object System.Drawing.Font('Consolas', 9)
$out.Location = New-Object System.Drawing.Point(10, $script:y)
$out.Size = New-Object System.Drawing.Size(550, 230)
$script:page.Controls.Add($out)
# This build's notes (bin\whats-new.md: only what changed in it), beside the output.
$whatsNewLabel = Add-Label 'What''s new in this build' ($script:y - 20) 580 550
$whatsNew = New-WhatsNewBox 580 $script:y 550 230
$script:page.Controls.Add($whatsNew)

function Update-Status {
    $dir = Get-GameDir
    $useDir.Enabled = $true
    $status['streamline'].Text = if (Test-Streamline) { 'In the package (bin\streamline)' } elseif ($isNvidia) { 'Streamline runtime incomplete (install it here to use Skodar or Streamline frame generation)' } else { 'Not needed (no NVIDIA card)' }
    $bStream.Enabled = $isNvidia -and -not (Test-Streamline)
    if ($isNvidia) {
        $activeExe = Get-ActiveVeloExe -BinDir $Bin -RootDir $Root
        $mb = Get-ShaderHeapMb -ExePath $activeExe
        $want = Get-WantedShaderHeapMb
        $status['heap'].Text = if ($mb -ge $want) { "$mb MiB (set)" } elseif ($mb) { "REQUIRED MISSING: $mb MiB -- $want MiB required (build will be unstable without it)" } else { "REQUIRED MISSING: 512 MiB default -- $want MiB required (build will be unstable without it)" }
        $status['heap'].ForeColor = if ($mb -ge $want) { $Theme.Text } else { $Theme.Warn }
        $bHeap.Enabled = $mb -lt $want
    } else { $status['heap'].Text = 'Not needed (no NVIDIA card)'; $status['heap'].ForeColor = $Theme.Text; $bHeap.Enabled = $false }
    $two = @(Get-Gpus).Count -ge 2
    $status['pref'].Text = if (Test-GpuPreference) { "High performance (set$(if ($script:prefAuto) { ' automatically' }))" } elseif ($script:prefError) { "Not set automatically ($($script:prefError)): use the button" } else { 'Not set: Windows may pick the built-in GPU' }
    $bPref.Enabled = -not (Test-GpuPreference)
    $hags = Get-HagsStatus
    $status['hags'].Text = $hags.StatusText
    $bHags.Enabled = -not ($hags.Enabled -and $hags.Explicit)
    $nrHave = @('standard', 'fp16') | Where-Object {
        $d = Join-Path $Bin "dlssnr\$_"
        (Test-Path -LiteralPath (Join-Path $d 'nvngx_dlssnr.dll')) -or @(Get-ChildItem -LiteralPath $d -Filter *.rar -ErrorAction SilentlyContinue).Count
    }
    $status['nr'].Text = if ($nrHave) { "Added: $($nrHave -join ', ') (Picture tab turns it on)" } else { 'Not added: the newest and the patched build for RTX 20, 30 and 40 can be added locally (Add DLSS 5 model...)' }
    if ($status.Contains('dlssver')) { $status['dlssver'].Text = if ($isNvidia) { Get-DlssVersionsText } else { 'NVIDIA cards only' } }
    $status['plugins'].Text = 'Place optional .dll / .asi plugins in mods\ or bin\mods\.'
    $tabs.TabPages[0].Text = if ($dir -and (Test-GameDir $dir)) { 'Setup' } else { 'Setup (!)' }
    if (Get-Command Update-SavesStatus -ErrorAction SilentlyContinue) { Update-SavesStatus }
    if (Get-Command Update-ModsPage -ErrorAction SilentlyContinue) { Update-ModsPage }
    if (Get-Command Update-Sidebar -ErrorAction SilentlyContinue) { Update-Sidebar }
}
function Get-PluginVersion { $null }
function Install-PluginBundle([string]$zip) { 'Place optional plugins in mods\.' }
# Runs a step of setup.ps1 and shows what it wrote.
function Invoke-Step([scriptblock]$step) {
    $form.Cursor = [System.Windows.Forms.Cursors]::WaitCursor
    try {
        $lines = & $step 6>&1 | Where-Object { $_ -isnot [bool] } | ForEach-Object { "$_" }
        $out.AppendText((($lines -join "`r`n") + "`r`n"))
    } catch {
        $out.AppendText("$($_.Exception.Message)`r`n")
    } finally {
        $form.Cursor = [System.Windows.Forms.Cursors]::Default
        Update-Status
    }
}
$browse.Add_Click({
    $d = New-Object System.Windows.Forms.FolderBrowserDialog
    $d.Description = 'The GDK title folder: the one with MicrosoftGame.config'
    if ($gameBox.Text -and (Test-Path -LiteralPath $gameBox.Text)) { $d.SelectedPath = $gameBox.Text }
    elseif ($f_ = Find-GameDir) { $d.SelectedPath = $f_ }
    if ($d.ShowDialog() -eq 'OK') {
        $gameBox.Text = $d.SelectedPath
        Invoke-Step { [void](Set-GameDir $gameBox.Text) }
    }
})
$useDir.Add_Click({ Invoke-Step { [void](Set-GameDir $gameBox.Text) } })
$bStream.Add_Click({ $out.AppendText("Streamline: downloading, this can take a few minutes...`r`n"); $form.Refresh(); Invoke-Step { [void](Get-Streamline -Yes) } })
$bHeap.Add_Click({ Invoke-Step { [void](Set-ShaderHeap -Yes -ExePath (Get-ActiveVeloExe -BinDir $Bin -RootDir $Root)) } })
$bPref.Add_Click({ Invoke-Step { [void](Set-GpuPreference -Yes -Always) } })
# velo.exe on the high-performance GPU, by itself, at each start where it isn't (a per-user setting, no
# admin); the button stays for when this fails.
$script:prefAuto = $false; $script:prefError = ''
if (-not (Test-GpuPreference)) {
    try { [void](Set-GpuPreference -Yes -Always 6>$null); $script:prefAuto = Test-GpuPreference } catch { $script:prefError = $_.Exception.Message }
}
$bHags.Add_Click({ Start-Process 'ms-settings:display-advancedgraphics' })
# ---- GraphicsMods: the files velo can't ship (GraphicsMods.7z, from the community), taken only by checksum ----
# bin\graphicsmods.sha256 lists every file the launcher accepts from the pack (its folder's paths); a file is used only
# when its SHA-256 is on that list. The pack is chosen once (the .7z, or SHA256SUMS.txt in its unpacked folder) and
# remembered in graphicsmods-source.txt beside bin\. A .7z is read with Windows' own tar (Windows 11), else 7-Zip.
$gmSums = Join-Path $Bin 'graphicsmods.sha256'
$gmSource = Join-Path $Root 'graphicsmods-source.txt'
function Get-GraphicsModsSums {
    $m = @{}
    if (Test-Path -LiteralPath $gmSums) {
        foreach ($l in Get-Content -LiteralPath $gmSums) { if ($l -match '^([0-9a-f]{64})\s+\*?(.+)$') { $m[$Matches[2].Trim().Replace('\', '/')] = $Matches[1] } }
    }
    $m
}
function Test-GraphicsModsFile([string]$path, [string]$rel) {
    $want = (Get-GraphicsModsSums)[$rel]
    $want -and (Test-Path -LiteralPath $path) -and (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant() -eq $want
}
# Optional user-supplied local graphics runtime pack, verified by SHA-256 against bin\graphicsmods.sha256.
$gmUrl = ''
$gmDownloaded = Join-Path $env:LOCALAPPDATA 'velo\GraphicsRuntime.7z'
$gmAssetBase = ''
# A pack path's prefix -> its own archive and what to call it.
$gmAssets = [ordered]@{
    'dlss-nr/nvngx_dlssnr_2026_10_16/'                     = @('nvngx_dlssnr_2026_10_16.7z', 'the DLSS 5 model (RTX 50)')
    'dlss-nr/nvngx_dlssnr_compat-fp16-310_9_16-cuda13_4_3/' = @('nvngx_dlssnr_compat-fp16-310_9_16-cuda13_4_3.7z', 'the DLSS 5 model, FP16 build (RTX 20, 30 and 40)')
    'reflex2-latewarp/'                                    = @('reflex2-latewarp.7z', 'Reflex 2 Frame Warp')
}
function Get-GraphicsModsAsset([string]$rel) { foreach ($k in $gmAssets.Keys) { if ($rel.StartsWith($k)) { return $gmAssets[$k] } }; $null }
# $url downloaded to $dest (the window kept alive, progress on the status line); $dest, or $null.
function Save-GraphicsModsDownload([string]$url, [string]$dest, [string]$what) {
    $part = "$dest.part"
    New-Item -ItemType Directory -Force (Split-Path -Parent $dest) | Out-Null
    Add-Type -AssemblyName System.Net.Http
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $client = [System.Net.Http.HttpClient]::new()
    $client.Timeout = [TimeSpan]::FromMinutes(60)
    $client.DefaultRequestHeaders.UserAgent.ParseAdd('velo-launcher')
    $form.Cursor = [System.Windows.Forms.Cursors]::WaitCursor
    try {
        $response = $client.GetAsync($url, [System.Net.Http.HttpCompletionOption]::ResponseHeadersRead).GetAwaiter().GetResult()
        if (-not $response.IsSuccessStatusCode) { throw "the download was refused ($([int]$response.StatusCode))" }
        $size = [long]$response.Content.Headers.ContentLength
        $in = $response.Content.ReadAsStreamAsync().GetAwaiter().GetResult()
        $file = [IO.File]::Create($part)
        try {
            $buffer = New-Object byte[] (1MB); $done = 0L; $shown = -1
            while (($n = $in.Read($buffer, 0, $buffer.Length)) -gt 0) {
                $file.Write($buffer, 0, $n); $done += $n
                $pct = if ($size -gt 0) { [int](100 * $done / $size) } else { 0 }
                if ($pct -ne $shown) { $shown = $pct; Set-SaveState ("Downloading {0}: {1:N0} of {2:N0} MB ({3}%)" -f $what, ($done / 1MB), ($size / 1MB), $pct) }
                [System.Windows.Forms.Application]::DoEvents()
            }
        } finally { $file.Dispose(); $in.Dispose() }
        if ($size -gt 0 -and (Get-Item -LiteralPath $part).Length -ne $size) { throw 'the download ended early: try again' }
        Move-Item -LiteralPath $part -Destination $dest -Force
        Set-SaveState "Downloaded $what (each file is checked by its checksum before it is used)"
        $dest
    } catch {
        Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
        [void][System.Windows.Forms.MessageBox]::Show("Could not download $($what): $($_.Exception.Message)`r`n`r`n$url", 'GraphicsMods')
        $null
    } finally { $client.Dispose(); $form.Cursor = [System.Windows.Forms.Cursors]::Default }
}
function Save-GraphicsModsPack { Save-GraphicsModsDownload $gmUrl $gmDownloaded 'the GraphicsMods pack' }
# The file $rel (its leaf name) taken out of a .7z ($archive) or a folder, with its checksum on the list; its path in
# $tmp (or the folder), or $null. Windows' tar reads .7z on Windows 11; else 7-Zip.
function Get-GraphicsModsFromSource([string]$src, [string]$rel, [string]$tmp) {
    if (Test-Path -LiteralPath $src -PathType Container) {
        $f = Join-Path $src ($rel.Replace('/', '\'))
        if (Test-GraphicsModsFile $f $rel) { return $f }
        return @(Get-ChildItem -LiteralPath $src -Recurse -File -Filter (Split-Path -Leaf $rel) -ErrorAction SilentlyContinue | Where-Object { Test-GraphicsModsFile $_.FullName $rel })[0].FullName
    }
    $leaf = Split-Path -Leaf $rel
    # Every entry of that name (an archive of one part has no pack folders): each checked below.
    $entries = @(& tar.exe -tf $src 2>$null | Where-Object { (Split-Path -Leaf $_.Replace('/', '\').TrimEnd('\')) -eq $leaf })
    foreach ($e in $entries) { & tar.exe -xf $src -C $tmp $e 2>$null }
    $seven = $null
    if (-not @(Get-ChildItem -LiteralPath $tmp -Recurse -File).Count) {
        $seven = @("$env:ProgramFiles\7-Zip\7z.exe", "${env:ProgramFiles(x86)}\7-Zip\7z.exe") | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
        if ($seven) { & $seven x $src "-o$tmp" -y -r $leaf 2>&1 | Out-Null }
    }
    $found = @(Get-ChildItem -LiteralPath $tmp -Recurse -File -Filter $leaf | Where-Object { Test-GraphicsModsFile $_.FullName $rel })[0].FullName
    if (-not $found -and -not $entries.Count -and -not $seven) { throw "this Windows can't open .7z files: install 7-Zip, or unpack $(Split-Path -Leaf $src) (Windows 11's Extract All) and choose the file in its folder" }
    $found
}
# The whole pack: the one chosen before, else the one downloaded before, else downloaded now (or, No, chosen by
# hand: a .7z or the unpacked folder); $null when none.
function Get-GraphicsModsSource([switch]$Ask) {
    if (-not $Ask -and (Test-Path -LiteralPath $gmSource)) {
        $s = ([string](Get-Content -LiteralPath $gmSource -TotalCount 1)).Trim()
        if ($s -and (Test-Path -LiteralPath $s)) { return $s }
    }
    if (-not $Ask -and (Test-Path -LiteralPath $gmDownloaded)) { return $gmDownloaded }
    $a = [System.Windows.Forms.MessageBox]::Show("Choose a local optional graphics runtime archive or unpacked folder you already have (verified by SHA-256 against bin\graphicsmods.sha256).", 'GraphicsMods pack', 'YesNoCancel')
    if ($a -eq 'Cancel') { return $null }
    if ($a -eq 'Yes') {
        $s = Save-GraphicsModsPack
        if ($s) { try { Set-Content -LiteralPath $gmSource -Value $s -Encoding UTF8 } catch { } }
        return $s
    }
    $d = New-Object System.Windows.Forms.OpenFileDialog
    $d.Title = 'The GraphicsMods pack: GraphicsMods.7z, or SHA256SUMS.txt in its unpacked folder'
    $d.Filter = 'GraphicsMods pack (GraphicsMods.7z, SHA256SUMS.txt)|*.7z;SHA256SUMS.txt|All files|*.*'
    if ($d.ShowDialog() -ne 'OK') { return $null }
    $s = if ($d.FileName -like '*.7z') { $d.FileName } else { Split-Path -Parent $d.FileName }
    try { Set-Content -LiteralPath $gmSource -Value $s -Encoding UTF8 } catch { }
    $s
}
# Pack file $rel (e.g. dlss-nr/.../nvngx_dlssnr.dll) copied to $dest when its checksum is on the list; $true when
# done. Where it is, in order: a pack chosen or downloaded before; its own archive (downloaded once, asked first);
# the whole pack (asked).
function Install-GraphicsModsFile([string]$rel, [string]$dest) {
    if (-not (Get-GraphicsModsSums)[$rel]) { throw "$rel is not a file the launcher accepts (bin\graphicsmods.sha256)" }
    $asset = Get-GraphicsModsAsset $rel
    $sources = [System.Collections.Generic.List[object]]::new()
    foreach ($known in @($(if (Test-Path -LiteralPath $gmSource) { ([string](Get-Content -LiteralPath $gmSource -TotalCount 1)).Trim() }), $gmDownloaded)) {
        if ($known -and (Test-Path -LiteralPath $known)) { $sources.Add(@('have', $known)) }
    }
    if ($asset) { $sources.Add(@('asset', $asset)) }
    $sources.Add(@('pack', $null))
    foreach ($s in $sources) {
        $src = switch ($s[0]) {
            'have' { $s[1] }
            'asset' {
                $file = Join-Path $env:LOCALAPPDATA "velo\$($s[1][0])"
                if (Test-Path -LiteralPath $file) { $file }
                elseif ($false) { } else { $null }
            }
            'pack' { Get-GraphicsModsSource -Ask }
        }
        if (-not $src) { continue }
        $tmp = Join-Path ([IO.Path]::GetTempPath()) ('velo-gm-' + [guid]::NewGuid().ToString('N'))
        try {
            New-Item -ItemType Directory -Force $tmp | Out-Null
            $form.Cursor = [System.Windows.Forms.Cursors]::WaitCursor
            $found = Get-GraphicsModsFromSource $src $rel $tmp
            if ($found) {
                New-Item -ItemType Directory -Force (Split-Path -Parent $dest) | Out-Null
                Copy-Item -LiteralPath $found -Destination $dest -Force
                if (Test-GraphicsModsFile $dest $rel) { return $true }
            }
        } catch {
            [void][System.Windows.Forms.MessageBox]::Show("GraphicsMods: $($_.Exception.Message)", 'GraphicsMods')
            return $false
        } finally {
            $form.Cursor = [System.Windows.Forms.Cursors]::Default
            Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
        }
        if ($s[0] -eq 'pack') { break }
    }
    [void][System.Windows.Forms.MessageBox]::Show("$(Split-Path -Leaf $rel) could not be found with a checksum the launcher accepts (bin\graphicsmods.sha256).", 'GraphicsMods')
    $false
}
# The DLSS 5 model that suits this card put in place: the standard build for RTX 50 (in the package; the pack's
# where it is missing), the FP16 build from the pack for every other card. $true when the build is there.
$gmNrStandard = 'dlss-nr/nvngx_dlssnr_2026_10_16/nvngx_dlssnr.dll'
$gmNrFp16 = 'dlss-nr/nvngx_dlssnr_compat-fp16-310_9_16-cuda13_4_3/nvngx_dlssnr.dll'
function Install-DlssNrForCard([bool]$rtx50) {
    $build = if ($rtx50) { 'standard' } else { 'fp16' }
    $dest = Join-Path $Bin "dlssnr\$build\nvngx_dlssnr.dll"
    $rel = if ($rtx50) { $gmNrStandard } else { $gmNrFp16 }
    if (-not (Test-GraphicsModsFile $dest $rel)) {
        if (-not $rtx50) {
            Set-SaveState 'DLSS 5: your card is older than RTX 50, so it takes the FP16 build, from the GraphicsMods pack'
        }
        if (-not (Install-GraphicsModsFile $rel $dest)) { return $false }
    }
    Set-ChoiceValue 'dlss_nr_build' $build
    Set-ChoiceValue 'dlss_nr' 'on'
    $true
}
# RTX 40 can use the built-in unlock. RTX 20 and 30 need an existing external DLL.
function Test-MfgUnlockerAvailable([string]$GpuName, [string]$BinPath) {
    if ($GpuName -match 'RTX\s*40[0-9]{2}') { return $true }
    if ($GpuName -notmatch 'RTX\s*(20|30)[0-9]{2}') { return $false }
    return (Test-MfgUnlockerDll $BinPath)
}
function Test-WizardMfgOn([string]$Mode, [string]$GpuName, [string]$BinPath) {
    $Mode -eq 'on' -or ($Mode -eq 'auto' -and (Test-MfgUnlockerAvailable $GpuName $BinPath))
}
# Install the optional NGX provider from GraphicsMods when selected.
function Install-Reflex2 {
    foreach ($f in @('nvngx_latewarp.dll')) {
        $dest = Join-Path $Bin "reflex2\$f"
        $rel = "reflex2-latewarp/$f"
        if (Test-GraphicsModsFile $dest $rel) { continue }
        if (-not (Install-GraphicsModsFile $rel $dest)) { return $false }
    }
    $true
}

# Optional user-supplied DLSS-NR runtime binary picker (no external downloads).
$nrDiscordInvite = ''
$nrDiscordNewest = ''
$nrDiscordPatched = ''
function Show-DlssNrDiscord { $true }
# A DLSS 5 model file chosen and added (a .rar is unpacked) into bin\dlssnr\<standard|fp16>; $true when added.
function Add-DlssNrModel {
    $d = New-Object System.Windows.Forms.OpenFileDialog
    $d.Title = 'DLSS 5 model: nvngx_dlssnr.dll (RTX Remix 1.6), or the FP16 build''s .rar or .dll'
    $d.Filter = 'DLSS 5 model (*.dll;*.rar)|*.dll;*.rar'
    if ($d.ShowDialog() -ne 'OK') { return $false }
    $file = Get-Item -LiteralPath $d.FileName
    $build = if ($file.Name -match 'fp16|compat') { 'fp16' } else { 'standard' }
    $answer = [System.Windows.Forms.MessageBox]::Show("Add $($file.Name) as the $(if ($build -eq 'fp16') { 'unlocked (FP16, RTX 20/30/40)' } else { 'standard (RTX 50)' }) model? No: the other one.", 'DLSS 5 model', 'YesNoCancel')
    if ($answer -eq 'Cancel') { return $false }
    if ($answer -eq 'No') { $build = if ($build -eq 'fp16') { 'standard' } else { 'fp16' } }
    $dir = Join-Path $Bin "dlssnr\$build"
    New-Item -ItemType Directory -Force $dir | Out-Null
    $form.Cursor = [System.Windows.Forms.Cursors]::WaitCursor
    try {
        if ($file.Extension -ieq '.rar') {
            Copy-Item -LiteralPath $file.FullName $dir -Force
            & tar.exe -xf (Join-Path $dir $file.Name) -C $dir
            $found = Get-ChildItem -LiteralPath $dir -Recurse -Filter 'nvngx_dlssnr*.dll' | Select-Object -First 1
            if ($found -and $found.FullName -ne (Join-Path $dir 'nvngx_dlssnr.dll')) { Copy-Item -LiteralPath $found.FullName (Join-Path $dir 'nvngx_dlssnr.dll') -Force }
        } else {
            Copy-Item -LiteralPath $file.FullName (Join-Path $dir 'nvngx_dlssnr.dll') -Force
        }
        $out.AppendText("DLSS 5 model ($build): added from $($file.FullName)`r`n")
    } catch { $out.AppendText("DLSS 5 model: not added: $($_.Exception.Message)`r`n") }
    finally { $form.Cursor = [System.Windows.Forms.Cursors]::Default; Update-Status }
    Test-DlssNrBuild $build
}
# Whether that build's model is in place.
function Test-DlssNrBuild([string]$build) {
    $d = Join-Path $Bin "dlssnr\$build"
    (Test-Path -LiteralPath (Join-Path $d 'nvngx_dlssnr.dll'))
}
$bNr.Add_Click({ if (Show-DlssNrDiscord) { [void](Add-DlssNrModel) } })
$bVise.Add_Click({ Install-PluginBundleFromZip })
function Install-PluginBundleFromZip { [void][System.Windows.Forms.MessageBox]::Show('Place optional .dll / .asi plugins in the mods\ folder.', 'Plugins') }

# ================= HDR pictures in the launcher =================
# Windows Forms draws SDR only. With Windows HDR on, velo.exe hdr-view puts a window of its own over a picture
# box of ours (its child): a half-float scRGB swap chain, so an HDR picture shows as HDR. It shows what the
# watch file names (a .jxr, or a .lsrg the calibration writes), reads it again when it changes, and ends
# with the window it sits in. With Windows HDR off the picture boxes' SDR pictures show as before.
$script:hdrDisplay = $null
function Test-HdrDisplay([switch]$Again) {
    $script:hdrDisplay = $false
    $false
}
function Start-HdrView($control, [string]$watch) { $null }
function Stop-HdrView($proc) { if ($proc) { try { if (-not $proc.HasExited) { $proc.Kill() } } catch { } } }
function Set-HdrWatch([string]$watch, [string]$path) {
    try { [IO.File]::WriteAllText($watch, $path) } catch { }
}

# ================= screenshots (F11 in play with HDR on) =================
# Each F11 writes screenshots\velo <time>.jxr (the HDR picture, scRGB: Windows Photos shows it in HDR on an
# HDR screen) and a .png of it tone mapped to SDR. The list here shows the PNG; View in HDR hands the JXR to
# Windows Photos (its viewer is the one Windows has that shows HDR pictures as HDR).
$shotDir = Join-Path $Root 'screenshots'
function Get-Screenshots {
    @(Get-ChildItem -LiteralPath $shotDir -File -ErrorAction SilentlyContinue | Where-Object { $_.Extension -in '.jxr', '.png' } |
        Group-Object { $_.BaseName } | ForEach-Object {
            $jxr = $_.Group | Where-Object { $_.Extension -eq '.jxr' } | Select-Object -First 1
            $png = $_.Group | Where-Object { $_.Extension -eq '.png' } | Select-Object -First 1
            [pscustomobject]@{ Name = $_.Name; Jxr = $jxr; Png = $png; Time = ($_.Group | Sort-Object LastWriteTime -Descending | Select-Object -First 1).LastWriteTime }
        } | Sort-Object Time -Descending)
}
function Open-HdrPicture([string]$path) {
    # Photos by its own address first (the file's association may be the old Photo Viewer, which shows it SDR).
    try { Start-Process ('ms-photos:viewer?fileName=' + [Uri]::EscapeDataString($path)); return } catch { }
    try { Start-Process -FilePath $path } catch { [void][System.Windows.Forms.MessageBox]::Show("Windows could not open it: $($_.Exception.Message)", 'Screenshots') }
}
function Show-Screenshots {
    $d = New-Object System.Windows.Forms.Form
    Set-VeloWindow $d
    $d.Text = 'Screenshots'
    $d.ClientSize = New-Object System.Drawing.Size(1000, 520)
    $d.StartPosition = 'CenterParent'
    $d.FormBorderStyle = 'FixedDialog'; $d.MaximizeBox = $false; $d.MinimizeBox = $false
    $d.BackColor = $Theme.Back; $d.ForeColor = $Theme.Text
    $list = New-Object System.Windows.Forms.ListBox
    $list.Location = New-Object System.Drawing.Point(12, 12); $list.Size = New-Object System.Drawing.Size(260, 452)
    $list.BackColor = $Theme.Field; $list.ForeColor = $Theme.Text
    $d.Controls.Add($list)
    $pic = New-Object System.Windows.Forms.PictureBox
    $pic.Location = New-Object System.Drawing.Point(284, 12); $pic.Size = New-Object System.Drawing.Size(704, 396)
    $pic.SizeMode = 'Zoom'; $pic.BackColor = [System.Drawing.Color]::Black
    $d.Controls.Add($pic)
    $info = New-Object System.Windows.Forms.Label
    $info.Location = New-Object System.Drawing.Point(284, 414); $info.Size = New-Object System.Drawing.Size(704, 50)
    $info.ForeColor = $Theme.Muted
    $d.Controls.Add($info)
    $mk = {
        param([string]$text, [int]$x, [int]$w)
        $b = New-Object System.Windows.Forms.Button
        $b.Text = $text; $b.Location = New-Object System.Drawing.Point($x, 476); $b.Size = New-Object System.Drawing.Size($w, 32)
        $d.Controls.Add($b); $b
    }
    $bHdr = & $mk 'View in HDR (Windows Photos)' 12 220
    $bSdr = & $mk 'Open the SDR picture' 238 160
    $bDir = & $mk 'Show in folder' 404 120
    $bDel = & $mk 'Delete' 530 80
    $bClose = & $mk 'Close' 878 110
    $script:shots = @()
    $hdrOn = Test-HdrDisplay -Again
    $shotWatch = Join-Path ([IO.Path]::GetTempPath()) "velo-hdr-view-shots-$PID.txt"
    Set-HdrWatch $shotWatch ''
    $script:shotView = $null
    $fill = {
        param([int]$keep = 0)
        $script:shots = @(Get-Screenshots)
        $list.Items.Clear()
        foreach ($s in $script:shots) { [void]$list.Items.Add("$($s.Time.ToString('d MMM yyyy  HH:mm:ss'))$(if (-not $s.Jxr) { '  (SDR only)' })") }
        if ($list.Items.Count) { $list.SelectedIndex = [Math]::Min($keep, $list.Items.Count - 1) }
        else {
            if ($pic.Image) { $pic.Image.Dispose(); $pic.Image = $null }
            $info.Text = "No screenshots yet. Press F11 in play with HDR on: each makes an HDR picture (.jxr) and an SDR one (.png) in $shotDir."
        }
        foreach ($b in $bHdr, $bSdr, $bDel) { $b.Enabled = $list.Items.Count -gt 0 }
    }
    $list.Add_SelectedIndexChanged({
        $i = $list.SelectedIndex
        if ($i -lt 0) { return }
        $s = $script:shots[$i]
        if ($pic.Image) { $pic.Image.Dispose(); $pic.Image = $null }
        $size = ''
        if ($s.Png) {
            try {
                # Read through memory so the file stays free to delete.
                $bytes = [IO.File]::ReadAllBytes($s.Png.FullName)
                $img = [System.Drawing.Image]::FromStream((New-Object IO.MemoryStream(, $bytes)))
                $pic.Image = $img
                $size = "$($img.Width) x $($img.Height), "
            } catch { }
        }
        $bHdr.Enabled = [bool]$s.Jxr; $bSdr.Enabled = [bool]$s.Png
        if ($hdrOn) { Set-HdrWatch $shotWatch $(if ($s.Jxr) { $s.Jxr.FullName } else { '' }) }
        $info.Text = $(if ($hdrOn -and $s.Jxr) { 'Shown here in HDR (Windows HDR is on). ' } else { '' }) + "$size$(if ($s.Jxr) { "HDR picture $([Math]::Round($s.Jxr.Length / 1MB, 1)) MB (.jxr)" } else { 'no HDR picture' })$(if ($s.Png) { ", SDR picture $([Math]::Round($s.Png.Length / 1MB, 1)) MB (.png)" }). Shown here: the SDR picture. View in HDR opens the .jxr in Windows Photos, which shows it in HDR when Windows HDR is on."
    })
    $openHdr = { $i = $list.SelectedIndex; if ($i -ge 0 -and $script:shots[$i].Jxr) { Open-HdrPicture $script:shots[$i].Jxr.FullName } }
    $bHdr.Add_Click($openHdr)
    $list.Add_DoubleClick($openHdr)
    $bSdr.Add_Click({ $i = $list.SelectedIndex; if ($i -ge 0 -and $script:shots[$i].Png) { Start-Process -FilePath $script:shots[$i].Png.FullName } })
    $bDir.Add_Click({
        New-Item -ItemType Directory -Force $shotDir | Out-Null
        $i = $list.SelectedIndex
        $f = if ($i -ge 0) { if ($script:shots[$i].Jxr) { $script:shots[$i].Jxr } else { $script:shots[$i].Png } }
        if ($f) { Start-Process explorer.exe "/select,`"$($f.FullName)`"" } else { Start-Process explorer.exe "`"$shotDir`"" }
    })
    $bDel.Add_Click({
        $i = $list.SelectedIndex
        if ($i -lt 0) { return }
        $s = $script:shots[$i]
        if ([System.Windows.Forms.MessageBox]::Show("Delete the screenshot of $($s.Time.ToString('d MMM yyyy HH:mm:ss')) (its HDR and SDR pictures)? This can't be undone.", 'Screenshots', 'YesNo') -ne 'Yes') { return }
        if ($pic.Image) { $pic.Image.Dispose(); $pic.Image = $null }
        foreach ($f in @($s.Jxr, $s.Png)) { if ($f) { Remove-Item -LiteralPath $f.FullName -Force -ErrorAction SilentlyContinue } }
        & $fill $i
    })
    $bClose.Add_Click({ $d.Close() })
    $d.CancelButton = $bClose
    & $fill 0
    if ($hdrOn) { $d.Add_Shown({ $script:shotView = Start-HdrView $pic $shotWatch }) }
    Set-Skin $d
    if ([Math]::Abs($script:uiScale - 1) -gt 0.005) {
        $d.Scale((New-Object System.Drawing.SizeF([single]$script:uiScale, [single]$script:uiScale)))
        Set-FontScale $d ($script:fontScale / $dpiScale)
    }
    [void]$d.ShowDialog($form)
    Stop-HdrView $script:shotView
    Remove-Item -LiteralPath $shotWatch -Force -ErrorAction SilentlyContinue
    if ($pic.Image) { $pic.Image.Dispose() }
    $d.Dispose()
}

# ================= saves from other builds =================
# Import saves...: the places on this PC that hold the game's saves (saves.ps1: other velo builds' folders,
# packages near this one, earlier imports' backups), or a folder or zip chosen by hand.
function Update-SavesStatus {
    $s = Get-SaveSummary (Join-Path $Root "data\$SaveTitle\saves")
    $status['saves'].Text = if ($s) { "$($s.Count) save(s) here, last written $($s.Modified.ToString('d MMM HH:mm'))" } else { 'None here yet: Import saves looks for other builds'' saves on this PC' }
}
# One save as a line: when it was saved, the mission, the slot.
function Format-SaveSlot($s) {
    $when = if ($s.Saved) { $s.Saved.ToString('d MMM yyyy HH:mm') } else { '?' }
    "$when   $($s.Mission)   (slot $($s.Slot))"
}
# What an import did, in the log and in a message (the wizard has no log on screen).
function Show-ImportResult([scriptblock]$step) {
    $form.Cursor = [System.Windows.Forms.Cursors]::WaitCursor
    try {
        $lines = @(& $step | ForEach-Object { "$_" })
        $out.AppendText((($lines -join "`r`n") + "`r`n"))
        [void][System.Windows.Forms.MessageBox]::Show(($lines -join "`r`n"), 'Import game saves')
    } catch {
        $out.AppendText("Saves: not imported: $($_.Exception.Message)`r`n")
        [void][System.Windows.Forms.MessageBox]::Show("Not imported: $($_.Exception.Message)", 'Import game saves')
    } finally {
        $form.Cursor = [System.Windows.Forms.Cursors]::Default
        $script:wzFound = $null
        Update-Status
    }
    Update-SavesStatus
    if ($wizard -and $wizard.Visible -and $script:wzAt -eq 'saves') { Update-WizardStep }
}
function Invoke-SaveImport([string]$source, [string]$label) {
    $slots = @(Get-SaveSlots (Join-Path $source 'saves'))
    $list = if ($slots.Count) {
        "`r`n`r`n" + ((@($slots | Select-Object -First 14 | ForEach-Object { Format-SaveSlot $_ }) + @(if ($slots.Count -gt 14) { "... and $($slots.Count - 14) more" })) -join "`r`n")
    } else { '' }
    $answer = [System.Windows.Forms.MessageBox]::Show("Import all $(if ($slots.Count) { "$($slots.Count) save(s)" } else { 'the saves' }) from $label?$list`r`n`r`n$source`r`n`r`nThis install's saves are replaced; they are kept first in data\$SaveTitle\save-backups (Import saves lists them, to go back). Your game settings (picture, controls, sound) stay as they are.", 'Import game saves', 'YesNo')
    if ($answer -ne 'Yes') { return }
    Show-ImportResult { Import-VeloSaves $Root $source }
}
function Invoke-SaveSlotImport([string]$source, [string]$label, $slots) {
    $list = (@($slots | ForEach-Object { Format-SaveSlot $_ }) -join "`r`n")
    $answer = [System.Windows.Forms.MessageBox]::Show("Add $($slots.Count) save(s) from $label?`r`n`r`n$list`r`n`r`nEach takes the place of the same slot here; this install's other saves stay. Its saves are kept first in data\$SaveTitle\save-backups.", 'Import game saves', 'YesNo')
    if ($answer -ne 'Yes') { return }
    Show-ImportResult { Import-VeloSaveSlots $Root $source @($slots | ForEach-Object { $_.Path }) }
}
# The importer: every place on this PC with saves (or a folder or zip chosen here) above, and the saves of the
# chosen one below, each with its mission and when it was saved: import them all, or add the ticked ones.
function Show-SaveImporter {
    $form.Cursor = [System.Windows.Forms.Cursors]::WaitCursor
    try { $found = @(Find-VeloSaves $Root (Get-GameDir)) } finally { $form.Cursor = [System.Windows.Forms.Cursors]::Default }
    $stages = [System.Collections.Generic.List[string]]::new()
    $d = New-Object System.Windows.Forms.Form
    Set-VeloWindow $d
    $d.Text = 'Import game saves'
    $d.ClientSize = New-Object System.Drawing.Size(900, 624)
    $d.StartPosition = 'CenterParent'
    $d.FormBorderStyle = 'FixedDialog'
    $d.MaximizeBox = $false; $d.MinimizeBox = $false
    $d.BackColor = $Theme.Back; $d.ForeColor = $Theme.Text
    $l = New-Object System.Windows.Forms.Label
    $l.Text = if ($found.Count) { "Places on this PC with saves, newest first ($($found.Count)). Choose one to see its saves below. Import all replaces this install's saves; Add the ticked saves keeps the rest of yours. Either way yours are kept first in data\$SaveTitle\save-backups, and your game settings stay as they are." } else { 'No other saves found in the usual places (velo''s folders in %LOCALAPPDATA%, packages near this one, on the Desktop, in Downloads and Documents, beside the game). Choose a folder or a zip of saves.' }
    $l.Location = New-Object System.Drawing.Point(12, 8); $l.Size = New-Object System.Drawing.Size(876, 40)
    $d.Controls.Add($l)
    $lv = New-Object System.Windows.Forms.ListView
    $lv.View = 'Details'; $lv.FullRowSelect = $true; $lv.MultiSelect = $false; $lv.HideSelection = $false
    $lv.Location = New-Object System.Drawing.Point(12, 50); $lv.Size = New-Object System.Drawing.Size(876, 190)
    $lv.BackColor = $Theme.Field; $lv.ForeColor = $Theme.Text
    foreach ($c in @(@('Last saved', 120), @('Saves', 55), @('From', 290), @('Folder', 390))) { [void]$lv.Columns.Add($c[0], $c[1]) }
    $addSource = {
        param($f)
        $it = New-Object System.Windows.Forms.ListViewItem($(if ($f.Modified) { $f.Modified.ToString('yyyy-MM-dd HH:mm') } else { '?' }))
        [void]$it.SubItems.Add([string]$f.Count); [void]$it.SubItems.Add($f.Build); [void]$it.SubItems.Add($f.Path)
        $it.Tag = $f
        [void]$lv.Items.Add($it)
        $it
    }
    foreach ($f in $found) { [void](& $addSource $f) }
    $d.Controls.Add($lv)
    $l2 = New-Object System.Windows.Forms.Label
    $l2.Location = New-Object System.Drawing.Point(12, 248); $l2.Size = New-Object System.Drawing.Size(876, 20)
    $d.Controls.Add($l2)
    $sv = New-Object System.Windows.Forms.ListView
    $sv.View = 'Details'; $sv.FullRowSelect = $true; $sv.CheckBoxes = $true; $sv.HideSelection = $false
    $sv.Location = New-Object System.Drawing.Point(12, 270); $sv.Size = New-Object System.Drawing.Size(876, 300)
    $sv.BackColor = $Theme.Field; $sv.ForeColor = $Theme.Text
    foreach ($c in @(@('Saved', 150), @('Mission', 420), @('Slot', 70), @('Kind', 90), @('Folder', 120))) { [void]$sv.Columns.Add($c[0], $c[1]) }
    $d.Controls.Add($sv)
    $mk = {
        param([string]$text, [int]$x, [int]$w)
        $b = New-Object System.Windows.Forms.Button
        $b.Text = $text; $b.Location = New-Object System.Drawing.Point($x, 580); $b.Size = New-Object System.Drawing.Size($w, 32)
        $d.Controls.Add($b); $b
    }
    $bAll = & $mk 'Import all of them' 12 150
    $bSome = & $mk 'Add the ticked saves' 168 160
    $bTick = & $mk 'Tick all' 334 76
    $bZip = & $mk 'From a zip...' 470 120
    $bFolder = & $mk 'From a folder...' 596 120
    $bClose = & $mk 'Close' 778 110
    $fillSaves = {
        $sv.BeginUpdate(); $sv.Items.Clear()
        if ($lv.SelectedItems.Count) {
            $src = $lv.SelectedItems[0].Tag
            $slots = @(Get-SaveSlots (Join-Path $src.Path 'saves'))
            foreach ($s in $slots) {
                $it = New-Object System.Windows.Forms.ListViewItem($(if ($s.Saved) { $s.Saved.ToString('yyyy-MM-dd HH:mm') } else { '?' }))
                [void]$it.SubItems.Add($s.Mission); [void]$it.SubItems.Add([string]$s.Slot)
                [void]$it.SubItems.Add($(if ($s.Autosave) { 'Autosave' } else { 'Save' })); [void]$it.SubItems.Add($s.Container)
                $it.Tag = $s
                [void]$sv.Items.Add($it)
            }
            $l2.Text = if ($slots.Count) { "$($slots.Count) save(s) in $($src.Build), newest first: tick the ones to add, or import them all." } else { "No save slots read in $($src.Build) (Import all still brings over what is there)." }
        } else { $l2.Text = 'Choose a place above to see its saves.' }
        $sv.EndUpdate()
        $bAll.Enabled = $lv.SelectedItems.Count -gt 0
        $bSome.Enabled = $false
        $bTick.Enabled = $sv.Items.Count -gt 0
    }
    $lv.Add_SelectedIndexChanged($fillSaves)
    $sv.Add_ItemChecked({ $bSome.Enabled = $sv.CheckedItems.Count -gt 0; $bSome.Text = if ($sv.CheckedItems.Count) { "Add the $($sv.CheckedItems.Count) ticked" } else { 'Add the ticked saves' } })
    $bTick.Add_Click({ $on = $sv.CheckedItems.Count -lt $sv.Items.Count; foreach ($it in $sv.Items) { $it.Checked = $on } })
    $bAll.Add_Click({ if ($lv.SelectedItems.Count) { $d.Tag = @('all', $lv.SelectedItems[0].Tag); $d.Close() } })
    $bSome.Add_Click({
        if ($lv.SelectedItems.Count -and $sv.CheckedItems.Count) { $d.Tag = @('some', $lv.SelectedItems[0].Tag, @($sv.CheckedItems | ForEach-Object { $_.Tag })); $d.Close() }
    })
    $lv.Add_DoubleClick({ if ($lv.SelectedItems.Count) { $d.Tag = @('all', $lv.SelectedItems[0].Tag); $d.Close() } })
    # A folder or zip chosen by hand is read into a place of its own and listed at the top, its saves shown.
    $addPicked = {
        param([string]$path)
        $stage = Join-Path ([IO.Path]::GetTempPath()) ('velo-saves-' + [guid]::NewGuid().ToString('N'))
        try {
            New-Item -ItemType Directory -Force $stage | Out-Null
            $stages.Add($stage)
            $src = Resolve-SaveSource $path $stage
            $sum = Get-SaveSummary (Join-Path $src 'saves')
            $f = [pscustomobject]@{ Path = $src; Build = "chosen: $([IO.Path]::GetFileName($path))"; Count = $(if ($sum) { $sum.Count } else { 0 }); Modified = $(if ($sum) { $sum.Modified } else { $null }) }
            $it = & $addSource $f
            $lv.SelectedItems.Clear(); $it.Selected = $true; $it.EnsureVisible()
            & $fillSaves
        } catch { $l2.Text = "Not read: $($_.Exception.Message)" }
    }
    $bZip.Add_Click({
        $o = New-Object System.Windows.Forms.OpenFileDialog
        $o.Title = 'A zip of game saves'; $o.Filter = 'Saves (*.zip)|*.zip'
        if ($o.ShowDialog() -eq 'OK') { & $addPicked $o.FileName }
    })
    $bFolder.Add_Click({
        $o = New-Object System.Windows.Forms.FolderBrowserDialog
        $o.Description = 'A folder of game saves (a build''s data\<title_id>, its saves folder, or save containers)'
        if ($o.ShowDialog() -eq 'OK') { & $addPicked $o.SelectedPath }
    })
    $bClose.Add_Click({ $d.Close() })
    $d.CancelButton = $bClose
    if ($lv.Items.Count) { $lv.Items[0].Selected = $true }
    & $fillSaves
    Set-Skin $d
    if ([Math]::Abs($script:uiScale - 1) -gt 0.005) {
        $d.Scale((New-Object System.Drawing.SizeF([single]$script:uiScale, [single]$script:uiScale)))
        Set-FontScale $d ($script:fontScale / $dpiScale)
    }
    try {
        [void]$d.ShowDialog($form)
        $pick = $d.Tag
        $d.Dispose()
        if (-not $pick) { return }
        if ($pick[0] -eq 'all') { Invoke-SaveImport $pick[1].Path $pick[1].Build }
        else { Invoke-SaveSlotImport $pick[1].Path $pick[1].Build @($pick[2]) }
    } finally {
        foreach ($s in $stages) { Remove-Item -LiteralPath $s -Recurse -Force -ErrorAction SilentlyContinue }
    }
}
$bSaves.Add_Click({ Show-SaveImporter })

# ================= updates =================
# At each start (options.ini's updates; Game tab) and on the button: the newest release on the configured update host of
# the chosen kind, newer than this build, with whether it builds the shaders again (updater.ps1). Checked in
# the background (a timer polls it), so the window never waits on the network.
$script:pendingUpdate = $null
$script:updateCheck = $null
$updateTimer = New-Object System.Windows.Forms.Timer
$updateTimer.Interval = 250
function Stop-UpdateCheck([string]$text) {
    $updateTimer.Stop()
    if ($script:updateCheck) { try { $script:updateCheck.Client.Dispose() } catch { } }
    $script:updateCheck = $null
    $status['update'].Text = $text
    $bUpdate.Enabled = $true
    if ($wizard -and $wizard.Visible -and $script:wzAt -eq 'home') { Update-WizardStep }
}
function Start-UpdateCheck([bool]$byHand = $false) {
    if (-not (Test-UpdateApiConfigured)) {
        Stop-UpdateCheck 'Auto-updates disabled; check GitHub releases'
        $bUpdate.Enabled = $false
        return
    }
    if ($script:updateCheck) { return }
    $installed = Get-InstalledBuild $Root
    if (-not $installed) { $status['update'].Text = 'Auto-updates disabled; check GitHub releases'; return }
    $setting = Get-Choice 'updates'
    if ($setting -eq 'off') { if (-not $byHand) { $status['update'].Text = "$($installed.Version): not checked at start (Game tab, Updates)"; return }; $setting = 'auto' }
    try {
        Add-Type -AssemblyName System.Net.Http
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        $client = [System.Net.Http.HttpClient]::new()
        $client.Timeout = [TimeSpan]::FromSeconds(8)
        $client.DefaultRequestHeaders.UserAgent.ParseAdd('velo-launcher')
        $script:updateCheck = @{ Client = $client; Task = $client.GetStringAsync($UpdateApi); Stage = 'releases'; Installed = $installed; Channel = (Get-UpdateChannel $setting $installed); Release = $null }
    } catch { $status['update'].Text = "$($installed.Version): not checked ($($_.Exception.Message))"; return }
    $status['update'].Text = "$($installed.Version): checking for updates..."
    $bUpdate.Enabled = $false
    $updateTimer.Start()
}
function Show-Update($c, [string]$json) {
    $r = $c.Release
    $verdict = Get-ShaderVerdict $json $c.Installed
    $script:pendingUpdate = [pscustomobject]@{ Release = $r; Verdict = $verdict }
    $when = (Get-ReleaseTime $r).ToLocalTime().ToString('d MMM HH:mm')
    Stop-UpdateCheck "$($r.tag_name) is out ($when; you have $($c.Installed.Version)): $(Get-ShaderShort $verdict)"
    $status['update'].ForeColor = $Theme.Good
    $bUpdate.Text = "Update to $($r.tag_name)"
    $out.AppendText("Update: $($r.tag_name) is out ($when), $($r.name). $(Get-ShaderNote $verdict ((Get-Choice 'precompile') -eq 'on')) Setup tab: Update to $($r.tag_name).`r`n")
    Set-SaveState "Update: $($r.tag_name) is out (Setup tab)"
}
$updateTimer.Add_Tick({
    $c = $script:updateCheck
    if (-not $c -or -not $c.Task.IsCompleted) { return }
    $ok = $c.Task.Status -eq 'RanToCompletion'
    if ($c.Stage -eq 'releases') {
        if (-not $ok) {
            $why = if ($c.Task.Exception) { $c.Task.Exception.GetBaseException().Message } else { 'timed out' }
            Stop-UpdateCheck "$($c.Installed.Version): Update host not reached ($why)"
            return
        }
        try { $releases = @($c.Task.Result | ConvertFrom-Json | ForEach-Object { $_ }) } catch { $releases = @() }
        $r = Select-Update $releases $c.Installed $c.Channel
        if (-not $r) { Stop-UpdateCheck "$($c.Installed.Version): up to date (the newest release)"; return }
        $c.Release = $r
        $vj = @($r.assets | Where-Object { $_.name -eq 'version.json' })[0]
        if ($vj) { $c.Stage = 'version'; $c.Task = $c.Client.GetStringAsync($vj.browser_download_url); return }
        Show-Update $c ''
    } else {
        Show-Update $c $(if ($ok) { $c.Task.Result } else { '' })
    }
})
# (A function, not only the button's click: the wizard's Play screen calls it too, while the Setup tab,
# and so this button, is hidden, and a hidden button's PerformClick does nothing.)
$bUpdate.Add_Click({ Invoke-Update })
function Invoke-Update {
    if (-not (Test-UpdateApiConfigured)) {
        Stop-UpdateCheck 'Auto-updates disabled; check GitHub releases'
        $bUpdate.Enabled = $false
        return
    }
    $p = $script:pendingUpdate
    if (-not $p) { Start-UpdateCheck $true; return }
    $r = $p.Release
    $asset = Get-PackageAssets $r
    $note = Get-ShaderNote $p.Verdict ((Get-Choice 'precompile') -eq 'on')
    $installed = Get-InstalledBuild $Root
    $track = Get-BuildTrack $r.tag_name
    if ($track -eq 'experimental' -and -not (Confirm-ExperimentalBehind $r.tag_name)) { return }
    $keepText = ''
    $own = Show-TrackQuestion 'velo update' ("Update to {0}, {1}? A {2:N0} MB download.`r`n`r`n{3}`r`n`r`nKept: options.ini (new options added at their defaults), bindings.ini, your saves, the shader cache, logs, and your mods. The launcher starts again when it is done." -f $r.tag_name, $r.name, ($asset.Size / 1MB), $note) $keepText 'Update'
    if ($null -eq $own) { return }
    # RC8.2 on: every update goes into a version folder of its own, and this build stays for rollback.
    $own = $true
    $saveTimer.Stop()
    [void](Save-Choices)
    $bUpdate.Enabled = $false
    $form.Cursor = [System.Windows.Forms.Cursors]::WaitCursor
    try {
        if ($own) {
            # The update in a folder of its own: this build stays, the track points to the new one.
            $target = New-TrackFolderPath $track $r.tag_name $true
            if ($p.Verdict -eq 'same' -and (Test-Path -LiteralPath (Join-Path $Root 'cache'))) {
                $out.AppendText("Copying the shader cache (the shaders are kept)...`r`n"); $out.Refresh()
                New-Item -ItemType Directory -Force $target | Out-Null
                Copy-Item -LiteralPath (Join-Path $Root 'cache') $target -Recurse -Force
            }
            $lines = Install-TrackBuild $track $r $target
            $out.AppendText((@($lines) -join "`r`n") + "`r`n")
            Restart-InLauncher $track
            return
        }
        $lines = Install-Update $Root $r {
            param($t)
            $out.AppendText("$t`r`n"); $out.Refresh()
            # On the wizard's Play screen too (the Setup tab's output is hidden there).
            if ($wizard -and $wizard.Visible) { $wzHomeState.Text = "Updating: $t"; $wzHomeState.Refresh() }
        }
        $out.AppendText((@($lines) -join "`r`n") + "`r`n")
        Start-Process -FilePath (Join-Path $Root 'launcher.cmd') -WorkingDirectory $Root
        $form.Close()
    } catch {
        $out.AppendText("Update: not done: $($_.Exception.Message)`r`n")
        if ($wizard -and $wizard.Visible) { $wzHomeState.Text = "Update not done: $($_.Exception.Message)" }
        $bUpdate.Enabled = $true
    } finally { $form.Cursor = [System.Windows.Forms.Cursors]::Default }
}

# ================= tracks =================
# Release Candidate and Experimental, each installable in its own folder (tracks.ps1). A row per track on
# the Setup tab: this launcher's own build, another install's launcher to open, or an install to make.
function Get-TrackRow([string]$track) {
    $folder = Get-TrackFolder $track
    if (-not $folder) { return [pscustomobject]@{ Folder = ''; Text = 'Not installed'; Button = "Install $($TrackNames[$track])..." } }
    $b = Read-BuildJson $folder
    $ver = if ($b -and $b.version) { [string]$b.version } else { 'a build with no version' }
    $mine = [IO.Path]::GetFullPath($folder).TrimEnd('\') -ieq [IO.Path]::GetFullPath($Root).TrimEnd('\')
    $text = "$ver in $folder$(if ($mine) { ' (this launcher)' })"
    if ($track -eq 'experimental') { $text += "; shader cache: $((Get-SharedCache $folder)[1])" }
    [pscustomobject]@{ Folder = $folder; Text = $text; Button = $(if ($mine) { 'Open its folder' } else { 'Switch to it' }); Mine = $mine }
}
function Update-Tracks {
    foreach ($track in 'rc', 'experimental') {
        $row = Get-TrackRow $track
        $status["track_$track"].Text = $row.Text
        $trackButtons[$track].Text = $row.Button
    }
}

# A question with an optional check box: $null when cancelled, else whether the box was ticked.
function Show-TrackQuestion([string]$title, [string]$text, [string]$check, [string]$yes) {
    $f = New-Object System.Windows.Forms.Form
    Set-VeloWindow $f
    $f.Text = $title
    $f.FormBorderStyle = 'FixedDialog'; $f.MaximizeBox = $false; $f.MinimizeBox = $false
    $f.StartPosition = 'CenterParent'
    $f.BackColor = $Theme.Back; $f.ForeColor = $Theme.Text
    $f.ClientSize = New-Object System.Drawing.Size(560, 10)
    $l = New-Object System.Windows.Forms.Label
    $l.Text = $text; $l.Location = New-Object System.Drawing.Point(14, 14)
    $l.MaximumSize = New-Object System.Drawing.Size(530, 0); $l.AutoSize = $true
    $f.Controls.Add($l)
    $y = 14 + $l.PreferredHeight + 14
    $box = $null
    if ($check) {
        $box = New-Object System.Windows.Forms.CheckBox
        $box.Text = $check; $box.Location = New-Object System.Drawing.Point(14, $y)
        $box.MaximumSize = New-Object System.Drawing.Size(530, 0); $box.AutoSize = $true
        $f.Controls.Add($box)
        $y += $box.PreferredSize.Height + 14
    }
    $ok = New-Object System.Windows.Forms.Button
    $ok.Text = $yes; $ok.DialogResult = 'OK'; $ok.Size = New-Object System.Drawing.Size(150, 28)
    $ok.Location = New-Object System.Drawing.Point(244, $y)
    $no = New-Object System.Windows.Forms.Button
    $no.Text = 'Cancel'; $no.DialogResult = 'Cancel'; $no.Size = New-Object System.Drawing.Size(150, 28)
    $no.Location = New-Object System.Drawing.Point(398, $y)
    $f.Controls.AddRange(@($ok, $no))
    $f.AcceptButton = $ok; $f.CancelButton = $no
    $f.ClientSize = New-Object System.Drawing.Size(560, ($y + 42))
    $answer = $f.ShowDialog($form)
    $ticked = $box -and $box.Checked
    $f.Dispose()
    if ($answer -ne 'OK') { return $null }
    [bool]$ticked
}

# Puts $release into the new folder $target: the player's files from this install first, then the
# package; the track then points there. Returns the lines of what it did.
function Install-TrackBuild([string]$track, $release, [string]$target, [string]$from = '') {
    $lines = @()
    if (-not $from) { $from = $(if (Get-TrackFolder $track) { Get-TrackFolder $track } else { $Root }) }
    $n = Copy-PlayerFiles $from $target
    $lines += "Into $($target): $n of your files and folders from this install (settings, game folder, Streamline, and optional runtime files)."
    $lines += Install-Update $target $release {
        param($t)
        $out.AppendText("$t`r`n"); $out.Refresh()
        if ($wizard -and $wizard.Visible) { $wzHomeState.Text = "Installing: $t"; $wzHomeState.Refresh() }
    }
    $lines += @(Switch-TrackVersion $track $target)
    $lines += "$($TrackNames[$track]) is now $($release.tag_name) in $target (the version before stays for Roll back). Saves: Import saves on its Play screen."
    $lines
}

function Invoke-Track([string]$track) {
    $row = Get-TrackRow $track
    if ($row.Folder) {
        if ($row.Mine) { Start-Process explorer.exe -ArgumentList "`"$($row.Folder)`""; return }
        Switch-LauncherTrack $track
        return
    }
    if (-not (Test-UpdateApiConfigured)) {
        $out.AppendText("$($TrackNames[$track]): auto-updates disabled; check GitHub releases.`r`n")
        return
    }
    $form.Cursor = [System.Windows.Forms.Cursors]::WaitCursor
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        $releases = @(Invoke-RestMethod -Uri $UpdateApi -TimeoutSec 10 -Headers @{ 'User-Agent' = 'velo-launcher' } | ForEach-Object { $_ })
    } catch {
        $out.AppendText("$($TrackNames[$track]): Update host not reached ($($_.Exception.Message)).`r`n"); return
    } finally { $form.Cursor = [System.Windows.Forms.Cursors]::Default }
    $r = Select-TrackRelease $releases $track
    if (-not $r) { $out.AppendText("$($TrackNames[$track]): no build with a package on the configured update host.`r`n"); return }
    if ($track -eq 'experimental' -and -not (Confirm-ExperimentalBehind $r.tag_name $releases)) { return }
    try { $target = New-TrackFolderPath $track $r.tag_name $false } catch { $out.AppendText("$($TrackNames[$track]): $($_.Exception.Message)`r`n"); return }
    $asset = Get-PackageAssets $r
    $cacheNote = ''
    if ($track -eq 'experimental') {
        $vj = @($r.assets | Where-Object { $_.name -eq 'version.json' })[0]
        $rc = Get-TrackFolder 'rc'
        $rcJson = if ($rc) { Read-BuildJson $rc } else { $null }
        $key = ''
        if ($vj) { try { $key = [string]((Invoke-WebRequest -UseBasicParsing -TimeoutSec 10 -Uri $vj.browser_download_url).Content | ConvertFrom-Json).shader_key } catch { } }
        $cacheNote = if ($key -and $rcJson -and $rcJson.shader_key -eq $key) { "`r`n`r`nIts shaders are the Release Candidate's ($($rcJson.version)): it uses that install's shader cache, so nothing is built again." } else { "`r`n`r`nIts shader translator differs from the Release Candidate's (or there is none), so it keeps a shader cache of its own: the first start builds the shaders." }
    }
    $q = "Install {0} ({1}), the newest {2} build? A {3:N0} MB download, into:`r`n{4}`r`n`r`nCopied from this install: options.ini, bindings.ini, the game folder, Streamline, and optional runtime files. This install stays as it is.{5}" -f $r.tag_name, $r.name, $TrackNames[$track], ($asset.Size / 1MB), $target, $cacheNote
    if ($null -eq (Show-TrackQuestion "Install $($TrackNames[$track])" $q '' 'Install')) { return }
    $form.Cursor = [System.Windows.Forms.Cursors]::WaitCursor
    try {
        $lines = Install-TrackBuild $track $r $target
        $out.AppendText((@($lines) -join "`r`n") + "`r`n")
        Update-Tracks
        if ([System.Windows.Forms.MessageBox]::Show("$($TrackNames[$track]) $($r.tag_name) is installed in $target.`r`n`r`nSwitch to it now?", 'velo', 'YesNo') -eq 'Yes') {
            Restart-InLauncher $track
        }
    } catch {
        $out.AppendText("$($TrackNames[$track]): not installed: $($_.Exception.Message)`r`n")
    } finally { $form.Cursor = [System.Windows.Forms.Cursors]::Default }
}

# ================= Game =================
$script:page = New-Page 'Game'
Start-Column 0
$script:deadY = $script:y
Start-Group
Add-Heading 'Picture'
Add-Choice 'lumasharpen' 'Luma sharpening' @(@('Off', 'off'), @('Light (0.4)', '0.4'), @('Medium (0.65)', '0.65'), @('Strong (1.0)', '1.0')) 'off' '' | Out-Null
Add-Choice 'vibrance' 'Vibrance' @(@('Off', 'off'), @('Mild (0.15)', '0.15'), @('Medium (0.3)', '0.3'), @('Strong (0.5)', '0.5'), @('Muted (-0.2)', '-0.2')) 'off' '' | Out-Null
Add-Heading 'Effects'
Add-Choice 'lens_flare' 'Lens flare' @(@('On (the game''s)', 'on'), @('Off', 'off')) 'on' '' | Out-Null
Add-Choice 'letterbox' 'Cutscene black bars' @(@('Off on ultrawide (21:9, 32:9)', 'auto'), @('On (the game''s)', 'on'), @('Off', 'off')) 'auto' '' | Out-Null
Add-Choice 'dark_edges' 'Screen gradient' @(@('On (the game''s)', 'on'), @('Off', 'off')) 'on' '' | Out-Null
Add-Choice 'screen_overlay' 'Screen overlay' @(@('On (the game''s)', 'on'), @('Off', 'off')) 'on' '' | Out-Null
Set-GroupVisible (Stop-Group) $false
$script:y = $script:deadY
Add-Heading 'Effects'
Add-Choice 'depth_of_field' 'Depth of field' @(@('On (the game''s)', 'on'), @('Off', 'off')) 'on' 'Off disables depth of field passes (VELO_DOF=0) at launch without changing VELO_SKIP_PIPELINES.' | Out-Null
Add-Choice 'vignette' 'Screen vignette' @(@('On (the game''s)', 'on'), @('Off', 'off')) 'on' 'Off removes the screen vignette in SDR and HDR.' | Out-Null
Add-Choice 'aim_vignette' 'Aim & speed vignette' @(@('On (the game''s)', 'on'), @('Off', 'off')) 'on' 'Off disables the darker edge vignette when aiming or moving fast (VELO_AIM_VIGNETTE=0).' | Out-Null
Add-Choice 'launcher_heatwave' 'Heat haze' @(@('On (the game''s)', 'on'), @('Off', 'off')) 'on' 'Off skips the heat haze passes. Its shaders are added to VELO_SKIP_PIPELINES after env.ini, hashes already there are kept, and an empty VELO_SKIP_PIPELINES line in env.ini leaves the list empty.' | Out-Null
Add-Heading 'Ray tracing'
Add-Choice 'rt_experimental' 'Experimental ray tracing' @(@('Off (recommended default)', 'off'), @('On (Q2+ / full-res Q3)', 'on'), @('Auto (>8 GB NVIDIA = On, <=8 GB = Off)', 'default')) 'off' 'Opt-in Experimental RT (Q2+ 32 SSR/32 probes + full-res Q3 GI). Off by default; enable only if you want experimental Q2+/Q3 RT upgrades.' | Out-Null
Add-Choice 'rt_ultra' 'RT tuning' @(@('Off (default: the game''s)', 'off'), @('Auto (Crisp)', 'auto'), @('Crisp (2-pass denoiser)', 'crisp'), @('Max (high-end cards)', 'max'), @('Raw (1-frame, for DLSS-RR)', 'raw'), @('RR (DLSS Ray Reconstruction)', 'rr')) 'off' 'RT Ultra reflection/GI denoiser tuning (always-on Q3 NaN and double-free crash guards stay active in every mode).' | Out-Null
Add-Choice 'rt_gi_ultra' 'Ultra global illumination' @(@('Off (held at High)', 'off'), @('On', 'on')) 'off' 'On lets global illumination run at Ultra (VELO_RT_GI_ULTRA=1). Off holds it at High, which avoids outdoor white fog.' | Out-Null
Add-Choice 'rr_raw' 'RR raw reflections (Beer)' $onOff 'off' 'Feeds Ray Reconstruction the raw reflection signal. Needs DLSS Ray Reconstruction.' | Out-Null
Add-Choice 'stream_pool_12g' '12 GB streaming pool' @(@('Auto (>=12 GB = On, <=8 GB / Series S = Off)', 'default'), @('On', 'on'), @('Off (8 GB VRAM safe)', 'off')) 'default' 'Raises streaming pool headroom on detected >=12 GB GPUs; fails closed (Off) on <=8 GB, undetected VRAM, or Series S.' | Out-Null
Add-Choice 'ui_half' 'Half-resolution HUD / UI' @(@('Default', 'default'), @('Off (full resolution)', 'off')) 'default' 'Off explicitly uses full-resolution UI.' | Out-Null
Add-Choice 'weather_fix' 'Seasonal weather fix' $onOff 'on' 'Fixes broken seasonal weather transitions while preserving story weather (early chapters 1-3 are naturally dry).' | Out-Null
Add-Choice 'rain_fix' 'Free-roam rain fix' $onOff 'on' 'Restores falling free-roam rain while preserving missions and cutscenes (early chapters 1-3 are naturally dry).' | Out-Null
Add-Choice 'hair_tile_shadows' 'Hair tile shadows' $onOff 'on' 'Fixes missing hair shadows via tile-shadow patch.' | Out-Null
Add-Choice 'aniso_16' '16x anisotropic filtering' $onOff 'on' 'Forces crisp 16x anisotropic texture filtering.' | Out-Null
$rtSafe = Add-Label '' ($script:y) 10 540 $true 70
$rtSafe.ForeColor = $Theme.Good
function Update-RtSafe { $rtSafe.Text = if ((Get-Choice 'rt_experimental') -eq 'on') { 'Experimental ray tracing is on (opt-in; global illumination Ultra runs as full-res Q3 and can over-brighten some interior mirrors). Ray-traced local shadows: on before the game starts. RT sun shadows are held at Low (above it hair glows in sunlight).' } elseif ((Get-Choice 'rt_experimental') -eq 'default') { 'Experimental ray tracing is on Auto (opt-in; enables full-res Q3 GI on >8 GB NVIDIA and can over-brighten some interior mirrors). Ray-traced local shadows: on before the game starts. RT sun shadows are held at Low (above it hair glows in sunlight).' } else { 'Global illumination Ultra runs as High (the raw Ultra tier is broken under velo). Experimental ray tracing is opt-in and can over-brighten some interior mirrors.' } }
$choices['rt_experimental'].Add_SelectedIndexChanged({ Update-RtSafe })
if ($isNvidia) {
    $script:deadY = $script:y
    Start-Group
    Add-Choice 'rt_boot_cycle' 'Ray tracing re-made after loading' @(@('Off (default)', 'off'), @('On', 'on')) 'off' '' | Out-Null
    Set-GroupVisible (Stop-Group) $false
    $script:y = $script:deadY
}
Add-Choice 'rt_q3_probes' 'Global illumination Ultra probes' @(@('32 px (fast)', '32'), @('16 px (4x denser)', '16'), @('8 px (the game''s own; heavy)', '8')) '32' 'With experimental ray tracing on and global illumination at Ultra: the spacing of its screen probes. Full-res reflections either way.' | Out-Null
Update-RtSafe
$script:y += 74

Start-Column 570
Add-Heading 'Upscaling and frame generation (every card)'
# The rows of the game's settings that are no maker's own; the makers' own are on their tabs.
function Get-RowItems([string]$key) {
    $r = Get-GameRow $key
    if (-not $r) { return $null }
    $items = [System.Collections.Generic.List[object]]::new()
    foreach ($v in $r.Items) { $items.Add(@($(if ($v -eq 'default') { 'Default (the game''s)' } else { $v }), $v)) }
    if ($items.Count -eq 0) { $items.Add(@('Default (the game''s)', 'default')) }
    , $items.ToArray()
}
# A row of the game's settings with its own label and about text (shared with F10).
function Add-RowChoice([string]$key, [string]$hint = '') {
    $r = Get-GameRow $key
    if (-not $r) { return }
    if (-not $hint) { $hint = $r.About }
    Add-GameChoice $key $r.Label (Get-RowItems $key) $hint | Out-Null
}
if ($gameRows.Count -eq 0) {
    $once = Add-Label 'These rows come from the game''s own settings file, which it writes at its first start from this folder: start the game once and they show here (and the upscaler and frame generator on the NVIDIA, AMD and Intel tabs).' $script:y 580 540 $true 46
    $script:y += $once.Height + 8
} else {
    # (Three lines in bold: the frame generator's name can span two lines.)
    $techStatus = Add-Label '' $script:y 580 540 $false 60
    $techStatus.Font = New-Object System.Drawing.Font('Segoe UI', 9, [System.Drawing.FontStyle]::Bold)
    $script:y += 64
    Add-RowChoice 'upscaler_mode' 'Quality is recommended for Super Resolution. Ultra Quality renders at 0.77 of the output size and may cause shadow flicker.'
    Add-RowChoice 'upscaler_sharpening' 'Sharpening of the upscaled picture: FSR''s own under FSR, NVIDIA Image Scaling under DLSS.'
    Add-RowChoice 'texture_bias'
    Add-RowChoice 'frame_generation' 'Pictures generated between the game''s frames (2x to 6x; FSR makes one). On RTX 20 or 30, explicit DLSS above 2x needs a working unlocker. Set the generator on its maker''s tab.'
    $developerModeLink = New-Object System.Windows.Forms.LinkLabel
    $developerModeLink.Location = New-Object System.Drawing.Point(580, $script:y)
    $developerModeLink.Size = New-Object System.Drawing.Size(540, 40)
    $developerModeLink.LinkColor = $Theme.Text
    $developerModeLink.Visible = $false
    $developerModeLink.Add_LinkClicked({
        try { Start-Process 'ms-settings:developers' } catch { Set-SaveState 'Could not open Windows Developer Mode settings.' $true }
    })
    $script:page.Controls.Add($developerModeLink)
    $script:y += $developerModeLink.Height
}
$script:y += 4
$which = Add-Label 'Which upscaler and which frame generator run is chosen on your card maker''s tab (NVIDIA, AMD or Intel), with its own options and fixes.' $script:y 580 540 $true 32
$script:y += $which.Height + 12
Add-Heading 'Owned add-ons (opt-in)'
$ownedAddons = Add-Choice 'owned_addons' 'Additional store IDs' @(, @('None', 'none')) 'none' 'Optional comma-separated store product IDs for VELO_OWNED (e.g. 9EXAMPLE0001); None or empty for none. Only activates content already in your game files.'
$ownedAddons.DropDownStyle = 'DropDown'
if ((Get-Choice 'owned_addons') -notmatch '^(none|[a-z0-9]+(,[a-z0-9]+)*)$') { Reset-EditableChoice $ownedAddons 'none' }

# ================= In-game (F10) =================
# The game's settings as F10 shows them, read from data\<title_id>\settings.ini: the upscaler and its modes,
# frame generation and its multiplier, Reflex, Anti-Lag 2, the frame rate and the quality options.
$script:page = New-Page 'In-game (F10)'
$notSaved = @('resolution', 'borderless', 'vehicle_camera', 'vram_limit', 'profile_quality', 'language')
# The HDR tone mapping rows are the Display tab's, shown once HDR is on.
$hdrRowKeys = @('hdr_tonemap', 'hdr_peak_nits', 'hdr_game_nits', 'hdr_dither', 'hdr_vignette', 'hdr_black_floor', 'hdr_exposure', 'hdr_highlights', 'hdr_shadows', 'hdr_contrast', 'hdr_saturation', 'hdr_highlight_saturation', 'hdr_blowout', 'hdr_hue_correction', 'hdr_grade_strength', 'hdr_white_clip', 'hdr_gamma_correction', 'hdr_hue_processor', 'hdr_per_channel')
$notHere = @('resolution', 'borderless', 'vehicle_camera', 'vram_limit', 'profile_quality', 'language',
    'upscaler', 'upscaler_mode', 'upscaler_sharpening', 'texture_bias', 'frame_generation', 'frame_generator', 'rr_mode', 'rr_preset', 'reflex', 'antilag2') + $hdrRowKeys
$visualDir = Join-Path $presetDir 'launcher'
$presetRows = @('quality_preset', 'rt_preset')
Start-Column 0
if ($gameRows.Count -eq 0) {
    Add-Label 'The game writes its settings file at its first start: start it once and these show the same settings as its F10 menu (upscaler, frame generation, quality).' 12 10 1100 $true | Out-Null
} else {
    Add-Label 'The settings of the F10 menu (data\<title_id>\settings.ini), saved as you change them; F10 can change them again while you play. Point at a row for what it does. Default: the game''s own value.' 12 10 1100 $true 34 | Out-Null
    # Visual presets: every row of this tab saved under a name (bin\presets\launcher\<name>.ini) and put back.
    Add-Label 'Visual preset' 55 10 180 | Out-Null
    $vp = New-Object System.Windows.Forms.ComboBox
    $vp.DropDownStyle = 'DropDownList'
    $vp.Location = New-Object System.Drawing.Point(195, 52)
    $vp.Size = New-Object System.Drawing.Size(340, 24)
    $script:page.Controls.Add($vp)
    $script:visualPresetLauncherKeys = @(
        'vignette', 'aim_vignette', 'depth_of_field', 'weather_fix', 'rain_fix', 'hair_tile_shadows', 'aniso_16',
        'rt_ultra', 'rt_experimental', 'rt_q3_probes', 'rr_rt_blend', 'dlss_preset',
        'stream_pool_12g', 'ui_half', 'lumasharpen', 'vibrance', 'lens_flare', 'letterbox',
        'dark_edges', 'screen_overlay'
    )
    function Build-VisualPresetLines([string]$Name, $LauncherValues, $GameValues, [string[]]$NotSavedKeys = @(), [string[]]$PresetRowKeys = @(), [datetime]$When = (Get-Date)) {
        $out = [System.Collections.Generic.List[string]]::new()
        $out.Add("; Visual preset '$Name' (the launcher's visual and In-game settings), $($When.ToString('yyyy-MM-dd HH:mm'))")
        $out.Add('game.* = default')
        if ($LauncherValues) {
            foreach ($lk in $script:visualPresetLauncherKeys) {
                if ($LauncherValues.Contains($lk)) { $out.Add("launcher.$lk = $($LauncherValues[$lk])") }
            }
        }
        if ($GameValues) {
            foreach ($gk in $GameValues.Keys) {
                if ($gk -notin $NotSavedKeys -and $gk -notin $PresetRowKeys) { $out.Add("$gk = $($GameValues[$gk])") }
            }
        }
        return [string[]]$out.ToArray()
    }
    function Update-VisualList {
        $vp.Items.Clear(); [void]$vp.Items.Add('(choose one to load it)')
        if (Get-Command Get-LauncherPresetNames -ErrorAction SilentlyContinue) {
            foreach ($n in Get-LauncherPresetNames) { [void]$vp.Items.Add($n) }
        } else {
            $seen = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
            foreach ($d in @($visualDir, (Join-Path $Root 'presets'))) {
                if (Test-Path -LiteralPath $d) {
                    foreach ($f in (Get-ChildItem -LiteralPath $d -Filter *.ini | Sort-Object Name)) {
                        if ($seen.Add($f.BaseName)) { [void]$vp.Items.Add($f.BaseName) }
                    }
                }
            }
        }
        $vp.SelectedIndex = 0
    }
    Update-VisualList
    $vp.Add_SelectedIndexChanged({
        if ($vp.SelectedIndex -le 0) { return }
        $name = [string]$vp.SelectedItem
        $file = if (Get-Command Get-PresetFile -ErrorAction SilentlyContinue) { Get-PresetFile $name } else {
            $u = Join-Path (Join-Path $Root 'presets') "$name.ini"
            if (Test-Path -LiteralPath $u) { $u } else { Join-Path $visualDir "$name.ini" }
        }
        if (Test-Path -LiteralPath $file) {
            try {
                if (Get-Command Use-LauncherPreset -ErrorAction SilentlyContinue) { Use-LauncherPreset $file -NoKeys }
                else { Use-LauncherPresetLines $file -NoKeys }
                if (Get-Command Request-Save -ErrorAction SilentlyContinue) { Request-Save }
                if (Get-Command Set-SaveState -ErrorAction SilentlyContinue) { Set-SaveState "'$name' loaded; saving..." }
            } catch {
                if (Get-Command Set-SaveState -ErrorAction SilentlyContinue) { Set-SaveState "Preset ${name}: $($_.Exception.Message)" $true }
            }
        }
        $vp.SelectedIndex = 0
    })
    $saveVp = New-Object System.Windows.Forms.Button
    $saveVp.Text = 'Save as preset'
    $saveVp.Location = New-Object System.Drawing.Point(545, 51)
    $saveVp.Size = New-Object System.Drawing.Size(130, 26)
    $script:page.Controls.Add($saveVp)
    $saveVp.Add_Click({
        # Named by today's date (dd-MM-yyyy); a second one the same day gets (2), (3) and so on.
        $saveDir = Join-Path $Root 'presets'
        New-Item -ItemType Directory -Force $saveDir | Out-Null
        $day = Get-Date -Format 'dd-MM-yyyy'
        $name = $day
        for ($n = 2; Test-Path -LiteralPath (Join-Path $saveDir "$name.ini"); $n++) { $name = "$day ($n)" }
        $lVals = [ordered]@{}
        foreach ($lk in $script:visualPresetLauncherKeys) {
            if ($choices.Contains($lk)) { $lVals[$lk] = Get-Choice $lk }
        }
        $gVals = [ordered]@{}
        foreach ($gk in $gameChoices.Keys) { $gVals[$gk] = Get-GameChoice $gk }
        $out = Build-VisualPresetLines $name $lVals $gVals $notSaved $presetRows
        [IO.File]::WriteAllLines((Join-Path $saveDir "$name.ini"), $out)
        Update-VisualList
        if (Get-Command Update-LauncherPresetList -ErrorAction SilentlyContinue) { Update-LauncherPresetList }
        if (Get-Command Set-SaveState -ErrorAction SilentlyContinue) { Set-SaveState "Preset saved as $name (presets\$name.ini)" }
    })
    Add-Label 'Saves every row of this tab, the upscaler and frame generation as a preset named by today''s date; choosing one puts its values back (saved at once).' 56 685 440 $true 34 | Out-Null

    $sections = @(@('picture', 0, 'Picture (effect checked in the game''s code)'), @('ray_tracing', 0, 'Ray tracing (and the shadows, reflections and lighting it may drive)'), @('untested', 570, 'Quality (the game reads them; the effect on a PC is untested)'))
    foreach ($sec in $sections) {
        if ($sec[0] -eq 'ray_tracing') { $script:col = 0; $script:y += 16 } else { $script:col = $sec[1]; $script:y = 92 }
        Add-Heading $sec[2]
        foreach ($r in $gameRows) {
            if ($r.Section -ne $sec[0] -or $r.Key -in $notHere) { continue }
            $items = [System.Collections.Generic.List[object]]::new()
            foreach ($v in $r.Items) { $items.Add(@($(if ($v -eq 'default') { 'Default (the game''s)' } else { $v }), $v)) }
            if ($items.Count -eq 0) { $items.Add(@('Default (the game''s)', 'default')) }
            $tip = "$($r.Label). $($r.About)"
            if ($r.When) { $tip += "`n$($r.When)" }
            if ($r.When -match 'start') { $tip += "`nIn F10 a change here needs a restart." }
            Add-GameChoice $r.Key $r.Label $items.ToArray() $tip $true | Out-Null
        }
    }
    # "All ray tracing": one level on every option of the ray-tracing section, switches on above Low, as F10 does.
    if ($gameChoices.Contains('rt_preset')) {
        $gameChoices['rt_preset'].Add_SelectedIndexChanged({
            $level = Get-GameChoice 'rt_preset'
            $at = [array]::IndexOf(@('low', 'medium', 'high', 'ultra'), $level)
            foreach ($r in $gameRows) {
                if ($r.Section -ne 'ray_tracing' -or $r.Key -eq 'rt_preset' -or -not $gameChoices.Contains($r.Key)) { continue }
                # Default: every row back to the game's own (the console's) values.
                if ($level -eq 'default') { Set-GameChoice $r.Key 'default'; continue }
                if ($at -lt 0) { return }
                $values = @($r.Items | Where-Object { $_ -ne 'default' })
                if (($values -join ',') -eq 'low,medium,high,ultra') { Set-GameChoice $r.Key $level }
                elseif (($values -join ',') -eq 'off,on') { Set-GameChoice $r.Key $(if ($at -eq 0) { 'off' } else { 'on' }) }
                elseif ($values.Count -gt 0) { Set-GameChoice $r.Key $values[[Math]::Min($at, $values.Count - 1)] }
            }
        })
    }
    # "All quality options": one level put on every option of Low to Ultra, as F10 does; and Low (Performance), the
    # wizard's: the game's own Series S value of each graphics row (12 Dec, the user's: in every settings list too).
    if ($gameChoices.Contains('quality_preset')) {
        $qp = $gameChoices['quality_preset']
        $qp.Tag = @($qp.Tag) + , @('Low (Series S performance preset)', 'perf_low')
        [void]$qp.Items.Add('Low (Series S performance preset)')
        $qp.Add_SelectedIndexChanged({
            # A change of All quality other than the performance preset: the wizard's Low (Performance) is no longer what holds.
            if (-not $script:inLowPreset) { $script:wzQualityPick = $null }
            $level = Get-GameChoice 'quality_preset'
            if ($level -eq 'perf_low') {
                if (-not $script:lowPresetApplying) {
                    $script:lowPresetApplying = $true
                    try { Set-WizardPerfLow; if (Get-Command Set-SaveState -ErrorAction SilentlyContinue) { Set-SaveState 'Low (Performance): the game''s Series S settings put on every graphics row' } }
                    finally { $script:lowPresetApplying = $false }
                }
                return
            }
            if ($level -notin 'default', 'low', 'medium', 'high', 'ultra') { return }
            foreach ($r in $gameRows) {
                $levels = @($r.Items | Where-Object { $_ -ne 'default' })
                # (Not the ray-tracing rows: "All ray tracing" is theirs, so a quality level keeps your ray tracing.)
                if ($r.Key -ne 'quality_preset' -and $r.Section -ne 'ray_tracing' -and $gameChoices.Contains($r.Key) -and ($levels -join ',') -eq 'low,medium,high,ultra') { Set-GameChoice $r.Key $level }
            }
        })
    }
}

# ================= Display =================
$script:page = New-Page 'Display'
Start-Column 0
Add-Heading 'Resolution and ultrawide'
$sizes = @(@('The game''s setting (below, F10)', 'default'), @("This monitor ($monitor) at each start", 'monitor'))
# The monitor the game opens on: Windows' monitors, by number and device name.
$monitors = @(, @('Primary monitor', 'primary'))
$screens = @([System.Windows.Forms.Screen]::AllScreens)
for ($i = 0; $i -lt $screens.Count; $i++) {
    $sc = $screens[$i]
    # Its size as Windows has it set (real pixels, display.ps1); the scaled bounds where that cannot be read.
    $sm = try { Get-DisplayMode $sc.DeviceName } catch { $null }
    $sw = if ($sm) { $sm[0] } else { $sc.Bounds.Width }; $sh = if ($sm) { $sm[1] } else { $sc.Bounds.Height }
    $label = "{0}: {1}x{2}{3}{4} ({5})" -f ($i + 1), $sw, $sh, $(if ($sm -and $sm[2] -gt 1) { " at $($sm[2]) Hz" } else { '' }), $(if ($sc.Primary) { ', primary (Windows'' main display)' } else { '' }), $sc.DeviceName
    $monitors += , @($label, $sc.DeviceName.ToLowerInvariant())
}
Add-Choice 'monitor' 'Monitor' $monitors 'primary' 'The monitor the game opens on: its window starts in the middle of it, borderless covers it, and the frame cap''s Auto takes its refresh. Sizes are as Windows scales them; the game uses the monitor''s own pixels.' | Out-Null
Add-Choice 'resolution' 'Output resolution from' $sizes 'default' 'The game''s setting: the size chosen below (the same as F10''s). This monitor: its own size at every start, in place of the size below or F10''s (choosing a size below, or in F10, switches back to the game''s setting).' | Out-Null
$gs = @(, @('The game''s own (16:9)', 'default'))
foreach ($z in @(@('3840x2160 (16:9)', '3840x2160'), @('2560x1440 (16:9)', '2560x1440'), @('1920x1080 (16:9)', '1920x1080'),
    @('2560x1080 (21:9 ultrawide)', '2560x1080'), @('3440x1440 (21:9 ultrawide)', '3440x1440'), @('3840x1600 (21:9 ultrawide)', '3840x1600'), @('5120x2160 (21:9 ultrawide)', '5120x2160'),
    @('3840x1080 (32:9 super ultrawide)', '3840x1080'), @('5120x1440 (32:9 super ultrawide)', '5120x1440'), @('7680x2160 (32:9 super ultrawide)', '7680x2160'),
    @('1920x1200 (16:10)', '1920x1200'), @('2560x1600 (16:10)', '2560x1600'), @('2880x1800 (16:10)', '2880x1800'), @('3840x2400 (16:10)', '3840x2400'))) { $gs += , $z }
Add-GameChoice 'resolution' 'Output resolution' $gs 'The ultrawide fix: 21:9 and 32:9 fill the screen (no black bars, wider view); menus and the HUD stay 16:9 in the middle. Series X only. Shared with F10 (a change there needs a restart).' | Out-Null
Add-GameChoice 'borderless' 'Borderless fullscreen' @(@('The game''s setting (Alt+Enter)', 'default'), @('On', 'on'), @('Off (window)', 'off')) 'A window that covers the whole screen: switching away is instant and G-Sync/FreeSync still works. Off: a normal window. Shared with F10.' | Out-Null
$script:y += 6
Add-Heading 'Frame rate'
$caps = @(@($(if ($autoCap) { "Auto: $autoCap fps (your $refresh Hz monitor, keeps VRR)" } else { 'Auto (from the primary monitor''s refresh)' }), 'auto'), @('Off', 'off'))
foreach ($n in 60, 72, 90, 116, 120, 138, 141, 144, 157, 165, 224, 240) { $caps += , @("$n fps", "$n") }
Add-Choice 'frame_cap' 'Frame cap (shown frames)' $caps 'auto' 'The most frames shown a second, generated ones included. Auto keeps it just under the monitor''s refresh (Refresh - Refresh x Refresh / 3600) so G-Sync/FreeSync stays on and no frame tears. Reflex''s own limiter does it while Reflex is on. The game''s own frame-rate cap (In-game tab, Frame-rate cap; F10) has to allow it too. Most presets start with it set to Unlimited.' | Out-Null
Add-Choice 'view_distance' 'View distance' @(@('0.75x (shorter)', '0.75'), @('1.00x (the game''s)', '1.00'), @('1.10x', '1.10'), @('1.25x', '1.25'), @('1.50x', '1.50'), @('1.75x', '1.75'), @('2.00x', '2.00')) '1.00' 'How far the world keeps its detailed objects: 1.00 is the game''s own. Further costs processor time and video memory. The setup wizard has it as a slider; F10''s Object detail distance changes it while playing.' | Out-Null
Add-Choice 'max_refresh' 'Maximum refresh rate' @(@('Auto (the monitor''s)', 'auto'), @('60 Hz', '60'), @('75 Hz', '75'), @('90 Hz', '90'), @('100 Hz', '100'), @('120 Hz', '120'), @('144 Hz', '144'), @('165 Hz', '165'), @('180 Hz', '180'), @('200 Hz', '200'), @('240 Hz', '240'), @('280 Hz', '280'), @('360 Hz', '360'), @('480 Hz', '480')) 'auto' 'The most frames a second the screen is given, under the monitor''s own refresh where you want it lower. The frame cap''s auto, frame pacing and frame generation''s target keep under it.' | Out-Null
Add-Choice 'fg_target' 'Dynamic frame generation (DLSS)' @(@('Off: a fixed multiplier', 'off'), @('Dynamic: up to the frame cap', 'auto'), @('Dynamic: 60 fps', '60'), @('Dynamic: 90 fps', '90'), @('Dynamic: 120 fps', '120'), @('Dynamic: 144 fps', '144'), @('Dynamic: 165 fps', '165'), @('Dynamic: 200 fps', '200'), @('Dynamic: 240 fps', '240'), @('Dynamic: 360 fps', '360'), @('Dynamic: 480 fps', '480')) 'off' 'Dynamic frame generation: the multiplier (2x to 6x) follows the game''s frame rate to reach this many frames a second, up to the multiplier asked. Set Frame generation to 6x to give it all the room.' | Out-Null
Add-Choice 'fg_min_fps' 'Frame generation: game at least' @(@('60 fps', '60'), @('30 fps', '30'), @('40 fps', '40'), @('45 fps', '45'), @('50 fps', '50'), @('70 fps', '70'), @('80 fps', '80'), @('90 fps', '90'), @('100 fps', '100'), @('120 fps', '120'), @('Off: the multiplier as asked', 'off')) 'off' 'With the frame cap on (variable refresh), frames shown = the game''s frames x the multiplier, so a high multiplier held the game itself down (5x under a 224 cap: 45 fps). The multiplier is lowered so the game renders at least this many (120 Hz: 2x at most for 60). Off keeps the multiplier as asked.' | Out-Null
Add-Choice 'vsync' 'VSync (swap chain)' @(@('Default (off)', 'default'), @('On', 'on'), @('Off', 'off')) 'default' 'Explicit Present VSync (VELO_VSYNC). Default leaves VSync off; try On if VRR flickers or frames tear.' | Out-Null
Add-Choice 'no_tearing' 'Disable swap-chain tearing' @(@('Default (allow tearing)', 'default'), @('On (no tearing / composed flip)', 'on'), @('Off', 'off')) 'default' 'Disables DXGI swap-chain tearing (VELO_NO_TEARING). Try On if VRR flickers or fullscreen/borderless loses signal.' | Out-Null
Add-Choice 'background_fps' 'Background FPS limit' @(@('Default', 'default'), @('Off (uncapped)', 'off'), @('10 fps', '10'), @('15 fps', '15'), @('20 fps', '20'), @('30 fps', '30'), @('60 fps', '60')) 'default' 'Caps the frame rate while the game window is unfocused or tabbed out (VELO_UNFOCUSED_FPS) to reduce background CPU and GPU load.' | Out-Null
Add-Choice 'frame_pacing' 'Frame pacing' @(@('Uncapped: the cap alone (default)', 'cap'), @('Smooth, dynamic', 'smooth'), @('Smooth, static (one rate, below)', 'static')) 'cap' 'Frame pacing mode (VELO_FRAME_PACING): Smooth paces present intervals dynamically; Static holds a fixed base frame rate below.' | Out-Null
$cPacingFps = Add-Choice 'pacing_fps' 'Static frame rate' @(@('Auto (the cap / the FG multiplier)', 'auto'), @('30', '30'), @('40', '40'), @('48', '48'), @('60', '60'), @('72', '72'), @('80', '80'), @('90', '90'), @('120', '120')) 'auto' 'Target FPS for Static frame pacing (VELO_FRAME_PACING_FPS); Auto leaves it to the engine.'
$cPacingFps.DropDownStyle = 'DropDown'
if ((Get-Choice 'pacing_fps') -notmatch '^(auto|[1-9][0-9]{1,2}(\.[0-9]+)?)$') { Reset-EditableChoice $cPacingFps 'auto' }
function Update-PacingFps { $cPacingFps.Enabled = (Get-Choice 'frame_pacing') -eq 'static' }
$choices['frame_pacing'].Add_SelectedIndexChanged({ Update-PacingFps })
Update-PacingFps
$script:deadY = $script:y
Start-Group
Add-Choice 'dlss_unlocked' 'DLSS Unlocked (RTX 20 and 30)' @(@('Auto: bin\dlss-unlocked if there', 'auto'), @('Off', 'off')) 'auto' 'DLSS frame generation (up to 6x) and faster DLSS and Ray Reconstruction on RTX 20 and 30 cards, by DLSS Unlocked (ShyVortex) / DLSSG for SM86 (sdli1995). Not included: download it, put its files (version.dll and its dlssg_sm86 folder, or DLSS Unlocked''s whole folder) in bin\dlss-unlocked, or set dlss_unlocked = <its folder> in options.ini. Its own settings are in its .ini. Single-player use only. RTX 40 and 50 cards don''t need it.' | Out-Null
Set-GroupVisible (Stop-Group) $false
$script:y = $script:deadY
Start-Column 570
$ultra = Add-Label '' ($script:y + 10) 580 540 $true 60
function Update-Ultra {
    $v = Get-Choice 'resolution'; if ($v -eq 'monitor') { $v = $monitor } else { $v = Get-GameChoice 'resolution' }
    $ultra.Text = if ($v -match '^(\d+)x(\d+)$' -and ([double]$Matches[1] / [double]$Matches[2]) -gt 1.9) {
        if ((Get-Choice '_console') -eq 's') { 'The chosen size is ultrawide: it needs the Series X (Game tab). As a Series S the game keeps its own size.' }
        else { 'Ultrawide on. If the HUD looks wrong, choose a 16:9 size here; nothing else changes.' }
    } else { '' }
}
$choices['resolution'].Add_SelectedIndexChanged({ Update-Ultra })
$gameChoices['resolution'].Add_SelectedIndexChanged({
    # A size chosen here is the one wanted: "This monitor" would write the monitor's size over it at
    # every start, so the size comes from the game's setting from now on (not while a preset loads).
    if (-not $script:loadingPreset -and (Get-Choice 'resolution') -ne 'default') { Set-ChoiceValue 'resolution' 'default' }
    Update-Ultra
})
$script:loadingPreset = $false
$cConsole.Add_SelectedIndexChanged({ Update-Ultra })
$script:col = 570; $script:y = $ultra.Top + 66
Add-Heading 'HDR'
Add-Choice 'hdr' 'HDR10 output' @(@('Off (SDR)', 'off'), @('On', 'on')) 'off' 'Presents in HDR10 when Windows'' HDR is on for the monitor. Only then does the game offer its own HDR mode and HDR menu (in its Display settings). Off: SDR, as before.' | Out-Null
Add-Choice 'hdr_auto' 'Windows HDR for the game' @(@('On: switched on for the game, off after (default)', 'on'), @('Off: as Windows has it', 'off')) 'on' 'With HDR10 output on: Windows'' HDR is switched on for the game''s monitor when the game starts (if the monitor can show HDR and it is off) and off again when the game ends. After RHI''s HDR Auto-Toggle.' | Out-Null
$hdrNoteY = $script:y
Start-Group
Add-Choice 'hdr_paper_white' 'Menu and HUD brightness' @(@('150 nits', '150'), @('100 nits', '100'), @('200 nits', '200'), @('250 nits', '250'), @('300 nits', '300')) '150' 'The brightness of the menus, HUD and velo''s panels over HDR (paper white).' | Out-Null
Add-Choice 'hdr_tonemap' 'HDR tone mapping' @(@('The game''s look (default)', 'game'), @('RenoDRT (reference)', 'renodrt'), @('RenoDX (clshortfuse''s own RenoDRT)', 'renodx'), @('RenoDX PsychoV-22', 'psychov'), @('ACES filmic', 'aces'), @('DICE neutral', 'dice'), @('Reinhard', 'reinhard'), @('Off (the game''s own picture)', 'off')) 'game' 'Tone mapping and grading before the HUD, built in (native RenoDX-style HDR; no ReShade needed). Only with HDR on. Peak brightness below is its target; exposure, contrast, saturation, black floor, vignette and the rest are in F10 (Picture), live. Off: the game''s HDR as before.' | Out-Null
Add-Choice 'hdr_max_nits' 'Peak brightness' @(@('The monitor''s own', 'display'), @('400 nits', '400'), @('600 nits', '600'), @('1000 nits', '1000'), @('1500 nits', '1500'), @('4000 nits', '4000')) 'display' 'The peak the game tone-maps to. The monitor''s own is what Windows reports; set it lower if highlights clip.' | Out-Null
# RenoDX's grading (native), the game's settings F10 shows too: shown with the rest once HDR is on.
foreach ($k in $hdrRowKeys) { if ($k -notin 'hdr_tonemap', 'hdr_peak_nits') { Add-RowChoice $k } }
# The calibration with the player's own HDR screenshots (F11 in play), tone mapped live (the wizard's page).
$hdrCal = New-Object System.Windows.Forms.Button
$hdrCal.Text = 'HDR calibration with your screenshots...'
$hdrCal.Location = New-Object System.Drawing.Point(($script:col + 10), ($script:y + 4))
$hdrCal.Size = New-Object System.Drawing.Size(330, 30)
$hdrCal.Add_Click({ Show-Wizard 'hdrtone' })
$script:page.Controls.Add($hdrCal)
# (Under its button: beside it, it ran 350 past the column and the tab scrolled sideways.)
Add-Label 'F11 in play (HDR on) saves an HDR screenshot to the hdrcalibration folder; the calibration shows it tone mapped live.' ($script:y + 38) ($script:col + 10) 530 $true 34 | Out-Null
$script:y += 80
# The screenshots F11 also makes (screenshots\: HDR .jxr and SDR .png): listed, the HDR one viewed in Windows Photos.
$shotsBtn = New-Object System.Windows.Forms.Button
$shotsBtn.Text = 'Screenshots (view in HDR)...'
$shotsBtn.Location = New-Object System.Drawing.Point(($script:col + 10), ($script:y + 4))
$shotsBtn.Size = New-Object System.Drawing.Size(330, 30)
$shotsBtn.Add_Click({ Show-Screenshots })
$script:page.Controls.Add($shotsBtn)
# (Under its button: beside it, it ran 350 past the column and the tab scrolled sideways.)
Add-Label 'Each F11 also saves the picture to the screenshots folder: an HDR .jxr (Windows Photos shows it in HDR) and an SDR .png to share.' ($script:y + 38) ($script:col + 10) 530 $true 34 | Out-Null
$script:y += 80
$hdrGroup = Stop-Group
$hdrOffNote = Add-Label 'Turn HDR10 output on for its tone mapping and grading (RenoDX''s controls).' $hdrNoteY 580 540 $true 20
function Update-HdrGroup { $on = (Get-Choice 'hdr') -eq 'on'; Set-GroupVisible $hdrGroup $on; $hdrOffNote.Visible = -not $on }
$choices['hdr'].Add_SelectedIndexChanged({ Update-HdrGroup })
Update-HdrGroup

# ================= Input =================
# How you play: mouse and keyboard or a controller, and each's options (the keys themselves: Controls tab).
$script:page = New-Page 'Input'
Start-Column 0
Add-Heading 'Mouse and keyboard'
$mnkNote = Add-Label 'Keyboard and mouse bindings are configured in controls.ini (loaded directly by the engine).' $script:y 10 540 $true 28
$script:y += $mnkNote.Height + 6
$script:deadY = $script:y
Start-Group
Add-Choice 'kbm_controls' 'Mouse and keyboard' @(@('Off (gamepad)', 'off'), @('On', 'on')) 'off' '' | Out-Null
Add-Choice 'input_mix' 'Mix inputs' @(@('On', 'on'), @('Off', 'off')) 'off' '' | Out-Null
# Smooth frame pacing with mouse and keyboard is not recommended (the mouse camera stutters): turning mouse and
# keyboard on puts the cap there once, and smooth stays choosable with a warning in red beside it. Back to the
# controller, smooth comes back if this put the cap there.
$script:pacingForced = $false
$pacingWarn = Add-Label '' ($script:y) 10 540 $false 18
$pacingWarn.ForeColor = [System.Drawing.Color]::FromArgb(255, 80, 80)
$pacingWarn.Font = New-Object System.Drawing.Font('Segoe UI', 9, [System.Drawing.FontStyle]::Bold)
$script:y += 22
function Set-PacingValue([string]$v) {
    $c = $choices['frame_pacing']
    for ($i = 0; $i -lt $c.Tag.Count; $i++) { if ($c.Tag[$i][1] -eq $v) { if ($c.SelectedIndex -ne $i) { $c.SelectedIndex = $i }; return } }
}
function Update-PacingWarn {
    $pacingWarn.Text = if ((Get-Choice 'kbm_controls') -eq 'on' -and (Get-Choice 'frame_pacing') -eq 'smooth') { 'Smooth frame pacing: not recommended with mouse and keyboard (the camera stutters)' } else { '' }
}
function Update-PacingLock {
    if ((Get-Choice 'kbm_controls') -eq 'on') {
        if (-not $script:loading -and (Get-Choice 'frame_pacing') -eq 'smooth') { $script:pacingForced = $true; Set-PacingValue 'cap' }
    } elseif ($script:pacingForced) {
        $script:pacingForced = $false; Set-PacingValue 'smooth'   # back to the Smooth the player had chosen
    }
    Update-PacingWarn
}
$choices['kbm_controls'].Add_SelectedIndexChanged({ Update-PacingLock })
$choices['frame_pacing'].Add_SelectedIndexChanged({ Update-PacingWarn })
Update-PacingWarn
Add-Choice 'mouse_confine' 'Keep the mouse in the window' @(@('On (default)', 'on'), @('Off', 'off')) 'on' '' | Out-Null
Set-GroupVisible (Stop-Group) $false
$script:y = $script:deadY
Add-Choice 'prompts' 'Button prompts' @(@('Auto (your keys with mouse and keyboard on, else the pad''s)', 'auto'), @('Xbox', 'xbox'), @('PlayStation', 'playstation'), @('Keyboard keys', 'keys')) 'auto' 'Which buttons the game''s hints show. Keyboard keys are the ones bound on the Controls tab (Interact shows F if F is bound to it). Auto: your keys while mouse and keyboard is on, PlayStation symbols when a DualSense/DS4 is in, else Xbox.' | Out-Null
Add-Choice 'mixed_input' 'Mixed input (live controller / KB+M)' @(@('On (auto-switch controller / KB+M input, default)', 'on'), @('Off (prefer startup input device)', 'off')) 'on' 'Seamlessly switches active input between controller and keyboard/mouse as you use them without releasing mouse look (VELO_MIXED_INPUT).' | Out-Null
$script:y += 6
Add-Heading 'Camera'
Add-GameChoice 'vehicle_camera' 'Driving camera' @(@('The game''s own', 'default'), @('Auto (re-centres 1.5 s after the mouse)', 'auto'), @('Never re-centre', 'off'), @('The game''s own (on)', 'on')) 'Auto-centre, for mouse players. Game build 1.0.2.1. Shared with F10.' | Out-Null
Start-Column 570
Add-Heading 'Controller'
Add-Choice 'ds_triggers' 'PS5 adaptive triggers' @(@('Auto (with a PlayStation pad)', 'auto'), @('Off', 'off')) 'auto' 'DualSense adaptive triggers.' | Out-Null
Add-Choice 'ds_haptics' 'PS5 haptics' @(@('Auto (with a PlayStation pad)', 'auto'), @('Off', 'off')) 'auto' 'DualSense haptics and rumble.' | Out-Null
Add-Choice 'ds_haptics_gain' 'PS5 haptics strength' @(@('+8 dB (default)', '8'), @('+12 dB', '12'), @('+14 dB', '14'), @('+16 dB', '16'), @('+18 dB', '18'), @('+20 dB', '20'), @('+22 dB', '22'), @('Strongest (+24 dB)', '24')) '8' 'Gain on DualSense haptic sounds (VELO_HAPTICS_GAIN_DB).' | Out-Null
Add-Choice 'ds_trigger_rumble' 'PS5 trigger rumble' @(@('Vibration (the default)', 'vibration'), @('Rigid wall', 'wall')) 'vibration' 'Trigger rumble mode (VELO_DS_TRIGGER_RUMBLE).' | Out-Null
Add-Choice 'ds_lightbar' 'PS5 light bar' @(@('As the game sets it', 'game'), @('Off', 'off'), @('Red', 'red'), @('Amber', 'amber'), @('Magenta', 'magenta'), @('White', 'white')) 'game' 'DualSense light bar colour.' | Out-Null
Add-Choice 'ds_trigger_strength' 'PS5 trigger strength' @(@('Strong', 'strong'), @('Medium', 'medium'), @('Weak', 'weak'), @('Off', 'off')) 'strong' 'Resistance and vibration on the DualSense adaptive triggers.' | Out-Null
$script:deadY = $script:y
Start-Group
Add-Choice 'pad_hides_cursor' 'Hide cursor on controller' @(@('On', 'on'), @('Off', 'off')) 'on' '' | Out-Null
Add-Choice 'ds_speed_limiter' 'PS5 Adaptive Speed Limiter' @(@('On', 'on'), @('Off', 'off')) 'on' '' | Out-Null
Add-Choice 'ds_full_power' 'PS5 full trigger power' @(@('On', 'on'), @('Off', 'off')) 'on' '' | Out-Null
Add-Choice 'ds_touchpad' 'PS touchpad gestures' @(@('Auto', 'auto'), @('Map only', 'map'), @('Split', 'split'), @('Off', 'off')) 'auto' '' | Out-Null
Add-Choice 'ds_pad' 'PlayStation pad' @(@('Auto', 'auto'), @('Both', 'both'), @('Off', 'off')) 'auto' '' | Out-Null
Add-Choice 'ds_ps5_drive' 'PS5 driving feel' @(@('On', 'on'), @('Off', 'off')) 'on' '' | Out-Null
Add-Choice 'ds_haptics_layers' 'PS5 haptic layers' @(@('On', 'on'), @('Off', 'off')) 'on' '' | Out-Null
Add-Choice 'ds_haptics_band' 'PS5 haptics band limit' @(@('On', 'on'), @('Off', 'off')) 'on' '' | Out-Null
Add-Choice 'ds_lightbar_idle' 'PS5 light bar at the start' @(@('Off', 'off'), @('Blue', 'blue')) 'off' '' | Out-Null
Add-Choice 'ds_create' 'PS5 Create button' @(@('Console', 'console'), @('View', 'view')) 'console' '' | Out-Null
Set-GroupVisible (Stop-Group) $false
$script:y = $script:deadY

# ================= Performance =================
$script:page = New-Page 'Performance'
Start-Column 0
Add-Heading 'Shader building (on suits most PCs)'
Add-Choice 'cull_first' 'Visible shaders first' $onOff 'on' 'The shaders that decide what is visible (trees, objects) are built before any other and always waited for, so nothing flickers in or out.' | Out-Null
Add-Choice 'compile_threads' 'Shader build threads' @(@('Default (three quarters, fewer with 24 GB of RAM or less)', 'default'), @('Three quarters (room for other programs)', 'high'), @('8', '8'), @('4', '4')) 'default' 'Threads that build shaders on first start.' | Out-Null
$script:deadY = $script:y
Start-Group
Add-Choice 'compile_async' 'Build shaders in the background' $onOff 'on' '' | Out-Null
Add-Choice 'threads_auto' 'Thread pools by CPU' $onOff 'on' '' | Out-Null
Add-Choice 'apu_workers' 'Audio decoding on its own threads' $onOff 'off' '' | Out-Null
Add-Choice 'dsp_thread' 'Reverb on its own thread' $onOff 'off' '' | Out-Null
Add-Choice 'xma_pool' 'Pooled audio buffers' $onOff 'off' '' | Out-Null
Add-Choice 'pipeline_hold' 'Pipelines kept in memory' @(@('All', 'all'), @('Drawn', 'drawn')) 'all' 'All also keeps pipelines that blocked a draw. With 32 GiB of system RAM or less, or with Memory mode set to Low RAM, only drawn pipelines are kept.' | Out-Null
Set-GroupVisible (Stop-Group) $false
$script:y = $script:deadY
Add-Choice 'pipeline_wait' 'When a shader is late' @(@('Wait for it (always right)', 'full'), @('Wait at most 8 ms', '8'), @('Wait at most 4 ms', '4')) 'full' 'Full: a draw waits until its shader is built. A number: after that long the draw is skipped this frame; smoother while driving, but a new material can show black or missing until its shader is built (minutes after an update).' | Out-Null
Add-Choice 'vram_priority' 'Screen surfaces in VRAM' @(@('Default (on above 12 GB)', 'default'), @('On', 'on'), @('Off', 'off')) 'default' 'The picture''s own surfaces (render targets, depth, frame generation) are kept on the card ahead of streamed textures when video memory runs short, so frames do not stall on them. It uses more video memory: best with 16 GB or more; on by default over 12 GB, off for 12 GB or less.' | Out-Null
Add-Choice 'cpu_cores' 'CPU cores' @(@('Fast cores (default)', 'fast'), @('Free (Windows decides)', 'free'), @('The game''s own', 'title')) 'fast' 'Fast: favors P-cores or the larger L3 cache when they can accommodate the frame workers. Free: Windows places the game threads.' | Out-Null
Start-Column 570
$script:deadY = $script:y
Start-Group
Add-Choice 'first_draw' 'Shaders made in play' @(@('Default', 'off'), @('All', 'on')) 'off' '' | Out-Null
Add-Choice 'kept_auto_cap' 'Kept textures on small cards' @(@('On', 'on'), @('Off', 'off')) 'on' '' | Out-Null
Set-GroupVisible (Stop-Group) $false
$script:y = $script:deadY
Add-Heading 'System memory'
Add-Choice 'low_memory' 'Memory mode' @(@('Auto', 'off'), @('Low RAM', 'on')) 'off' 'Auto: automatic memory optimization with zero performance impact. Low RAM: saves extra RAM (~0.5-1 GB) for 16 GB PCs by trimming prewarm and streaming caches; may add slight pop-in or load hitches. Applies at the next start; a value for the same variable in env.ini or the shell still wins.' | Out-Null
Add-Heading 'Video memory'
Add-Choice 'kept_textures' 'Kept texture levels' @(@('As much as the card allows (default)', 'default'), @('At most 16 GB', '16384'), @('At most 8 GB', '8192'), @('At most 4 GB', '4096'), @('At most 2 GB', '2048')) 'default' 'velo keeps detailed texture levels the game let go, in case it asks again: video memory fills up to just under the card''s budget and stays there. That is a cache, not a leak. Cap it to keep memory for other programs or recording.' | Out-Null
Add-GameChoice 'vram_limit' 'Video memory limit' @(@('Default (off: Windows'' budget)', 'default'), @('Off', 'off'), @('90% of the card''s memory', '90%'), @('85% of the card''s memory', '85%'), @('80% of the card''s memory', '80%'), @('75% of the card''s memory', '75%'), @('70% of the card''s memory', '70%'), @('65% of the card''s memory', '65%'), @('60% of the card''s memory', '60%'), @('55% of the card''s memory', '55%'), @('50% of the card''s memory', '50%')) 'Holds velo to a share of the card''s own memory (90% at most): the kept textures and the layer''s pools stay under it, leaving room for other programs or recording. Shared with F10, where a change applies at once. The game''s own streaming is not cut by it (see its budget below).' | Out-Null
Add-Choice 'card_budget' 'Video memory velo may use' @(@('What Windows allows (default)', 'default'), @('24 GB', '24576'), @('16 GB', '16384'), @('12 GB', '12288'), @('10 GB', '10240'), @('8 GB', '8192')) 'default' 'A fixed budget in MB, for testing how a smaller card behaves. The Video memory limit above takes its place whenever it is set (in F10 too), so leave this at default and use the limit.' | Out-Null
Add-Choice 'stream_budget' 'Game''s streaming budget' @(@('Auto (lower on cards of 10 GB or less)', 'default'), @('The game''s own, always', 'title'), @('5000 MB', '5000'), @('4000 MB', '4000')) 'default' 'The game''s own budget for streamed textures and geometry (6236 MB as a Series X, 3977 as a Series S). Auto: on a card of 10 GB or less where the game''s own would take most of the card (a Series X on 8 GB), velo lowers it in the card''s ratio (about 3800 MB on 8 GB). Lower: textures get coarser; too low and they pop.' | Out-Null
Add-Heading 'Fast paths (turn one off only to test a problem)'
Add-Choice 'opt_fast_heap_tables' 'Fast heap tables' $onOff 'on' '' | Out-Null
Add-Choice 'opt_copy_batch' 'Copy batching' $onOff 'on' '' | Out-Null
Add-Choice 'opt_view_mirror' 'Descriptor view mirror' $onOff 'on' '' | Out-Null
Add-Choice 'opt_list_reuse' 'Command list reuse' $onOff 'on' '' | Out-Null
Add-Choice 'opt_release_held' 'Release held memory' $onOff 'on' '' | Out-Null
$script:deadY = $script:y
Start-Group
Add-Choice 'opt_window_clip' 'Clip GPU-owned windows' $onOff 'on' '' | Out-Null
Add-Choice 'exec_batch' 'Batched submissions' $onOff 'on' '' | Out-Null
Add-Choice 'copy_in_place' 'Copies read in place' $onOff 'on' '' | Out-Null
Add-Choice 'mesh_warm' 'Warm new mesh pipelines' $onOff 'on' '' | Out-Null
Add-Choice 'd3d12_background' 'Driver background recompiles' @(@('Off', 'off'), @('On', 'on')) 'off' '' | Out-Null
Add-Choice 'arena_keep' 'Keep freed streaming memory' $onOff 'on' '' | Out-Null
Add-Choice 'host_dedupe' 'Skip repeated state' $onOff 'on' '' | Out-Null
Add-Choice 'defer_lists' 'Translate lists on velo''s threads' $onOff 'on' '' | Out-Null
Set-GroupVisible (Stop-Group) $false
$script:y = $script:deadY

# ================= NVIDIA / AMD / Intel =================
# Each maker's upscaler, frame generation and fixes on a tab of its own. All are available whatever the
# card; a tab for another maker's cards says so, and warns once when it is opened.
$mine = if ($isNvidia) { 'nvidia' } elseif ($isAmd) { 'amd' } elseif ($isIntel) { 'intel' } else { '' }
$makerName = @{ nvidia = 'NVIDIA GeForce'; amd = 'AMD Radeon'; intel = 'Intel Arc' }
$makerTabs = @{}
function New-MakerPage([string]$maker, [string]$title) {
    $script:page = New-Page $title
    $makerTabs[$title] = $maker
    Start-Column 0
    if ($mine -and $maker -ne $mine) {
        $w = Add-Label "These options are for $($makerName[$maker]) cards. This PC has $gpu ($($makerName[$mine])): most of them do nothing on it, and some (the fixes) cost long shader rebuilds or break the picture. Change them only to test." 8 10 1110 $false 36
        $w.ForeColor = $Theme.Warn
        $w.Font = New-Object System.Drawing.Font('Segoe UI', 9, [System.Drawing.FontStyle]::Bold)
        # (Bold takes more room than the label was measured for: measured again in its own font.)
        $w.Height = Measure-LabelHeight $w.Text $w.Font $w.Width
        $script:y = $w.Top + $w.Height + 10
    } elseif (-not $mine) {
        Add-Label "velo could not tell which maker made this PC's card ($gpu): choose the tab of its maker." 8 10 1110 $true 20 | Out-Null
        $script:y = 36
    } else {
        Add-Label "Your card: $gpu." 8 10 1110 $true 20 | Out-Null
        $script:y = 36
    }
    $script:y
}
# The game's upscaler and frame generator rows, each one value for every maker: kept here, out of sight,
# and chosen through each maker's tab (its own values, or "not this maker's").
$makerPicks = [System.Collections.Generic.List[object]]::new()
$script:syncing = $false
foreach ($k in 'upscaler', 'frame_generator') {
    $items = Get-RowItems $k
    if (-not $items) { continue }
    $r = Get-GameRow $k
    $list = [System.Collections.Generic.List[object]]::new()
    foreach ($i in $items) { $list.Add($i) }
    $at = -1
    for ($i = 0; $i -lt $list.Count; $i++) { if ($list[$i][1] -eq $r.Value) { $at = $i; break } }
    if ($at -lt 0 -and $r.Value) { $list.Add(@("Custom: $($r.Value)", $r.Value)); $at = $list.Count - 1 }
    $c = New-Object System.Windows.Forms.ComboBox
    $c.DropDownStyle = 'DropDownList'
    foreach ($i in $list) { [void]$c.Items.Add($i[0]) }
    $c.SelectedIndex = [Math]::Max(0, $at)
    $c.Tag = $list
    $c.AccessibleName = $list[[Math]::Max(0, $at)][1]
    $gameChoices[$k] = $c
}
function Sync-MakerPicks {
    $script:syncing = $true
    foreach ($m in $makerPicks) {
        $v = Get-GameChoice $m.Key
        $want = if ($v -in $m.Values) { $v } else { '__none' }
        for ($i = 0; $i -lt $m.Combo.Tag.Count; $i++) { if ($m.Combo.Tag[$i][1] -eq $want) { $m.Combo.SelectedIndex = $i; break } }
    }
    $script:syncing = $false
    Update-TechStatus
}
function Get-TechName([string]$key, [string]$v) {
    $names = @{ dlss = 'NVIDIA DLSS (NVIDIA tab)'; 'dlss-rr' = 'NVIDIA DLSS Ray Reconstruction (NVIDIA tab)'; fsr = 'AMD FSR (AMD tab)'; off = 'off'; default = 'the game''s own' }
    if ($key -eq 'frame_generator') { $names = @{ dlss = 'NVIDIA DLSS (NVIDIA tab)'; skodar = 'Skodar (the replacement for the Streamline option; NVIDIA tab)'; fsr = 'AMD FSR (AMD tab)'; mvfg = 'MVFG (any card: AMD or Intel tab)'; default = 'the default (DLSS on NVIDIA, else FSR)' } }
    if ($names.ContainsKey($v)) { $names[$v] } else { $v }
}
function Update-TechStatus {
    if (-not $techStatus) { return }
    $up = if ($gameChoices.Contains('upscaler')) { Get-TechName 'upscaler' (Get-GameChoice 'upscaler') } else { '?' }
    $fg = if ($gameChoices.Contains('frame_generator')) { Get-TechName 'frame_generator' (Get-GameChoice 'frame_generator') } else { '?' }
    $xe = if ($choices.Contains('xess_fg') -and (Get-Choice 'xess_fg') -ne 'off') { " - XeSS $((Get-Choice 'xess_fg'))x in its place (Intel tab)" } else { '' }
    # Dynamic frame generation (the Display tab's target): said beside the generator, so it is plain which runs.
    $dyn = 
    if ($choices.Contains('fg_target') -and (Get-Choice 'fg_target') -ne 'off' -and -not $xe) {
        $t = Get-Choice 'fg_target'; $dyn = " - DYNAMIC: the multiplier changes to reach $(if ($t -eq 'auto') { 'the frame cap' } else { "$t fps" }) (DLSS only)"
    }
    $techStatus.Text = "Upscaler: $up`nFrame generator: $fg$xe$dyn"
}
function Update-DeveloperModeNotice {
    if (-not $developerModeLink) { return }
    $xessMultiplier = if ($choices.Contains('xess_fg')) { Get-Choice 'xess_fg' }
    $notice = Get-DeveloperModeNotice (Test-FrameGenerationEnabled (Get-GameValue 'frame_generation') $xessMultiplier)
    $developerModeLink.Text = $notice
    $developerModeLink.Visible = [bool]$notice
}
# A maker's choice for a shared row: its own values, or "not this maker's" (which, if the row held one
# of this maker's values, puts the game's own back).
function Add-MakerPick([string]$key, [string]$label, [object[]]$own, [string]$none, [string]$hint) {
    if (-not $gameChoices.Contains($key)) { return }
    $list = [System.Collections.Generic.List[object]]::new()
    foreach ($i in $own) { $list.Add($i) }
    $list.Add(@($none, '__none'))
    Add-Label $label ($script:y + 3) ($script:col + 10) 180 | Out-Null
    $c = New-Object System.Windows.Forms.ComboBox
    $c.DropDownStyle = 'DropDownList'
    $c.Location = New-Object System.Drawing.Point(($script:col + 195), $script:y)
    $c.Size = New-Object System.Drawing.Size(340, 24)
    foreach ($i in $list) { [void]$c.Items.Add($i[0]) }
    $c.Tag = $list
    $script:page.Controls.Add($c)
    $values = @($own | ForEach-Object { $_[1] })
    $makerPicks.Add([pscustomobject]@{ Key = $key; Combo = $c; Values = $values })
    $c.Add_SelectedIndexChanged({
        if ($script:syncing) { return }
        $pick = $this
        $m = $makerPicks | Where-Object { $_.Combo -eq $pick } | Select-Object -First 1
        $v = $pick.Tag[$pick.SelectedIndex][1]
        if ($v -eq '__none') { if ((Get-GameChoice $m.Key) -in $m.Values) { Set-GameChoice $m.Key 'default' } }
        else { Set-GameChoice $m.Key $v }
        Sync-MakerPicks
    })
    if ($hint) { $script:y += Add-Hint $hint } else { $script:y += 32 }
}

# ---- NVIDIA ----
$top = New-MakerPage 'nvidia' 'NVIDIA'
Add-Heading 'DLSS upscaling'
Add-MakerPick 'upscaler' 'Upscaler' @(@('DLSS', 'dlss'), @('DLSS Ray Reconstruction', 'dlss-rr')) 'Not DLSS (another maker''s, or the game''s own)' 'DLSS upscales the picture; Ray Reconstruction also replaces the game''s ray-tracing denoisers (sharper reflections and lighting, costs more). Render size: Upscaler mode on the Game tab; Ray Reconstruction''s below.'
Add-RowChoice 'rr_preset'
Add-Choice 'dlss_preset' 'DLSS model preset' @(@('Default (M)', 'default'), @('K (transformer, best quality)', 'k'), @('J (less ghosting, more flicker)', 'j'), @('L (sharper, costlier)', 'l'), @('M (fast transformer)', 'm')) 'default' 'Which DLSS Super Resolution model runs (NVIDIA''s presets). K is NVIDIA''s quality default, M its Performance default, L its Ultra Performance one.' | Out-Null
Add-RowChoice 'rr_mode' 'Default follows Upscaler mode.'
Add-Heading 'DLSS frame generation and Reflex'
Add-MakerPick 'frame_generator' 'Frame generator' @(@('Default (DLSS / Streamline on NVIDIA, else FSR)', 'default'), @('DLSS / Streamline (NVIDIA)', 'dlss'), @('Skodar (NVIDIA, restart required)', 'skodar')) 'Not DLSS (another maker''s)' 'DLSS uses the backend selected below. Skodar uses its own Streamline swap chain, camera, and HUD-less frame when available. Install Streamline in Setup and restart after selecting Skodar.'
Add-Choice 'fg_camera' 'FG Camera Mode' @(@('Projection (Default)', 'projection'), @('Synced (GPU)', 'synced'), @('Real (CPU)', 'real')) 'projection' 'Camera data sent to DLSS Frame Generation. Projection avoids pan ghosting; Synced (GPU) uses render-frame matrices to reduce character warble; Real uses legacy CPU camera.' | Out-Null
Add-Choice 'streamline' 'NVIDIA Streamline FG' @(@('On: through Streamline (default)', 'on'), @('Off: through NGX', 'off')) 'on' 'Runs NVIDIA DLSS Frame Generation via bin\streamline (recommended for Epoch-3). Skodar does not use it.' | Out-Null
# Skodar replaces this row (it loads Streamline itself): greyed out while Skodar is the frame generator.
function Update-StreamlineRow {
    if (-not $choices.Contains('streamline') -or -not $gameChoices.Contains('frame_generator')) { return }
    $choices['streamline'].Enabled = (Get-GameChoice 'frame_generator') -ne 'skodar'
}
if ($gameChoices.Contains('frame_generator')) { $gameChoices['frame_generator'].Add_SelectedIndexChanged({ Update-StreamlineRow }) }
Update-StreamlineRow
Add-RowChoice 'reflex'
Add-Heading 'Experimental'
Start-Group
Add-Choice 'frame_warp' 'Reflex 2 Frame Warp' $onOff 'off' 'Updates the camera before each native present. For 3x or 4x DLSS Multi Frame Generation, choose DLSS as the frame generator and enable Frame Warp. Restart to apply.' | Out-Null
Add-Choice 'mfg_unlocker' 'MFG Unlocker (RTX 20, 30, 40)' @(@('Auto: built-in on RTX 40, else an installed DLL', 'auto'), @('On', 'on'), @('Off', 'off')) 'auto' 'Auto turns the built-in unlock on for RTX 40 and looks for an installed MFG proxy, including bin\winmm.dll, on RTX 20 and 30. For an external unlocker, install Streamline, select DLSS as the generator, choose 3x or 4x on the Game tab and restart. RTX 40 can also use the built-in unlock with a compatible DLSS-G model. Auto leaves it off when Skodar is the frame generator; On still turns it on.' | Out-Null
# Not on an RTX 50 card (11 Dec): its multi frame generation is its own; launch.ps1 and velo.exe refuse it there too.
if ($gpu -match 'RTX\s*50[0-9]{2}') {
    # (Set-ChoiceValue comes later in the script.)
    $c = $choices['mfg_unlocker']
    for ($i = 0; $i -lt $c.Tag.Count; $i++) { if ($c.Tag[$i][1] -eq 'off') { $c.SelectedIndex = $i } }
    $c.Enabled = $false
}
Add-Label 'The NVIDIA shader heap and the GPU preference are on the Setup tab.' $script:y 10 525 $true 20 | Out-Null
Start-Column 570
$script:y = $top
$dlssNoteY = $script:y
Start-Group
Add-Heading 'DLSS 5: 3D-Guided Neural Rendering (known to be buggy: leave it off)'
Add-Choice 'dlss_nr' 'Neural rendering' @(@('Off (recommended)', 'off'), @('On (known to be buggy)', 'on')) 'off' 'Known to be buggy under velo: try it only to test, and report what you see. NVIDIA''s DLSS 5 model re-lights and re-shades each frame after DLSS (photoreal lighting and materials). Needs DLSS (or DLAA) as the upscaler in F10 and the model added on the Setup tab. RTX 50 by NVIDIA''s word; the FP16 build is for older RTX cards. Costs a lot of GPU time; untested in velo.' | Out-Null
Add-Choice 'dlss_nr_build' 'Model build' @(@('Standard (RTX 50)', 'standard'), @('Unlocked (FP16, RTX 20/30/40)', 'fp16')) 'standard' '' | Out-Null
Add-Choice 'dlss_nr_intensity' 'Intensity' @(@('0.09 (default)', '0.09'), @('1.0 (full)', '1.0'), @('0.75', '0.75'), @('0.5', '0.5'), @('0.25', '0.25')) '0.09' 'How much of the model''s picture is shown over the game''s.' | Out-Null
Add-Choice 'dlss_nr_structure' 'Structure' @(@('0.26 (default)', '0.26'), @('0.7 (RTX Remix''s)', '0.7'), @('1.0', '1.0'), @('0.5', '0.5'), @('0.3', '0.3'), @('0', '0')) '0.26' 'How much surface detail and material structure the model adds.' | Out-Null
Add-Choice 'dlss_nr_tone' 'Tone' @(@('0.16 (default)', '0.16'), @('0.3 (RTX Remix''s)', '0.3'), @('0.5', '0.5'), @('0.7', '0.7'), @('0.1', '0.1'), @('0', '0')) '0.16' 'How much the model changes local lighting and tone.' | Out-Null
Add-Choice 'dlss_nr_skin' 'Characters' @(@('0.18 (default)', '0.18'), @('0.5 (RTX Remix''s)', '0.5'), @('0.3', '0.3'), @('0.7', '0.7'), @('1.0', '1.0'), @('0 (leave faces alone)', '0')) '0.18' 'Structure strength on the characters the model finds (with Auto mask).' | Out-Null
Add-Choice 'dlss_nr_automask' 'Auto mask' $onOff 'on' 'The model finds characters itself and treats them apart.' | Out-Null
Add-Choice 'dlss_nr_model' 'Look' @(@('Model A', 'a'), @('Model B', 'b'), @('Model C (default)', 'c')) 'c' 'NVIDIA''s three appearance models (RTX Remix''s Model A to C).' | Out-Null
Add-Choice 'dlss_nr_network' 'Network' @(@('B: lighter (RTX Remix''s)', 'b'), @('A: full', 'a')) 'b' 'The network size: B costs less GPU time.' | Out-Null
$dlss5Group = Stop-Group
$dlss5OffNote = Add-Label 'DLSS 5 neural rendering: its options show once the upscaler is DLSS or DLSS Ray Reconstruction (Upscaler, left).' $dlssNoteY 580 540 $true 36
# Shown while the upscaler is DLSS (or not yet known: the game has not written its settings file).
function Update-Dlss5Group {
    $on = -not $gameChoices.Contains('upscaler') -or (Get-GameChoice 'upscaler') -in 'dlss', 'dlss-rr'
    Set-GroupVisible $dlss5Group $on; $dlss5OffNote.Visible = -not $on
}
if ($gameChoices.Contains('upscaler')) { $gameChoices['upscaler'].Add_SelectedIndexChanged({ Update-Dlss5Group }) }
Update-Dlss5Group
Set-GroupVisible (Stop-Group) $false

Add-Choice 'nvapi_cvv' 'CPU-visible memory (RTX 20)' @(@('Off (default)', 'off'), @('On', 'on')) 'off' 'For cards without D3D12''s GPU upload heaps (RTX 20, or Windows 10 / before 11 24H2) with Resizable BAR on: velo writes some buffers straight into the card''s memory through NVIDIA''s driver (NVAPI). Nothing changes where the card already has those heaps. From bandaid.' | Out-Null

# The NVIDIA driver's own settings for velo.exe, written into its profile (the shader heap's, "Velo (shader
# heap)") by velo.exe nv-profile --set, one administrator prompt (after RHI's driver settings, RankFTW/RHI,
# GPL-3.0). Default leaves the driver's own value.
Start-Group
Add-Heading 'NVIDIA driver profile for velo.exe'
Add-Choice 'nv_power' 'Power management' @(@('Default (the driver''s)', 'default'), @('Prefer maximum performance', '0x1'), @('Optimal power', '0x5'), @('Adaptive', '0x0')) 'default' 'The card''s clocks while the game runs. Maximum performance stops clocks dropping in light scenes (steadier frame times, more power).' | Out-Null
Add-Choice 'nv_low_latency' 'Low Latency Mode' @(@('Default (the driver''s)', 'default'), @('Off', '0'), @('On', '1'), @('Ultra', '2')) 'default' 'The driver''s queue of frames ahead. With Reflex on (frame generation turns it on), Reflex takes this over.' | Out-Null
Add-Choice 'nv_vsync' 'Vertical sync (driver)' @(@('Default (the driver''s)', 'default'), @('Use the game''s setting', '0x60925292'), @('Force off', '0x08416747'), @('Force on', '0x47814940'), @('Fast Sync', '0x18888888')) 'default' 'Over velo''s own frame cap and sync interval. With G-SYNC: Force on in the driver and the game''s cap below the refresh is NVIDIA''s advice.' | Out-Null
Add-Choice 'nv_shader_cache' 'Driver shader cache size' @(@('Default (the driver''s)', 'default'), @('10 GB', '0x2800'), @('100 GB', '0x19000'), @('Unlimited', '0xFFFFFFFF')) 'default' 'How much compiled shader code the driver keeps on disk between runs. The game builds tens of thousands of pipelines: a small cache rebuilds some each start.' | Out-Null
Add-Choice 'nv_smooth_motion' 'Smooth Motion (RTX 40/50)' @(@('Default (off)', 'default'), @('Off', '0'), @('On (DX12)', '1')) 'default' 'The driver''s own frame generation. Not with DLSS or Skodar frame generation: one generator at a time.' | Out-Null
$bNvWrite = New-Object System.Windows.Forms.Button
$bNvWrite.Text = 'Write these to the driver (asks for administrator rights)'
$bNvWrite.Location = New-Object System.Drawing.Point(($script:col + 10), $script:y); $bNvWrite.Size = New-Object System.Drawing.Size(530, 30)
$script:page.Controls.Add($bNvWrite)
$script:y += 40
function Get-NvDriverSets {
    $s = @()
    $v = Get-Choice 'nv_power'; if ($v -and $v -ne 'default') { $s += "0x1057EB71=$v" }
    $v = Get-Choice 'nv_low_latency'
    if ($v -and $v -ne 'default') {
        $m = [int]$v
        $s += "0x007BA09E=$([int]($m -ge 1))"; $s += "0x0005F543=$m"; $s += "0x10835000=$([int]($m -eq 2))"
    }
    $v = Get-Choice 'nv_vsync'; if ($v -and $v -ne 'default') { $s += "0x00A879CF=$v" }
    $v = Get-Choice 'nv_shader_cache'; if ($v -and $v -ne 'default') { $s += "0x00AC8497=$v" }
    $v = Get-Choice 'nv_smooth_motion'; if ($v -and $v -ne 'default') { $s += "0xB0D384C0=$v"; if ($v -eq '1') { $s += '0xB0CC0875=1' } }
    $s
}
$bNvWrite.Add_Click({
    $sets = @(Get-NvDriverSets)
    $velo = Join-Path $Bin 'velo.exe'
    $activeLeaf = Split-Path -Leaf (Get-ActiveVeloExe -BinDir $Bin -RootDir $Root)
    [string[]]$argv = @('nv-profile', '--mb', "$(Get-WantedShaderHeapMb)")
    if ($activeLeaf -ne 'velo.exe') { $argv += @('--exe', $activeLeaf) }
    $argv += @($sets | ForEach-Object { '--set'; $_ })
    try {
        # Not -WindowStyle Hidden: an elevated process started hidden is what antivirus heuristics look for (Kaspersky took
        # RC9's launcher.ps1 for a trojan); its console shows for a moment instead.
        $pr = Start-Process -FilePath $velo -ArgumentList $argv -Verb RunAs -Wait -PassThru
        $out.AppendText("NVIDIA profile: $(if ($pr.ExitCode -eq 0) { "written ($($sets.Count) setting(s) and the shader heap)" } else { "not written (exit $($pr.ExitCode))" })`r`n")
    } catch { $out.AppendText("NVIDIA profile: not written ($($_.Exception.Message))`r`n") }
})
Set-GroupVisible (Stop-Group) $false

# ---- AMD ----
$top = New-MakerPage 'amd' 'AMD'
Add-Heading 'FSR upscaling'
Add-MakerPick 'upscaler' 'Upscaler' @(, @('FSR (FSR 4 where the card has it, else 3.1)', 'fsr')) 'Not FSR (another maker''s, or the game''s own)' 'AMD''s upscaler; runs on any card. Render size and sharpening: Game tab.'
Add-Heading 'FSR frame generation and Anti-Lag'
Add-MakerPick 'frame_generator' 'Frame generator' @(@('FSR frame generation', 'fsr'), @('MVFG (the layer''s own, 2x-4x)', 'mvfg')) 'Not FSR or MVFG (another maker''s)' 'FSR: AMD''s generator, one picture between two frames (2x), on any card. MVFG: velo''s own generator from the game''s motion vectors and depth (after bandaid), any card, 2x to 4x (the multiplier is on the Game tab); no vendor runtime needed. Both work with either upscaler.'
Add-Choice 'fg_proxy' 'FSR frame generation pacing' @(@('AMD swap chain (no ghosting)', 'on'), @('velo (more frames, some ghosting)', 'off')) 'on' 'How FSR frame generation''s frames are paced: through AMD''s own swap chain (smooth, no ghosting) or by velo (a few frames more, some ghosting at low frame rates). Only while FSR generates the frames.' | Out-Null
Add-Choice 'fsr_fg_version' 'FSR frame generation version' @(@('Auto (newest)', 'default'), @('3.1', '3.1'), @('4.0', '4.0')) 'default' 'Which FSR frame generation runs. Auto takes the newest the card offers. An RX 9000 whose picture goes black with frame generation on: try 3.1.' | Out-Null
Add-RowChoice 'antilag2'
Start-Column 570
$script:y = $top
Add-Heading 'Radeon fixes ("Default" already turns on what the card needs)'
Add-Choice 'heap_first_lane' 'RX 6000 world crash' @(@('Default (on for RX 6000)', 'default'), @('On', 'on'), @('Off', 'off')) 'default' 'RX 6000 (RDNA 2) crashing with "device removed" soon after entering the world: reads texture indices once a wave. Side effect: green water and lights; on RX 7000/9000 only the side effect. Rebuilds all shaders.' | Out-Null
Add-Choice 'heap_nonuniform' 'RX 6000 cutscene crash' @(@('Default (on for RX 6000)', 'default'), @('On', 'on'), @('Off', 'off'), @('Default + indirect light shader', 'default,3e7c51f5a390d0f0')) 'default' 'RX 6000 crashing at the first cutscene or on damage effects. If it still crashes after some minutes, add the indirect light shader. Rebuilds all shaders.' | Out-Null
Add-Choice 'no_live_quads' 'World-entry crash' @(@('Default (3 known shaders)', 'default'), @('Off', 'off'), @('All such shaders (hours)', 'all')) 'default' 'AMD crash 0x887A0006 on entering the world: the pixel shaders named in crash reports are translated in a safer form. All: every such shader, but the AMD driver then builds for hours at the first start.' | Out-Null
Add-Choice 'amd_leave_out' 'RX 9000 mission crashes' @(@('Default (RX 9000)', 'default'), @('Off (draw everything)', 'off'), @('On (also RX 7000)', 'on'), @('Default + second shader', 'default,4cc64e0e379e2541')) 'default' 'RX 9000 crashing in the gun shop, the boat mission and mission cutscenes: leaves out the one effect shader that crashes the driver (a small effect goes missing).' | Out-Null
Add-Choice 'wave_lanes' 'Shader wave width' @(@('Auto (the card''s widest)', 'default'), @('32 (as NVIDIA)', '32'), @('64', '64')) 'default' 'AMD cards run waves of 32 and 64. An RX 9000 whose picture stays black: try 32. Rebuilds all shaders (20 to 30 minutes).' | Out-Null
Add-Choice 'defer_discards' 'Deferred discards (test)' @(@('Off', 'off'), @('On (an hour of building)', 'on')) 'off' 'Another fix for the world-entry crash (upstream pull request 61), only to test; the AMD driver builds for over an hour.' | Out-Null

# ---- Intel ----
$top = New-MakerPage 'intel' 'Intel'
Add-Heading 'XeSS frame generation'
Add-Choice 'xess_fg' 'XeSS frame generation' @(@('Off (DLSS or FSR, as chosen)', 'off'), @('XeSS 2x', '2'), @('XeSS 3x', '3'), @('XeSS 4x', '4')) 'off' 'Intel''s frame generation; runs on any card and is the best choice on Intel Arc. It takes the place of the frame generator chosen on the NVIDIA or AMD tab. Intel''s files are in the package (bin\xess); a package without them downloads them at the first start (77 MB).' | Out-Null
$choices['xess_fg'].Add_SelectedIndexChanged({ Update-TechStatus })
if ($choices.Contains('fg_target')) { $choices['fg_target'].Add_SelectedIndexChanged({ Update-TechStatus }) }
$script:deadY = $script:y
Start-Group
Add-Choice 'intel_mesh_rest' 'Arc mesh-shader hang' @(@('Default', 'default'), @('On', 'on'), @('Draw', 'draw'), @('Off', 'off')) 'default' '' | Out-Null
Set-GroupVisible (Stop-Group) $false
$script:y = $script:deadY
Add-Heading 'Upscaling'
$xl = Add-Label 'XeSS upscaling is not in velo yet. On Intel Arc, FSR (AMD tab) upscales well: it runs on any card.' $script:y 10 525 $true 32
$script:y += $xl.Height + 8
Add-Heading 'Intel CPUs'
$cl = Add-Label 'Intel CPUs with E-cores that stutter: CPU cores = Free on the Performance tab. Processors without the console''s AMD-only instructions have the busiest of them patched once, at their first use.' $script:y 10 525 $true 46
$script:y += $cl.Height + 8

# ================= Diagnostics =================
$script:page = New-Page 'Diagnostics'
Start-Column 0
Add-Heading 'System'
Add-Choice 'system_checks' 'Driver & XMP/EXPO check' @(@('On (warn if outdated or JEDEC)', 'on'), @('Off', 'off')) 'on' 'Warnings only. Windows reports memory speed and cannot confirm which BIOS profile is active.' | Out-Null
$systemNotice = Add-Label '' $script:y 10 530 $true 90
$script:y += $systemNotice.Height + 6
$memoryTimer = New-Object System.Windows.Forms.Timer
$memoryTimer.Interval = 150
function Update-SystemNotice {
    $enabled = (Get-Choice 'system_checks') -ne 'off'
    if ($enabled -and -not $script:memoryChecked) {
        $script:memoryChecked = $true
        $script:memoryRead = Start-MemoryRead
        if ($script:memoryRead) { $memoryTimer.Start() }
    }
    $script:systemAlert = ''
    $systemNotice.Text = ''
    if ($enabled) {
        $health = Get-SystemStatus $systemAdapters $script:systemModules 'on'
        $details = if ($health.Speed) { "RAM at $($health.Speed) MT/s." } elseif ($script:memoryRead) { 'Reading memory speed...' } else { 'RAM speed unavailable.' }
        if ($health.Warnings.Count) {
            $script:systemAlert = $health.Warnings -join ' '
            $systemNotice.ForeColor = $Theme.Warn
            $systemNotice.Text = $script:systemAlert
        } else {
            $systemNotice.ForeColor = $Theme.Muted
            $systemNotice.Text = "$gpu $driver. $details"
        }
    }
    $setupHint.Text = if ($script:systemAlert) { $script:systemAlert } else { $script:setupText }
    $setupHint.ForeColor = if ($script:systemAlert) { $Theme.Warn } else { $Theme.Muted }
    if ($script:wzAt -eq 'home') { Update-WizardStep }
}
$memoryTimer.Add_Tick({
    if (-not $script:memoryRead.Pending.IsCompleted) { return }
    $memoryTimer.Stop()
    $script:systemModules = @(Receive-MemoryRead $script:memoryRead)
    $script:memoryRead = $null
    Update-SystemNotice
})
$form.Add_FormClosed({
    $memoryTimer.Dispose()
    if ($script:memoryRead) { $null = Receive-MemoryRead $script:memoryRead }
})
Add-Heading 'Any card: for crash reports and tests'
Add-Choice 'decoders' 'Zlib data decoder' @(@('Fast (default)', 'fast'), @('As before (to test)', 'old')) 'fast' 'Fast: libdeflate for compressed game data. As before: zlib_rs.' | Out-Null
$script:deadY = $script:y
Start-Group
Add-Choice 'rt_narrow_barriers' 'Ray-tracing barriers' @(@('Narrow', 'on'), @('Wide', 'off')) 'on' '' | Out-Null
Add-Choice 'interp_f16_fix' '16-bit interpolation fix' @(@('On', 'on'), @('Off', 'off')) 'on' '' | Out-Null
Add-Choice 'dynamic_depth_bias' 'Shared shadow pipelines' @(@('On', 'on'), @('Off', 'off')) 'on' '' | Out-Null
Add-Choice 'audio_priority' 'Audio decoder priority' @(@('On', 'on'), @('Off', 'off')) 'on' '' | Out-Null
Add-Choice 'audio_buffer' 'Audio buffer' @(@('Default', 'default'), @('40 ms', '40'), @('80 ms', '80'), @('120 ms', '120')) 'default' '' | Out-Null
Add-Choice 'cpu_qos' 'Processor priority' @(@('High', 'high'), @('System', 'system')) 'high' '' | Out-Null
Add-Choice 'plane_composite' 'Picture and HUD in one draw' @(@('On', 'on'), @('Off', 'off')) 'on' '' | Out-Null
Add-Choice 'guards' 'Stability guards' @(@('On', 'on'), @('Off', 'off')) 'on' '' | Out-Null
Set-GroupVisible (Stop-Group) $false
$script:y = $script:deadY
Add-Choice 'gpu_debug' 'GPU crash data' @(@('Off', 'off'), @('On', 'on')) 'off' 'Records how far the card came, so a "device removed" crash names the shader in logs\play.log. Costs speed: on only to send a crash log (Zip logs).' | Out-Null
Add-Choice 'shader_loop_limit' 'Shader loop limit' @(@('Default (1,048,576)', 'default'), @('4096 (geanpn''s AMD builds)', '4096'), @('16384', '16384'), @('65536', '65536')) 'default' 'How many times a translated shader loop may run before it is cut off. A loop on data the card has not got yet can run billions of times and hang the card (AMD: a device removal; Intel Arc: a freeze of minutes). Lower stops such hangs sooner but may cut a real long loop short (a visual glitch). geanpn''s AMD builds use 4096. A change translates every shader again once.' | Out-Null
Add-Choice 'tiled_shadows' 'Tiled shadow form (A/B)' @(@('Default', 'default'), @('Stripped forms (every card)', 'stripped'), @('Lane pairs', 'pairs'), @('All lane-pair forms', 'all')) 'default' 'Selects the translation form used for tiled shadow compute programs. Try Stripped if you see dark blocks on foliage or surfaces.' | Out-Null
Add-Choice 'shadow_forms' 'Shadow tracer forms (A/B)' @(@('Default', 'default'), @('Alternate set', 'alt')) 'default' 'Selects between the default and optional alternate replacement shadow shader set.' | Out-Null
Add-Choice 'fg_hudless' 'HUD mask for frame generation' @(@('Auto (on, except FSR frame generation)', 'auto'), @('On', 'on'), @('Off', 'off')) 'auto' 'Generated frames are made from the picture without the HUD, so the HUD (the weapon''s reticle, the minimap and the map) does not smear or blur. Auto: on, except under FSR frame generation, where one crash at a cutscene was reported with it (RX 9000).' | Out-Null
$leaveOut = Add-Choice 'leave_out' 'Shaders left out' @(, @('None', 'none')) 'none' 'Shader hashes from a crash log to skip, to test a crash: type them in the box, 16 hex digits each, separated by commas (94e556bd891ddd88,ace111b7a57cb990); None or empty for none. Written in options.ini as leave_out.'
# Typed into, not only chosen from (Get-Choice reads the text when it is no item's).
$leaveOut.DropDownStyle = 'DropDown'
# A value it can't take (a translated launcher before 11 Dec saved "None" in its language): back to None.
if ((Get-Choice 'leave_out') -notmatch '^(none|[0-9a-f]{16}(,[0-9a-f]{16})*)$') { Reset-EditableChoice $leaveOut 'none' }
Add-Choice 'byte_views' 'Byte views' @(@('Default', 'default'), @('Off', 'off')) 'default' 'Off only to test: buffers read as bytes through typed views.' | Out-Null
Add-Choice 'shader_replace' 'Shader overrides' @(@('Auto', 'auto'), @('On', 'on'), @('Off', 'off')) 'auto' 'Hand-fixed shaders in bin\shader-replace. Auto uses them when that folder holds .dxil files; Off translates every shader natively.' | Out-Null
$script:deadY = $script:y
Start-Group
Add-Choice 'mesh_counts' 'Mesh counts' @(@('Default', 'default'), @('Exact', 'exact')) 'default' '' | Out-Null
Add-Choice 'audio_reverb' 'Audio reverb' $onOff 'on' '' | Out-Null
Add-Choice 'audio_gain' 'Audio gain' @(@('Default', 'default'), @('0.5', '0.5'), @('1.5', '1.5'), @('2', '2')) 'default' '' | Out-Null
Set-GroupVisible (Stop-Group) $false
$script:y = $script:deadY

# Ray Reconstruction (and FSR Ray Regeneration) in place of the game's own ray-tracing denoisers needs to
# know which texture each of the game's denoise passes reads and writes (docs\rt-denoisers.md): one
# recording of those passes by the diagnostics build shows it. Started from here, zipped from here.
# (10 Dec: the passes the game has really dispatched, from cache\pipelines\dispatched-pipelines.txt, added: its
# reflections never use SVGF or CombinedReflections but RaytraceVBuffer, TemporalResolve1/2 and VarianceFilterAlpha.)
$denoiserPasses = 'df5831eb7400953d,53f242cb822600f4,efb3e6d88a347c60,ca51795af843817e,3e55d5ea47dbcfb1,c256ba4a5ae07ebe,58eaf4a171102e0a,e57ca0144ecd8f70,b8b848e6fed7f700,6fad2980c2774c90,2d16a9b30ad8b6bb,dce085c07b9414b6,04e36794ef6fdf63,a7ea75e2653e54d1,1963cfb471a3cf19,0ea6fac38d096770,b1eb5db361c10621,c07823591d4c66c0,488b12f581b37bfc,773e5dd5d74eba77,b92705a8d54e0bdc,349b369241a4a2c0,d101b70715dbf2ce,ff6fdf23ce0b9048,63381c3250b287fa,12b0005a30bc18a9,b53dd5baea7ac7da,4e816e1ef600ddcf,07c93bfb77fecebb,002e93a6cc2aa355,be59cd593738e557,6d7fe7745ab9c6d8,41d9434155880e8a,36f04a4ed0ad1d9b,34992f2b65a789a5,6547aeeef562cc81,71883e40620a567a,9a33a94e28209a2f,1069ceb574bc92ca,81c535cf85fd9fd5,4031c6c05fa7ec48,441c0b3940ddfa2d,5964b734c70b91eb,ac0a990d1e4100f9,16a299aaa23d8bfb,2f0101814913d7df,03546d9c50d82518,559fb027c6d5b1db,2c3592e9bbad543f,a41f0b553a07e79d,ffd9788ba9fec033,22f3f0f74693bff9,693d1d787d4a22eb,221925bf9ed4e06e,7ec122fc9eedf367,a1b20bc47e3c9597,e8c962358d862e3f,afeea48bbb9913ad,17829ac71aab4e8d,0873f80dd84a3c5c,24da8a76ee9d2bda,9ac4b1d124bf5473,f22a76fcb967ee59,51b2cf55e244b3f5,34fb51b8a0312e82,cad2edef5ecea3ba'
# The ray-tracing options the recording sets High for its run (put back after: Restore-RecordSettings).
$recordRtKeys = @('rt_directional_shadows', 'rt_local_shadows', 'rt_dynamic_shadows', 'rt_lod_light_shadows', 'reflection_quality', 'mirror_quality')
function Restore-RecordSettings {
    $restore = Join-Path $Root 'data\record-restore.txt'
    if (-not (Test-Path -LiteralPath $restore)) { return }
    if (Get-Process velo, velo-znver5, velo-diag -ErrorAction SilentlyContinue) { return }
    foreach ($l in Get-Content -LiteralPath $restore) {
        if ($l -cmatch '^([A-Za-z_]+)=(.*)$' -and $gameChoices.Contains($Matches[1])) { Set-GameChoice $Matches[1] $(if ($Matches[2]) { $Matches[2] } else { 'default' }) }
    }
    [void](Save-Choices)
    Remove-Item -LiteralPath $restore -ErrorAction SilentlyContinue
}
$script:y += 8
Add-Heading 'Ray Reconstruction: record the game''s denoisers'
$recNote = Add-Label 'For Ray Reconstruction to replace the game''s own ray-tracing denoisers, velo needs one recording of them. Record starts the diagnostics build with the recorder on those passes. In the game, stand where ray-traced reflections and shadows show (a wet road, glass, water), press F8, wait two seconds, press F8 again, then quit. Zip the recording puts it and the log in one zip on the Desktop to send.' $script:y 10 525 $true 46
$script:y += $recNote.Height + 6
$bRecord = New-Object System.Windows.Forms.Button
$bRecord.Text = 'Record the denoisers...'
$bRecord.Location = New-Object System.Drawing.Point(10, $script:y)
$bRecord.Size = New-Object System.Drawing.Size(255, 28)
$script:page.Controls.Add($bRecord)
$bZipRecord = New-Object System.Windows.Forms.Button
$bZipRecord.Text = 'Zip the recording'
$bZipRecord.Location = New-Object System.Drawing.Point(275, $script:y)
$bZipRecord.Size = New-Object System.Drawing.Size(255, 28)
$script:page.Controls.Add($bZipRecord)
$script:y += 36
$bRecord.Add_Click({
    $dir = Get-GameDir
    if (-not ($dir -and (Test-GameDir $dir))) { [void][System.Windows.Forms.MessageBox]::Show('Choose the game''s folder on the Setup tab first.', 'Record the denoisers'); return }
    if (-not (Test-Path -LiteralPath (Join-Path $Bin 'velo-diag.exe'))) { [void][System.Windows.Forms.MessageBox]::Show('This package has no diagnostics build (bin\velo-diag.exe).', 'Record the denoisers'); return }
    $answer = [System.Windows.Forms.MessageBox]::Show("The diagnostics build starts: a little slower than the normal one, and the recording takes up to 6 GB in data\.`r`n`r`nRay-traced shadows and reflections are set High for this recording (your values come back the next time the launcher opens). In the game, stand where ray-traced reflections and shadows show (a wet road, glass, water). Press F8, wait two seconds, press F8 again. Then quit the game and press Zip the recording.`r`n`r`nStart it now?", 'Record the denoisers', 'YesNo')
    if ($answer -ne 'Yes') { return }
    # The ray-traced passes run only with their options above the game's own: for this recording they are
    # set High (the values before kept in data\record-restore.txt, put back the next time the launcher opens
    # with the game closed), and velo's holds on them lifted for the run (the first recording, with them at
    # the game's own, caught no ray-traced pass, 10 Dec).
    $restore = Join-Path $Root 'data\record-restore.txt'
    if (-not (Test-Path -LiteralPath $restore)) {
        $lines = foreach ($k in $recordRtKeys) { if ($gameChoices.Contains($k)) { "$k=$(Get-GameValue $k)" } }
        Set-Content -LiteralPath $restore -Value $lines -Encoding ascii
    }
    # Each at its highest: Ultra where the option has it (the denoise chain differs by tier: Ultra runs
    # SpatialFilter, TemporalResolve1/2 and Transmission, High TemporalResolveOpaque/Alpha and
    # VarianceFilterAlpha), else High, else on; never a value the option does not list (10 Dec).
    foreach ($k in $recordRtKeys) {
        if (-not $gameChoices.Contains($k)) { continue }
        $vals = @($gameChoices[$k].Tag | ForEach-Object { [string]$_[1] })
        $best = @('ultra', 'high', 'on') | Where-Object { $_ -in $vals } | Select-Object -First 1
        if ($best) { Set-GameChoice $k $best }
    }
    $saveTimer.Stop(); [void](Save-Choices)
    # Ray tracing's holds only (soft shadows are not ray traced: their hold stays, 10 Dec 23:37).
    $env:VELO_RT_LOCAL_SHADOWS_ABOVE_RETAIL = '1'
    $env:VELO_RECORD = $denoiserPasses
    $env:VELO_RECORD_TOGGLE_GB = '12'
    # 256 texture copies a frame, not 64: with the reflection passes watched too, 64 ran out before the chain's
    # end (10 Dec 22:33: TemporalResolveOpaque and VarianceFilterAlpha got none). Fewer frames fit the 12 GB, each whole.
    $env:VELO_RECORD_COPIES = '256'
    # A frame of these passes copies about 300 MB: the 1 GB pool kept only the first frames' textures (10 Dec).
    $env:VELO_RECORD_POOL_MB = '4096'; $env:VELO_RECORD_BACKLOG_MB = '4096'
    # The ray-traced sun shadows run above Low for this recording only (velo holds them at Low), so their
    # trace and denoise passes are recorded when F10 sets them higher.
    $env:VELO_RT_SUN_ABOVE_LOW = '1'
    try {
        $cmd = if ((Get-Choice '_console') -eq 's') { 'series-s.cmd' } else { 'series-x.cmd' }
        Start-Process -FilePath (Join-Path $Root $cmd) -ArgumentList '-Build', 'diag' -WorkingDirectory $Root
    } finally {
        Remove-Item env:VELO_RECORD, env:VELO_RECORD_COPIES, env:VELO_RECORD_TOGGLE_GB, env:VELO_RECORD_POOL_MB, env:VELO_RECORD_BACKLOG_MB, env:VELO_RT_SUN_ABOVE_LOW, env:VELO_RT_LOCAL_SHADOWS_ABOVE_RETAIL, env:VELO_SOFT_SHADOWS_ABOVE_LOW -ErrorAction SilentlyContinue
    }
})
$bZipRecord.Add_Click({
    $rec = Get-ChildItem -LiteralPath (Join-Path $Root 'data') -Directory -Filter 'record-toggle-*' -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if (-not $rec) { [void][System.Windows.Forms.MessageBox]::Show('No recording yet (data\record-toggle-...): press Record the denoisers first, and F8 twice in the game.', 'Zip the recording'); return }
    $zip = Join-Path ([Environment]::GetFolderPath('Desktop')) "velo-denoiser-recording-$(Get-Date -Format 'yyyyMMdd-HHmm').zip"
    $form.Cursor = [System.Windows.Forms.Cursors]::WaitCursor
    try {
        # (.NET's zip, not Compress-Archive: a recording's chunks can pass the 2 GB a file Compress-Archive takes.)
        Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
        if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }
        [IO.Compression.ZipFile]::CreateFromDirectory($rec.FullName, $zip, [IO.Compression.CompressionLevel]::Fastest, $true)
        $archive = [IO.Compression.ZipFile]::Open($zip, [IO.Compression.ZipArchiveMode]::Update)
        try {
            foreach ($log in 'play.log', 'diag.log') {
                $l = Join-Path $Root "logs\$log"
                if (Test-Path -LiteralPath $l) { [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $l, "logs/$log") }
            }
        } finally { $archive.Dispose() }
        Start-Process explorer.exe "/select,`"$zip`""
    } catch {
        [void][System.Windows.Forms.MessageBox]::Show("Not zipped: $($_.Exception.Message)", 'Zip the recording')
    } finally { $form.Cursor = [System.Windows.Forms.Cursors]::Default }
})

Start-Column 570
Add-Heading 'Environment variables (advanced)'
$envHelp = Add-Label 'One per line, NAME = value, set for the game at each start after every option above (so one here wins). An empty value takes a variable away. # starts a comment. Saved to env.ini beside options.ini. For tests and switches from a changelog or a crash report; take a line out to undo it.' $script:y 580 540 $true 64
# Below all of the explanation, however many lines it wraps to (it covered the box's first lines).
$script:y += [Math]::Max(68, $envHelp.Height + 6)
$envBox = New-Object System.Windows.Forms.TextBox
$envBox.Multiline = $true
$envBox.AcceptsReturn = $true
$envBox.AcceptsTab = $false
$envBox.ScrollBars = 'Both'
$envBox.WordWrap = $false
$envBox.Font = New-Object System.Drawing.Font('Consolas', 11)
$envBox.BorderStyle = 'FixedSingle'
$envBox.BackColor = [System.Drawing.Color]::FromArgb(12, 13, 16)
$envBox.ForeColor = [System.Drawing.Color]::FromArgb(240, 242, 246)
$envBox.Location = New-Object System.Drawing.Point(580, $script:y)
$envBox.Size = New-Object System.Drawing.Size(540, 300)
if (Test-Path -LiteralPath $envFile) { $envBox.Text = [IO.File]::ReadAllText($envFile) }
else { $envBox.Text = "# Examples (take the # away to use one):`r`n# VELO_SEND_AS_PREPARED = 1`r`n# VELO_WEATHER = off`r`n" }
$script:page.Controls.Add($envBox)
# In front of every label of the page, so nothing paints over what is typed.
$envBox.BringToFront()
$envNote = Add-Label '' ($script:y + 306) 580 540 $true 36
function Get-EnvLines {
    # The lines of the box as @(name, value), checked; throws on one that is not NAME = value.
    $out = @()
    $n = 0
    foreach ($line in ($envBox.Text -split "`r?`n")) {
        $n++
        $t = ($line -split '#', 2)[0].Trim()
        if (-not $t) { continue }
        if ($t -cnotmatch '^([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)$') { throw "line ${n}: not NAME = value: $t" }
        $out += , @($Matches[1], $Matches[2].Trim())
    }
    , $out
}
function Save-Env {
    # The box is saved as typed, a line being written included: a line that is not NAME = value yet is
    # said under the box and passed over at the start (launch.ps1), and stops nothing else being saved.
    if ($envBox.Text.Trim()) { [IO.File]::WriteAllText($envFile, $envBox.Text.TrimEnd() + "`r`n") }
    elseif (Test-Path -LiteralPath $envFile) { Remove-Item -LiteralPath $envFile }
    try {
        $lines = Get-EnvLines
        $envNote.ForeColor = $Theme.Muted
        $envNote.Text = if ($lines.Count) { "Set at the next start: $(($lines | ForEach-Object { $_[0] }) -join ', ')" } else { '' }
    } catch {
        $envNote.ForeColor = $Theme.Warn
        $envNote.Text = "$($_.Exception.Message) (passed over at the start until it reads NAME = value)"
    }
}
try { $null = Get-EnvLines; $envNote.Text = '' } catch { $envNote.Text = $_.Exception.Message }

# ================= Controls =================
# ---- The DualSense's options, as rows that can stand on more than one page (the wizard's DualSense step and the
# Controls tab): how the pad is connected now (haptics need USB), and a list for each of the launcher's own
# options (the Input tab's rows: one setting, every place showing it follows it).
$dsLabels = [ordered]@{
    ds_haptics = @('Haptics', 'The PS5 build''s haptic sounds and the game''s rumble on the pad''s actuators (USB or Bluetooth).')
    ds_haptics_gain = @('Haptics strength', 'How strongly the haptics are felt (gain in dB; +8 dB is the default).')
    ds_triggers = @('Adaptive triggers', 'The PS5 build''s trigger effects: resistance, the throttle notch, weapon triggers.')
    ds_trigger_strength = @('Trigger strength', 'How strongly the trigger effects are felt; Off releases them.')
    ds_trigger_rumble = @('Trigger rumble', 'The game''s trigger rumble as a vibration, or as a rigid wall.')
    ds_lightbar = @('Light bar', 'The light bar''s colour: as the game sets it, off, or one colour.')
}
$script:dsRowSets = [System.Collections.Generic.List[object]]::new()
# How a PlayStation pad is connected now: USB (with the sound device its haptics play on), Bluetooth, or none.
function Get-DualSenseLink {
    $pnp = @(Get-CimInstance Win32_PnPEntity -ErrorAction SilentlyContinue | Where-Object { $_.Status -eq 'OK' -and ($_.DeviceID -match 'VID_054C|VID&0002054C' -or $_.Name -match 'DualSense|DUALSHOCK') })
    $sound = @(Get-CimInstance Win32_SoundDevice -ErrorAction SilentlyContinue | Where-Object { $_.Name -match 'DualSense|Wireless Controller' })
    $usb = @($pnp | Where-Object { $_.DeviceID -match '^USB\\|^HID\\VID_054C' }).Count -gt 0
    $bt = @($pnp | Where-Object { $_.DeviceID -match '^BTHENUM|^BTHLEDEVICE|^HID\\\{00001124' }).Count -gt 0
    [pscustomobject]@{ Usb = $usb; Bluetooth = $bt; Sound = $sound.Count -gt 0; Edge = @($pnp | Where-Object { $_.DeviceID -match 'PID_0DF2' }).Count -gt 0 }
}
# The rows on $parent at ($x, $y), in $cols columns: the connection line and its Check again, then the lists.
function New-DualSenseRows($parent, [int]$x, [int]$y, [int]$cols) {
    $state = New-Object System.Windows.Forms.Label
    $state.Location = New-Object System.Drawing.Point(($x + 2), $y); $state.Size = New-Object System.Drawing.Size(860, 40)
    $state.ForeColor = $Theme.Muted
    $parent.Controls.Add($state)
    $check = New-Object System.Windows.Forms.Button
    $check.Text = 'Check again'; $check.Location = New-Object System.Drawing.Point(($x + 870), $y); $check.Size = New-Object System.Drawing.Size(180, 28)
    $check.FlatStyle = 'Flat'; $check.BackColor = $Theme.Field; $check.ForeColor = $Theme.Text; $check.FlatAppearance.BorderColor = $Theme.Border
    $check.Add_Click({ Update-DualSenseRows })
    $parent.Controls.Add($check)
    $rows = [ordered]@{}
    $n = 0
    $colW = if ($cols -gt 1) { 540 } else { 1060 }
    $comboW = if ($cols -gt 1) { 330 } else { 560 }
    foreach ($k in $dsLabels.Keys) {
        $cx = $x + ($n % $cols) * $colW; $cy = $y + 50 + [int][Math]::Floor($n / $cols) * 38
        $l = New-Object System.Windows.Forms.Label
        $l.Text = $dsLabels[$k][0]; $l.Location = New-Object System.Drawing.Point(($cx + 2), ($cy + 4)); $l.Size = New-Object System.Drawing.Size(180, 24); $l.ForeColor = $Theme.Text
        $parent.Controls.Add($l)
        $cb = New-Object System.Windows.Forms.ComboBox
        $cb.DropDownStyle = 'DropDownList'
        $cb.Location = New-Object System.Drawing.Point(($cx + 190), $cy); $cb.Size = New-Object System.Drawing.Size($comboW, 26)
        $cb.FlatStyle = 'Flat'; $cb.BackColor = $Theme.Field; $cb.ForeColor = $Theme.Text
        foreach ($i in $choices[$k].Tag) { [void]$cb.Items.Add($i[0]) }
        $cb.Tag = $k
        if (New-NumberSlider $parent $k ($cx + 190 + [int]($comboW / 2) + 4) $cy ([int]($comboW / 2) - 4)) { $cb.Width = [int]($comboW / 2) }
        $cb.Add_SelectedIndexChanged({ if (-not $script:dsSyncing -and $this.SelectedIndex -ge 0) { Set-ChoiceValue $this.Tag $choices[$this.Tag].Tag[$this.SelectedIndex][1]; Update-DualSenseRows -NoCheck } })
        $tips.SetToolTip($cb, $dsLabels[$k][1]); $tips.SetToolTip($l, $dsLabels[$k][1])
        # (Add-FocusMark comes later in the script: the Controls tab's rows get it there, the wizard's here.)
        if (Get-Command Add-FocusMark -ErrorAction SilentlyContinue) { Add-FocusMark $cb }
        $parent.Controls.Add($cb)
        $rows[$k] = $cb
        $n++
    }
    $set = [pscustomobject]@{ State = $state; Rows = $rows }
    $script:dsRowSets.Add($set)
    $set
}
# Every set of rows as the options are now, and (unless -NoCheck) the connection line checked again.
function Update-DualSenseRows([switch]$NoCheck) {
    $script:dsSyncing = $true
    try {
        foreach ($set in $script:dsRowSets) {
            foreach ($k in $set.Rows.Keys) {
                $v = Get-Choice $k
                $cb = $set.Rows[$k]
                # (A value no list has, set by hand in options.ini, is added to this list as it is on the Input tab.)
                while ($cb.Items.Count -lt $choices[$k].Tag.Count) { [void]$cb.Items.Add($choices[$k].Tag[$cb.Items.Count][0]) }
                $at = -1; for ($i = 0; $i -lt $choices[$k].Tag.Count; $i++) { if ($choices[$k].Tag[$i][1] -eq $v) { $at = $i } }
                # (A slider's Custom entry is replaced in place: its text here too.)
                if ($at -ge 0 -and [string]$cb.Items[$at] -ne [string]$choices[$k].Tag[$at][0]) { $cb.Items[$at] = $choices[$k].Tag[$at][0] }
                $cb.SelectedIndex = [Math]::Max(0, $at)
            }
        }
    } finally { $script:dsSyncing = $false }
    if ($NoCheck) { return }
    try { $s = Get-DualSenseLink } catch { $s = $null }
    $text, $colour = if (-not $s) { 'The connection could not be checked here (the haptics still start by themselves in the game).', $Theme.Muted }
        elseif ($s.Sound) { "Found on USB$(if ($s.Edge) { ' (DualSense Edge)' }): haptics, adaptive triggers, rumble and light bar all work.", $Theme.Good }
        elseif ($s.Bluetooth) { 'Found on Bluetooth: adaptive triggers, rumble and light bar work. For full USB audio haptics, connect it with a USB cable.', $Theme.Warn }
        elseif ($s.Usb) { 'Found on USB, but Windows shows no sound device for it, which the haptics play on: unplug it, plug it in again, then Check again.', $Theme.Warn }
        else { 'No PlayStation controller found. Connect it (USB for full haptics), then Check again. These options are kept either way.', $Theme.Muted }
    foreach ($set in $script:dsRowSets) { $set.State.Text = $text; $set.State.ForeColor = $colour }
}

$script:page = New-Page 'Controls'
$keysPage = $script:page
# What each pad control does by control scheme: on foot, and in a vehicle.
$actions = @{
    default = @{
        LT = @('Aim', 'Brake / reverse'); RT = @('Shoot', 'Accelerate'); LB = @('Holster (hold: weapon wheel)', 'Aim from the car')
        RB = @('Cover', 'Shoot from the car'); A = @('Jump / climb', 'Handbrake'); B = @('Crouch (hold: rest)', 'Headlights')
        X = @('Melee', 'Plane: yaw left'); Y = @('Interact / enter', 'Exit vehicle'); LS = @('Run (twice: sprint)', 'Horn / nitrous')
        RS = @('Look behind', 'Look behind'); View = @('Map', 'Map'); Menu = @('Pause', 'Pause')
        DpadUp = @('Phone', 'Phone'); DpadDown = @('Objective / minimap', 'Objective / minimap'); DpadLeft = @('Radio', 'Left indicator')
        DpadRight = @('Detonate (hold: partner)', 'Right indicator'); StickMouse = @('Stick gestures', 'Hot-wire / hijack: circle the mouse'); Move = @('Move', 'Steer'); Look = @('Camera', 'Camera'); Sprint = @('Run, sprint (LS)', '-')
    }
}
# The right stick's movement is the mouse, through the game's own look (1:1, on foot, aiming and in
# vehicles): the Look rows are only for keys as well (a plane's pitch and roll with Vehicle keys on).
$actions.default.Look = @('Camera: the mouse (1:1); keys too', 'Camera: the mouse; hijack, plane pitch/roll: these keys')
$actions.classic = @{}
foreach ($k in $actions.default.Keys) { $actions.classic[$k] = $actions.default[$k] }
$actions.classic.A = @('Run / sprint', 'Handbrake'); $actions.classic.X = @('Jump / climb', 'Plane: yaw left')
$actions.classic.B = @('Melee', 'Headlights'); $actions.classic.LS = @('Crouch', 'Horn / nitrous'); $actions.classic.Sprint = @('-', '-')

# Each row: its key in bindings.ini, its name here, its action in $actions, and (action rows) the action
# names it writes. Pad rows bind keys to a controller button: the game then reads those keys natively
# for every action of that button (native keyboard and mouse: no pretend controller). Action rows bind
# keys to the game's actions by name (only those actions): "none:" first takes the button's keys off the
# action (W drives without shooting), "axis:" is a stick axis (its keys: plus, then minus), "@X": a
# mapping the game lacks, made in action X's context.
$rows = @(
    @('MoveUp', 'Left stick up', 'Move'), @('MoveDown', 'Left stick down', 'Move'), @('MoveLeft', 'Left stick left', 'Move'), @('MoveRight', 'Left stick right', 'Move'),
    # The right stick is the mouse; keys here too, as its four directions (hijacking a car, a plane's
    # pitch and roll), and the game's prompts for the right stick then show these keys.
    @('LookUp', 'Right stick up', 'Look'), @('LookDown', 'Right stick down', 'Look'), @('LookLeft', 'Right stick left', 'Look'), @('LookRight', 'Right stick right', 'Look'),
    @('RT', 'RT', 'RT'), @('LT', 'LT', 'LT'), @('RB', 'RB', 'RB'), @('LB', 'LB', 'LB'),
    @('A', 'A', 'A'), @('B', 'B', 'B'), @('X', 'X', 'X'), @('Y', 'Y', 'Y'),
    @('LS', 'Left stick click', 'LS'), @('RS', 'Right stick click', 'RS'),
    @('View', 'View', 'View'), @('Menu', 'Menu', 'Menu'),
    @('DpadUp', 'D-pad up', 'DpadUp'), @('DpadDown', 'D-pad down', 'DpadDown'), @('DpadLeft', 'D-pad left', 'DpadLeft'), @('DpadRight', 'D-pad right', 'DpadRight'),
    @('INPUT_RELOAD', 'Reload', 'act', @('INPUT_RELOAD'), 'On foot'),
    @('INPUT_SWITCH_SHOULDER', 'Switch shoulder', 'act', @('INPUT_SWITCH_SHOULDER'), 'Aiming'),
    @('INPUT_QUICK_THROW_AIM', 'Quick throw', 'act', @('INPUT_QUICK_THROW_AIM'), 'Aiming'),
    @('INPUT_DETONATE', 'Detonate', 'act', @('INPUT_DETONATE'), 'On foot'),
    @('INPUT_NEXT_CAMERA', 'Camera view', 'act', @('INPUT_NEXT_CAMERA', 'INPUT_SWITCH_CAMERA'), 'Everywhere'),
    @('INPUT_SELECT_NEXT_WEAPON', 'Next weapon', 'act', @('INPUT_SELECT_NEXT_WEAPON@INPUT_JUMP', 'INPUT_HUD_QUICK_SELECT_NEXT_ITEM'), 'On foot, weapon wheel'),
    @('INPUT_SELECT_PREV_WEAPON', 'Previous weapon', 'act', @('INPUT_SELECT_PREV_WEAPON@INPUT_JUMP', 'INPUT_HUD_QUICK_SELECT_PREV_ITEM'), 'On foot, weapon wheel'),
    @('INPUT_SNIPER_ZOOM_IN_SECONDARY', 'Scope zoom in', 'act', @('INPUT_SNIPER_ZOOM_IN_SECONDARY', 'INPUT_SNIPER_ZOOM_IN_ONLY'), 'Scope, binoculars'),
    @('INPUT_SNIPER_ZOOM_OUT_SECONDARY', 'Scope zoom out', 'act', @('INPUT_SNIPER_ZOOM_OUT_SECONDARY', 'INPUT_SNIPER_ZOOM_OUT_ONLY'), 'Scope, binoculars'),
    @('INPUT_DIVE', 'Dive', 'act', @('none:INPUT_DIVE'), 'Swimming'),
    @('INPUT_PARACHUTE_BRAKE_LEFT', 'Parachute brake left', 'act', @('none:INPUT_PARACHUTE_BRAKE_LEFT'), 'Parachute'),
    @('INPUT_PARACHUTE_BRAKE_RIGHT', 'Parachute brake right', 'act', @('none:INPUT_PARACHUTE_BRAKE_RIGHT'), 'Parachute'),
    @('INPUT_PARACHUTE_DETACH', 'Parachute detach', 'act', @('none:INPUT_PARACHUTE_DETACH'), 'Parachute'),
    @('INPUT_VEH_ACCELERATE', 'Accelerate', 'act', @('none:INPUT_VEH_ACCELERATE', 'none:INPUT_VEH_CAR_ACCELERATE', 'none:INPUT_VEH_BOAT_ACCELERATE', 'none:INPUT_VEH_OAR_DRIVEN_BOAT_ACCELERATE', 'none:INPUT_VEH_UNDOCK_FROM_ACCELERATE'), 'Cars, boats'),
    @('INPUT_VEH_BRAKE', 'Brake / reverse', 'act', @('none:INPUT_VEH_BRAKE', 'none:INPUT_VEH_CAR_BRAKE', 'none:INPUT_VEH_BOAT_BRAKE', 'none:INPUT_VEH_UNDOCK_FROM_REVERSE'), 'Cars, boats'),
    @('INPUT_VEH_HANDBRAKE', 'Handbrake', 'act', @('INPUT_VEH_HANDBRAKE'), 'Cars'),
    @('INPUT_VEH_ATTACK', 'Shoot from a vehicle', 'act', @('none:INPUT_VEH_ATTACK', 'none:INPUT_VEH_CAR_ATTACK', 'none:INPUT_VEH_FLY_ATTACK', 'none:INPUT_VEH_PLANE_ATTACK'), 'Vehicles'),
    @('INPUT_VEH_AIM', 'Aim from a vehicle', 'act', @('INPUT_VEH_AIM', 'none:INPUT_VEH_CAR_AIM', 'none:INPUT_VEH_BOAT_AIM', 'INPUT_VEH_PLANE_AIM'), 'Vehicles'),
    @('INPUT_VEH_HEADLIGHT_NEXT', 'Headlights', 'act', @('INPUT_VEH_HEADLIGHT_NEXT'), 'Cars'),
    @('INPUT_VEH_PREV_RADIO', 'Radio: previous station', 'act', @('INPUT_VEH_PREV_RADIO'), 'Vehicles'),
    @('INPUT_VEH_NEXT_RADIO', 'Radio: next station', 'act', @('INPUT_VEH_NEXT_RADIO'), 'Vehicles'),
    @('INPUT_VEH_FLY_THROTTLE_UP', 'Throttle up', 'act', @('none:INPUT_VEH_FLY_THROTTLE_UP', 'none:INPUT_VEH_PLANE_THROTTLE_UP'), 'Aircraft'),
    @('INPUT_VEH_FLY_THROTTLE_DOWN', 'Throttle down', 'act', @('none:INPUT_VEH_FLY_THROTTLE_DOWN', 'none:INPUT_VEH_PLANE_THROTTLE_DOWN'), 'Aircraft'),
    @('INPUT_VEH_FLY_YAW_LEFT', 'Yaw left', 'act', @('none:INPUT_VEH_FLY_YAW_LEFT', 'none:INPUT_VEH_PLANE_YAW_LEFT'), 'Aircraft'),
    @('INPUT_VEH_FLY_YAW_RIGHT', 'Yaw right', 'act', @('none:INPUT_VEH_FLY_YAW_RIGHT', 'none:INPUT_VEH_PLANE_YAW_RIGHT'), 'Aircraft'),
    @('Axis INPUT_VEH_FLY_PITCH_UD', 'Pitch (two keys)', 'act', @('axis:INPUT_VEH_FLY_PITCH_UD', 'axis:INPUT_VEH_FLY_PITCH_UP_ONLY', 'axis:INPUT_VEH_FLY_PITCH_DOWN_ONLY', 'axis:INPUT_VEH_PLANE_PITCH_UD', 'axis:INPUT_VEH_PLANE_PITCH_UP_ONLY', 'axis:INPUT_VEH_PLANE_PITCH_DOWN_ONLY'), 'Aircraft'),
    @('Axis INPUT_VEH_FLY_ROLL_LR', 'Roll (two keys)', 'act', @('axis:INPUT_VEH_FLY_ROLL_LR', 'axis:INPUT_VEH_FLY_ROLL_LEFT_ONLY', 'axis:INPUT_VEH_FLY_ROLL_RIGHT_ONLY', 'axis:INPUT_VEH_PLANE_ROLL_LR', 'axis:INPUT_VEH_PLANE_ROLL_LEFT_ONLY', 'axis:INPUT_VEH_PLANE_ROLL_RIGHT_ONLY'), 'Aircraft'),
    @('INPUT_VEH_PUSHBIKE_PEDAL', 'Pedal', 'act', @('INPUT_VEH_PUSHBIKE_PEDAL@INPUT_VEH_PUSHBIKE_FRONT_BRAKE', 'none:INPUT_VEH_PUSHBIKE_PEDAL_ALT'), 'Bicycle'),
    @('INPUT_VEH_PUSHBIKE_FRONT_BRAKE', 'Brake', 'act', @('none:INPUT_VEH_PUSHBIKE_FRONT_BRAKE'), 'Bicycle'),
    @('INPUT_VEH_PUSHBIKE_SPRINT', 'Sprint', 'act', @('INPUT_VEH_PUSHBIKE_SPRINT@INPUT_VEH_PUSHBIKE_FRONT_BRAKE', 'none:INPUT_VEH_PUSHBIKE_SPRINT_ALT'), 'Bicycle'),
    @('INPUT_VEH_PUSHBIKE_JUMP', 'Bunny hop', 'act', @('none:INPUT_VEH_PUSHBIKE_JUMP'), 'Bicycle'),
    @('INPUT_VEH_PUSHBIKE_BELL', 'Bell', 'act', @('none:INPUT_VEH_PUSHBIKE_BELL'), 'Bicycle'),
    @('INPUT_FRONTEND_ACCEPT', 'Select', 'act', @('INPUT_FRONTEND_ACCEPT', 'INPUT_CURSOR_ACCEPT'), 'Menus'),
    @('INPUT_FRONTEND_CANCEL', 'Back', 'act', @('INPUT_FRONTEND_CANCEL', 'INPUT_CURSOR_CANCEL', 'INPUT_MAP_MENU_CANCEL'), 'Menus, map'),
    @('INPUT_FRONTEND_UP', 'Scroll up', 'act', @('INPUT_FRONTEND_UP'), 'Menus'),
    @('INPUT_FRONTEND_DOWN', 'Scroll down', 'act', @('INPUT_FRONTEND_DOWN'), 'Menus')
)
# The lines each action row writes: (key in bindings.ini, takes the button's keys off, its context).
function Get-RowLines($r) {
    $list = [System.Collections.Generic.List[object]]::new()
    foreach ($spec in $r[3]) {
        $none = $spec.StartsWith('none:'); $axis = $spec.StartsWith('axis:')
        $name = $spec -replace '^(none|axis):', ''
        $anchor = ''
        if ($name -match '^([^@]+)@(.+)$') { $name = $Matches[1]; $anchor = $Matches[2] }
        $list.Add(@($(if ($axis) { "Axis $name" } else { $name }), $none, $anchor))
    }
    return , $list
}
$rowNames = @($rows | ForEach-Object { $_[0] })
# Every key a row writes (pad rows and every action of the action rows), and the settings lines: the
# rest of bindings.ini is kept as it is (the Advanced box).
$settingNames = @('Sensitivity', 'AimSensitivity', 'InvertY', 'NativeAim', 'MenuMouse', 'VehicleKeys', 'StickMouse', 'StickMouseBoth', 'SprintMode', 'Sprint', 'INPUT_MAP_MENU_ACCEPT')
$knownKeys = @{}
foreach ($r in $rows) {
    $knownKeys[$r[0]] = $true
    if ($r[2] -eq 'act') { $ls = Get-RowLines $r; foreach ($l in $ls) { $knownKeys[$l[0]] = $true } }
}
foreach ($n in $settingNames) { $knownKeys[$n] = $true }
# A bindings.ini value as the Keys column shows it: without "none" in front or "@ action" behind.
function Get-PlainKeys([string]$v) {
    $v = ($v -replace '@.*$', '').Trim()
    (@($v -split ',' | ForEach-Object { $_.Trim() } | Where-Object { $_ -and $_ -ne 'none' }) -join ', ')
}
function Read-Bindings([string]$file) {
    $b = @{ _scheme = 'default'; _extra = [System.Collections.Generic.List[string]]::new() }
    if (-not (Test-Path -LiteralPath $file)) { return $b }
    foreach ($line in Get-Content -LiteralPath $file) {
        if ($line -match '^\s*#\s*Scheme\s*=\s*(\w+)') { $b._scheme = $Matches[1].ToLowerInvariant(); continue }
        $t = ($line -split '#', 2)[0].Trim()
        if (-not $t -or $t -notmatch '=') { continue }
        $k, $v = $t -split '=', 2
        $k = ($k.Trim() -replace '\s+', ' '); $v = $v.Trim()
        if (-not $knownKeys.ContainsKey($k)) { $b._extra.Add($t); continue }
        # (A control on several lines keeps all their keys; the hashtable ignores case, as bindings.ini does.)
        if ($b.ContainsKey($k) -and $k -in $rowNames) { $b[$k] = $b[$k] + ', ' + $v } else { $b[$k] = $v }
    }
    $b
}

Add-Label 'Your keys (bindings.ini). Choose a row and press Record, then the key or mouse button (again to add one), or type it: Q, F5, Num4, Space, Shift, Mouse1-5.' 6 10 1120 $true | Out-Null
# (11 Dec, the user's: the keys are relative to the game's Default scheme, and the pad's helpers fight the mouse.)
$ctlWarn = Add-Label 'Keys follow the game''s Default control scheme. Turn aim assist, camera shake and the like off in the game''s own Controller settings: they are made for a pad and fight the mouse.' 25 10 1120
$ctlWarn.ForeColor = $Theme.Warn
Add-Label 'In-game control scheme' 49 10 150 | Out-Null
$cScheme = New-Object System.Windows.Forms.ComboBox
$cScheme.DropDownStyle = 'DropDownList'
$cScheme.Location = New-Object System.Drawing.Point(160, 46)
$cScheme.Size = New-Object System.Drawing.Size(220, 24)
[void]$cScheme.Items.Add('Default'); [void]$cScheme.Items.Add('Classic')
$keysPage.Controls.Add($cScheme)
$bPreset = New-Object System.Windows.Forms.Button
$bPreset.Text = 'Launcher default keys'
$bPreset.Location = New-Object System.Drawing.Point(388, 45)
$bPreset.Size = New-Object System.Drawing.Size(160, 26)
$keysPage.Controls.Add($bPreset)
# Control presets: controls\<name>.ini (each a bindings.ini of its own) and the launcher's defaults; the one
# chosen is copied to bindings.ini, which the game reads. A preset of yours follows your changes; a launcher
# default stays as shipped (changing its keys offers Save as...).
Add-Label 'Preset' 49 560 50 | Out-Null
$cCtl = New-Object System.Windows.Forms.ComboBox
$cCtl.DropDownStyle = 'DropDownList'
$cCtl.Location = New-Object System.Drawing.Point(612, 46)
$cCtl.Size = New-Object System.Drawing.Size(300, 24)
$keysPage.Controls.Add($cCtl)
$bCtlSave = New-Object System.Windows.Forms.Button
$bCtlSave.Text = 'Save as...'
$bCtlSave.Location = New-Object System.Drawing.Point(918, 45); $bCtlSave.Size = New-Object System.Drawing.Size(86, 26)
$keysPage.Controls.Add($bCtlSave)
$bCtlDelete = New-Object System.Windows.Forms.Button
$bCtlDelete.Text = 'Delete'
$bCtlDelete.Location = New-Object System.Drawing.Point(1010, 45); $bCtlDelete.Size = New-Object System.Drawing.Size(70, 26)
$keysPage.Controls.Add($bCtlDelete)

$grid = New-Object System.Windows.Forms.DataGridView
$grid.Location = New-Object System.Drawing.Point(10, 80)
$grid.Size = New-Object System.Drawing.Size(560, 346)
$grid.AllowUserToAddRows = $false; $grid.AllowUserToDeleteRows = $false; $grid.AllowUserToResizeRows = $false
$grid.RowHeadersVisible = $false
$grid.SelectionMode = 'CellSelect'
$grid.BackgroundColor = $Theme.Back
$grid.BorderStyle = 'None'
$grid.GridColor = $Theme.Border
$grid.EnableHeadersVisualStyles = $false
$grid.ColumnHeadersDefaultCellStyle.BackColor = $Theme.Panel
$grid.ColumnHeadersDefaultCellStyle.ForeColor = $Theme.Text
$grid.ColumnHeadersHeightSizeMode = 'AutoSize'
$grid.DefaultCellStyle.BackColor = $Theme.Field
$grid.DefaultCellStyle.ForeColor = $Theme.Text
$grid.DefaultCellStyle.SelectionBackColor = $Theme.Focus
$grid.DefaultCellStyle.SelectionForeColor = $Theme.Text
# Columns share the grid's width and rows follow the font, whatever the window's scale.
$grid.AutoSizeColumnsMode = 'Fill'
$grid.AutoSizeRowsMode = 'AllCells'
$grid.RowTemplate.Height = 22
foreach ($c in @(@('Pad', 'Controller', 118), @('Foot', 'On foot', 150), @('Car', 'In a vehicle', 120), @('Keys', 'Keys', 150))) {
    $gc = New-Object System.Windows.Forms.DataGridViewTextBoxColumn
    $gc.Name = $c[0]; $gc.HeaderText = $c[1]; $gc.Width = $c[2]; $gc.FillWeight = $c[2]
    $gc.SortMode = 'NotSortable'
    $gc.ReadOnly = $c[0] -ne 'Keys'
    if ($gc.ReadOnly) { $gc.DefaultCellStyle.ForeColor = $Theme.Muted }
    [void]$grid.Columns.Add($gc)
}
$grid.Columns['Pad'].DefaultCellStyle.ForeColor = $Theme.Text
foreach ($r in $rows) { [void]$grid.Rows.Add($r[1], '', '', '') }
$keysPage.Controls.Add($grid)

# Recording: press Record, then the key or mouse button on it. The first press replaces the row's
# keys, each press after it (until the button loses the focus or 5 s pass) adds one.
$bRecord = New-Object System.Windows.Forms.Button
$bRecord.Text = 'Record'
$bRecord.Location = New-Object System.Drawing.Point(10, 430); $bRecord.Size = New-Object System.Drawing.Size(250, 30)
$keysPage.Controls.Add($bRecord)
$bClear = New-Object System.Windows.Forms.Button
$bClear.Text = 'Clear row'
$bClear.Location = New-Object System.Drawing.Point(266, 430); $bClear.Size = New-Object System.Drawing.Size(80, 30)
$keysPage.Controls.Add($bClear)
$recordHint = Add-Label '' 436 352 218 $true
$script:recording = $false; $script:recordAdds = $false
$recordTimer = New-Object System.Windows.Forms.Timer
$recordTimer.Interval = 5000
function Stop-Recording([string]$hint = '') {
    $recordTimer.Stop()
    $script:recording = $false
    $bRecord.Text = 'Record'
    $bRecord.BackColor = [System.Drawing.SystemColors]::Control
    $recordHint.Text = $hint
}
function Get-KeyRow { if ($grid.CurrentCell) { $grid.CurrentCell.RowIndex } else { -1 } }
# A key of the keyboard (its Windows virtual key) as bindings.ini names it.
function Get-KeyName([int]$vk) {
    if (($vk -ge 0x41 -and $vk -le 0x5A) -or ($vk -ge 0x30 -and $vk -le 0x39)) { return [string][char]$vk }
    if ($vk -ge 0x60 -and $vk -le 0x69) { return "Num$($vk - 0x60)" }
    if ($vk -ge 0x70 -and $vk -le 0x87) { return "F$($vk - 0x6F)" }
    $names = @{ 0x08 = 'Backspace'; 0x09 = 'Tab'; 0x0D = 'Enter'; 0x10 = 'Shift'; 0x11 = 'Ctrl'; 0x12 = 'Alt'; 0x14 = 'Caps'; 0x1B = 'Esc'
        0x20 = 'Space'; 0x21 = 'PgUp'; 0x22 = 'PgDn'; 0x23 = 'End'; 0x24 = 'Home'; 0x25 = 'Left'; 0x26 = 'Up'; 0x27 = 'Right'; 0x28 = 'Down'
        0x2D = 'Ins'; 0x2E = 'Del'; 0xA0 = 'Shift'; 0xA1 = 'Shift'; 0xA2 = 'Ctrl'; 0xA3 = 'Ctrl'; 0xA4 = 'Alt'; 0xA5 = 'Alt' }
    if ($names.ContainsKey($vk)) { return $names[$vk] }
    '0x{0:X2}' -f $vk
}
function Add-RecordedKey([string]$name) {
    $row = Get-KeyRow
    if ($row -lt 0) { Stop-Recording 'Choose a row first.'; return }
    $cell = $grid.Rows[$row].Cells['Keys']
    $have = if ($script:recordAdds) { @(([string]$cell.Value) -split ',' | ForEach-Object { $_.Trim() } | Where-Object { $_ }) } else { @() }
    if ($have -notcontains $name) { $have += $name }
    $cell.Value = $have -join ', '
    $script:recordAdds = $true
    $own = @{ F7 = 'is first person'; F9 = 'is the performance panel'; F10 = 'is velo''s menu' }
    $recordHint.Text = "$($rows[$row][1]): $($cell.Value)" + $(if ($own.ContainsKey($name)) { ". Note: $name $($own[$name]) too." } else { '' })
    $recordTimer.Stop(); $recordTimer.Start()
    $pad.Invalidate()
}
$recordTimer.Add_Tick({ Stop-Recording $recordHint.Text })
$bRecord.Add_Click({
    if ($script:recording) { return }
    $row = Get-KeyRow
    if ($row -lt 0) { $recordHint.Text = 'Choose a row first.'; return }
    $grid.EndEdit() | Out-Null
    $script:recording = $true; $script:recordAdds = $false
    $bRecord.Text = "Press a key or click: $($rows[$row][1])"
    $bRecord.BackColor = [System.Drawing.Color]::FromArgb(255, 236, 160)
    $recordHint.Text = 'Waiting... (click elsewhere to stop)'
    $recordTimer.Start()
})
# Every key comes to the button while it records: arrows, Tab and Enter too (not the form's Start).
$bRecord.Add_PreviewKeyDown({ param($s, $e) if ($script:recording) { $e.IsInputKey = $true } })
$bRecord.Add_KeyDown({
    param($s, $e)
    if (-not $script:recording) { return }
    $e.Handled = $true; $e.SuppressKeyPress = $true
    Add-RecordedKey (Get-KeyName ([int]$e.KeyCode))
})
$bRecord.Add_MouseDown({
    param($s, $e)
    if (-not $script:recording) { return }
    $name = switch ($e.Button) { 'Left' { 'Mouse1' } 'Right' { 'Mouse2' } 'Middle' { 'Mouse3' } 'XButton1' { 'Mouse4' } 'XButton2' { 'Mouse5' } default { '' } }
    if ($name) { Add-RecordedKey $name }
})
$bRecord.Add_MouseWheel({
    param($s, $e)
    if (-not $script:recording) { return }
    if ($e -is [System.Windows.Forms.HandledMouseEventArgs]) { $e.Handled = $true }
    Add-RecordedKey $(if ($e.Delta -gt 0) { 'WheelUp' } else { 'WheelDown' })
})
$bRecord.Add_Leave({ if ($script:recording) { Stop-Recording $recordHint.Text } })
$bClear.Add_Click({
    $row = Get-KeyRow
    if ($row -lt 0) { $recordHint.Text = 'Choose a row first.'; return }
    $grid.EndEdit() | Out-Null
    $grid.Rows[$row].Cells['Keys'].Value = ''
    $recordHint.Text = "$($rows[$row][1]): no keys"
    $pad.Invalidate()
})

# The settings of bindings.ini
$sy = 468
Add-Label 'Mouse look speed' ($sy + 3) 10 110 | Out-Null
$nSens = New-Object System.Windows.Forms.NumericUpDown
# 0.0001 to 100 in 0.0001 steps (11 Dec, the user's: as fine as it goes); held, the arrows speed up.
$nSens.DecimalPlaces = 4; $nSens.Increment = 0.0001; $nSens.Minimum = 0.0001; $nSens.Maximum = 100
foreach ($acc in @(@(1, 0.001), @(3, 0.01), @(5, 0.1), @(7, 1))) { [void]$nSens.Accelerations.Add((New-Object System.Windows.Forms.NumericUpDownAcceleration($acc[0], [decimal]$acc[1]))) }
# 1.000: the default speed; 2.000 twice as fast.
$nSens.Location = New-Object System.Drawing.Point(120, $sy); $nSens.Size = New-Object System.Drawing.Size(80, 24)
$keysPage.Controls.Add($nSens)
Add-Label 'Aim speed' ($sy + 3) 205 65 | Out-Null
$tAim = New-Object System.Windows.Forms.TextBox
$tAim.Location = New-Object System.Drawing.Point(272, $sy); $tAim.Size = New-Object System.Drawing.Size(55, 24)
$keysPage.Controls.Add($tAim)
Add-Label '(empty: as look)' ($sy + 3) 330 100 $true | Out-Null
$sy += 32
function New-Check([string]$text, [int]$left, [int]$width) {
    $c = New-Object System.Windows.Forms.CheckBox
    $c.Text = $text
    $c.Location = New-Object System.Drawing.Point($left, $sy); $c.Size = New-Object System.Drawing.Size($width, 22)
    $keysPage.Controls.Add($c)
    $c
}
$kInvert = New-Check 'Invert Y' 10 80
$kNative = New-Check '1:1 aim (native)' 95 120
$kMenu = New-Check 'Mouse in menus and map' 220 165
$sy += 28
Add-Label 'The right stick is the mouse: it turns the camera 1:1 through the game''s own look, on foot and in vehicles. Keys 1-9 pick a weapon by category, the wheel steps through them. Mouse in menus and map: hover and click in the menus, drag and zoom the map. Alt+Tab frees the pointer. Lines the rows don''t show (written by hand) are kept.' $sy 10 560 $true 48 | Out-Null

# The controller, drawn beside the keys: each control's action in the chosen scheme and the keys bound to it.
$pad = New-Object System.Windows.Forms.Panel
$pad.Location = New-Object System.Drawing.Point(585, 80)
$pad.Size = New-Object System.Drawing.Size(555, 480)
$pad.BackColor = $Theme.Panel
$pad.BorderStyle = 'None'
$keysPage.Controls.Add($pad)

function Get-Scheme { if ($cScheme.SelectedIndex -eq 1) { 'classic' } else { 'default' } }
function Get-GridKeys([string]$name) {
    for ($i = 0; $i -lt $rows.Count; $i++) { if ($rows[$i][0] -eq $name) { return [string]$grid.Rows[$i].Cells['Keys'].Value } }
    ''
}
function Update-Actions {
    $a = $actions[(Get-Scheme)]
    for ($i = 0; $i -lt $rows.Count; $i++) {
        if ($rows[$i][2] -eq 'act') {
            $grid.Rows[$i].Cells['Foot'].Value = $rows[$i][4]
            $grid.Rows[$i].Cells['Car'].Value = '(by action)'
            continue
        }
        $act = $a[$rows[$i][2]]
        $grid.Rows[$i].Cells['Foot'].Value = $act[0]
        $grid.Rows[$i].Cells['Car'].Value = $act[1]
    }
    $pad.Invalidate()
}
function Set-BindingsView($b) {
    # A bindings.ini from before native input (no action lines): the scheme's new layout, its settings kept.
    if (-not @($rows | Where-Object { $_[2] -eq 'act' -and $b.ContainsKey($_[0]) }).Count) {
        $p = Join-Path $presetDir "$($b._scheme).ini"
        if (Test-Path -LiteralPath $p) {
            $d = Read-Bindings $p
            foreach ($r in $rows) { $b[$r[0]] = $d[$r[0]] }
            if (-not $b._extra.Count) { $b._extra = $d._extra }
        }
    }
    $cScheme.SelectedIndex = if ($b._scheme -eq 'classic') { 1 } else { 0 }
    for ($i = 0; $i -lt $rows.Count; $i++) {
        $grid.Rows[$i].Cells['Keys'].Value = Get-PlainKeys ([string]$b[$rows[$i][0]])
    }
    $script:bindExtra = @(if ($b._extra) { $b._extra })
    $s = 1.0; if ($b.Sensitivity) { [double]::TryParse($b.Sensitivity, [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$s) | Out-Null }
    # (An older file's stick speed, under 0.2, was made a multiplier once at the start: settings-backup\sensitivity-multiplier.done.)
    $nSens.Value = [decimal]::Round([decimal][Math]::Min([double]100, [Math]::Max([double]0.0001, [double]$s)), 4)
    $tAim.Text = [string]$b.AimSensitivity
    $flag = { param($v, $d) if ($null -eq $v -or $v -eq '') { $d } else { $v -match '^(1|on|true|yes)$' } }
    $kInvert.Checked = & $flag $b.InvertY $false
    $kNative.Checked = & $flag $b.NativeAim $true
    $kMenu.Checked = & $flag $b.MenuMouse $true
    Update-Actions
}
$script:bindExtra = @()
$keyNames = '^([A-Za-z0-9]|F([1-9]|1[0-9]|2[0-4])|Num(pad)?[0-9]|Space|Enter|Esc|Tab|Shift|Ctrl|Alt|[LR](Shift|Ctrl|Alt)|Backspace|Caps|PgUp|PgDn|Home|End|Ins|Del|Up|Down|Left|Right|Mouse[1-5]|WheelUp|WheelDown|0x[0-9A-Fa-f]{1,2})$'
function Save-Keys {
    # A key typed into a cell still being edited is part of the save.
    $grid.EndEdit() | Out-Null
    $scheme = Get-Scheme
    $lines = [System.Collections.Generic.List[string]]::new()
    $lines.Add("# Scheme = $scheme")
    $lines.Add("# Native mouse and keyboard for the title's $(if ($scheme -eq 'classic') { 'Classic' } else { 'Default' }) control scheme. Written by the launcher's Controls tab.")
    $lines.Add('# control = key, key, ...  (# starts a comment). Read at the start of the game.')
    $aim = $tAim.Text.Trim()
    if ($aim -and $aim -notmatch '^[0-9]*\.?[0-9]+$') { throw "Aim speed: not a number: $aim" }
    $lines.Add('Sensitivity = ' + $nSens.Value.ToString([Globalization.CultureInfo]::InvariantCulture))
    if ($aim) { $lines.Add("AimSensitivity = $aim") }
    $lines.Add('InvertY = ' + $(if ($kInvert.Checked) { 'on' } else { 'off' }))
    $lines.Add('NativeAim = ' + $(if ($kNative.Checked) { 'on' } else { 'off' }))
    $lines.Add('MenuMouse = ' + $(if ($kMenu.Checked) { 'on' } else { 'off' }))
    $lines.Add('')
    $lines.Add('# Controller buttons: the game reads these keys for everything the button does.')
    $acts = [System.Collections.Generic.List[string]]::new()
    for ($i = 0; $i -lt $rows.Count; $i++) {
        $r = $rows[$i]
        $keys = @(([string]$grid.Rows[$i].Cells['Keys'].Value) -split ',' | ForEach-Object { $_.Trim() } | Where-Object { $_ })
        $bad = @($keys | Where-Object { $_ -notmatch $keyNames })
        if ($bad.Count) { throw "$($r[1]): not a key: $($bad -join ', ')" }
        if ($r[2] -ne 'act') {
            if ($keys.Count) { $lines.Add("$($r[0]) = " + ($keys -join ', ')) }
            continue
        }
        if ($r[0] -like 'Axis *' -and $keys.Count -and $keys.Count -ne 2) { throw "$($r[1]): two keys (one each way)" }
        $ls = Get-RowLines $r
        foreach ($l in $ls) {
            # No keys: an action that takes its button's keys off keeps them off (none); the rest are left to the game.
            if (-not $keys.Count) { if ($l[1]) { $acts.Add("$($l[0]) = none") }; continue }
            $v = $keys -join ', '
            if ($l[1]) { $v = "none, $v" }
            if ($l[2]) { $v = "$v @ $($l[2])" }
            $acts.Add("$($l[0]) = $v")
        }
    }
    $lines.Add('')
    $lines.Add('# Actions by name: "none" first takes the button''s keys off that action, "Axis": plus key, minus key,')
    $lines.Add('# "@ INPUT_X": made in action X''s context when the game has no keyboard mapping for it.')
    foreach ($a in $acts) { $lines.Add($a) }
    $lines.Add('INPUT_MAP_MENU_ACCEPT = 0x0c')
    if ($script:bindExtra.Count) {
        $lines.Add('')
        $lines.Add('# Kept as written: lines the rows above don''t show (hot-wiring, weapon slots, by hand).')
        foreach ($x in $script:bindExtra) { $lines.Add($x) }
    }
    Set-Content -LiteralPath $bindFile -Value $lines -Encoding ascii
    if (Test-UserControlPreset $script:ctlActive) { Set-Content -LiteralPath (Join-Path $controlsDir "$($script:ctlActive).ini") -Value $lines -Encoding ascii }
}

# ---- control presets ----
$controlsDir = Join-Path $Root 'controls'
$ctlActiveFile = Join-Path $controlsDir 'active.txt'
$ctlBuiltIn = [ordered]@{ 'Launcher default (Default scheme)' = 'default'; 'Launcher default (Classic scheme)' = 'classic' }
$script:ctlActive = ''; $script:ctlChanged = $false; $script:ctlLoading = $false; $script:ctlFilling = $false
function Get-ControlPresetFile([string]$name) {
    if ($ctlBuiltIn.Contains($name)) { return (Join-Path $presetDir "$($ctlBuiltIn[$name]).ini") }
    if ($name) { return (Join-Path $controlsDir "$name.ini") }
    ''
}
function Test-UserControlPreset([string]$name) {
    [bool]($name -and -not $ctlBuiltIn.Contains($name) -and (Test-Path -LiteralPath (Join-Path $controlsDir "$name.ini")))
}
function Get-UserControlPresets {
    @(Get-ChildItem -LiteralPath $controlsDir -Filter '*.ini' -File -ErrorAction SilentlyContinue | Sort-Object Name | ForEach-Object { $_.BaseName })
}
function Update-ControlPresetList {
    $script:ctlFilling = $true
    try {
        $cCtl.Items.Clear()
        $names = [System.Collections.Generic.List[string]]::new()
        foreach ($n in @(Get-UserControlPresets) + @($ctlBuiltIn.Keys)) {
            [void]$cCtl.Items.Add($(if ($n -eq $script:ctlActive -and $script:ctlChanged) { "$n (changed: Save as... keeps it)" } else { $n }))
            $names.Add($n)
        }
        if (-not $script:ctlActive) { [void]$cCtl.Items.Add('Keys not in a preset (Save as... keeps them)'); $names.Add('') }
        $cCtl.Tag = $names
        $cCtl.SelectedIndex = [Math]::Max(0, $names.IndexOf($script:ctlActive))
        $bCtlDelete.Enabled = Test-UserControlPreset $script:ctlActive
    } finally { $script:ctlFilling = $false }
}
function Set-ControlPresetActive([string]$name, [bool]$changed = $false) {
    $script:ctlActive = $name; $script:ctlChanged = $changed
    try {
        New-Item -ItemType Directory -Force $controlsDir | Out-Null
        Set-Content -LiteralPath $ctlActiveFile -Value $name -Encoding utf8
    } catch { }
    Update-ControlPresetList
}
function Use-ControlPreset([string]$name) {
    $f = Get-ControlPresetFile $name
    if (-not ($f -and (Test-Path -LiteralPath $f))) { return }
    $script:ctlLoading = $true
    try { Set-BindingsView (Read-Bindings $f) } finally { $script:ctlLoading = $false }
    Set-ControlPresetActive $name
    Request-Save
}
# A change on the Controls tab: a preset of yours follows it (Save-Keys writes it too); a launcher default is
# marked changed, its file kept as shipped.
function Step-ControlsChanged {
    if ($script:loading -or $script:ctlLoading -or $script:ctlFilling) { return }
    if ($script:ctlActive -and -not $script:ctlChanged -and -not (Test-UserControlPreset $script:ctlActive)) {
        $script:ctlChanged = $true
        Update-ControlPresetList
    }
}
$cCtl.Add_SelectedIndexChanged({
    if ($script:ctlFilling -or $cCtl.SelectedIndex -lt 0) { return }
    $n = $cCtl.Tag[$cCtl.SelectedIndex]
    if ($n) { Use-ControlPreset $n }
})
$bCtlSave.Add_Click({
    Add-Type -AssemblyName Microsoft.VisualBasic
    $suggest = if (Test-UserControlPreset $script:ctlActive) { "$($script:ctlActive) 2" } else { 'My controls' }
    $name = [Microsoft.VisualBasic.Interaction]::InputBox("A name for these keys and mouse settings (kept as controls\<name>.ini in this install).", 'Save controls preset', $suggest)
    $name = ([string]$name).Trim()
    if (-not $name) { return }
    if ($name.IndexOfAny([IO.Path]::GetInvalidFileNameChars()) -ge 0 -or $name -ieq 'active' -or $ctlBuiltIn.Contains($name)) {
        [void][System.Windows.Forms.MessageBox]::Show("'$name' can't be a preset's name (no \ / : * ? "" < > |, and not a launcher default's).", 'Save controls preset'); return
    }
    $file = Join-Path $controlsDir "$name.ini"
    if ((Test-Path -LiteralPath $file) -and $name -ne $script:ctlActive) {
        if ([System.Windows.Forms.MessageBox]::Show("Replace the preset '$name' with these keys?", 'Save controls preset', 'YesNo') -ne 'Yes') { return }
    }
    try {
        Save-Keys
        New-Item -ItemType Directory -Force $controlsDir | Out-Null
        Copy-Item -LiteralPath $bindFile $file -Force
        Set-ControlPresetActive $name
        Set-SaveState "Controls preset '$name' saved"
    } catch { Set-SaveState "Not saved: Controls tab: $($_.Exception.Message)" $true }
})
$bCtlDelete.Add_Click({
    $n = $script:ctlActive
    if (-not (Test-UserControlPreset $n)) { return }
    if ([System.Windows.Forms.MessageBox]::Show("Delete the controls preset '$n'? The keys stay as they are now (in bindings.ini) until you choose another.", 'Delete controls preset', 'YesNo') -ne 'Yes') { return }
    try { Remove-Item -LiteralPath (Join-Path $controlsDir "$n.ini") -Force } catch { Set-SaveState "Not deleted: $($_.Exception.Message)" $true; return }
    Set-ControlPresetActive ''
})
$bPreset.Add_Click({ Use-ControlPreset $(if ((Get-Scheme) -eq 'classic') { 'Launcher default (Classic scheme)' } else { 'Launcher default (Default scheme)' }) })
$cScheme.Add_SelectedIndexChanged({ Update-Actions })
$grid.Add_CellEndEdit({ $pad.Invalidate() })

$pad.Add_Paint({
    param($sender, $e)
    $g = $e.Graphics
    $g.SmoothingMode = 'AntiAlias'
    $g.TextRenderingHint = 'ClearTypeGridFit'
    # Drawn at its 96 DPI size (555 x 480) and scaled to the panel's (Set-UiScale); fonts in pixels so they scale with it.
    $z = [single]($sender.ClientSize.Width / 555.0)
    $g.ScaleTransform($z, $z)
    $a = $actions[(Get-Scheme)]
    $body = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(222, 224, 228))
    $dark = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(70, 72, 78))
    $line = New-Object System.Drawing.Pen ([System.Drawing.Color]::FromArgb(150, 150, 155)), 1
    $f1 = New-Object System.Drawing.Font('Segoe UI', 11.3, [System.Drawing.FontStyle]::Bold, [System.Drawing.GraphicsUnit]::Pixel)
    $f2 = New-Object System.Drawing.Font('Segoe UI', 10.7, [System.Drawing.FontStyle]::Regular, [System.Drawing.GraphicsUnit]::Pixel)
    $grey = New-Object System.Drawing.SolidBrush $Theme.Muted
    $blue = New-Object System.Drawing.SolidBrush $Theme.Heading
    $white = New-Object System.Drawing.SolidBrush $Theme.Text
    $cx = 277; $cy = 230
    # body: two grips and the middle
    $g.FillEllipse($body, $cx - 120, $cy - 70, 130, 200)
    $g.FillEllipse($body, $cx - 10, $cy - 70, 130, 200)
    $g.FillRectangle($body, $cx - 70, $cy - 70, 140, 100)
    # triggers and bumpers
    $g.FillRectangle($dark, $cx - 100, $cy - 108, 46, 22); $g.FillRectangle($dark, $cx + 54, $cy - 108, 46, 22)
    $g.FillRectangle($dark, $cx - 108, $cy - 80, 66, 12); $g.FillRectangle($dark, $cx + 42, $cy - 80, 66, 12)
    # sticks, d-pad, small buttons
    $ls = @(($cx - 70), ($cy - 25)); $rs = @(($cx + 35), ($cy + 25)); $dp = @(($cx - 35), ($cy + 25))
    $g.FillEllipse($dark, $ls[0] - 17, $ls[1] - 17, 34, 34); $g.FillEllipse($dark, $rs[0] - 17, $rs[1] - 17, 34, 34)
    $g.FillRectangle($dark, $dp[0] - 6, $dp[1] - 18, 12, 36); $g.FillRectangle($dark, $dp[0] - 18, $dp[1] - 6, 36, 12)
    $view = @(($cx - 18), ($cy - 38)); $menu = @(($cx + 18), ($cy - 38))
    $g.FillEllipse($dark, $view[0] - 6, $view[1] - 6, 12, 12); $g.FillEllipse($dark, $menu[0] - 6, $menu[1] - 6, 12, 12)
    $fx = $cx + 70; $fy = $cy - 25
    $face = @{
        Y = @($fx, ($fy - 20), [System.Drawing.Color]::FromArgb(230, 180, 0))
        X = @(($fx - 20), $fy, [System.Drawing.Color]::FromArgb(30, 110, 220))
        B = @(($fx + 20), $fy, [System.Drawing.Color]::FromArgb(210, 40, 40))
        A = @($fx, ($fy + 20), [System.Drawing.Color]::FromArgb(40, 160, 60))
    }
    foreach ($k in $face.Keys) {
        $br = New-Object System.Drawing.SolidBrush $face[$k][2]
        $g.FillEllipse($br, $face[$k][0] - 9, $face[$k][1] - 9, 18, 18)
        $g.DrawString($k, $f1, [System.Drawing.Brushes]::White, $face[$k][0] - 5, $face[$k][1] - 8)
        $br.Dispose()
    }
    $moveKeys = (@('MoveUp', 'MoveLeft', 'MoveDown', 'MoveRight') | ForEach-Object { Get-GridKeys $_ } | Where-Object { $_ }) -join ' '
    $lookKeys = (@('LookUp', 'LookLeft', 'LookDown', 'LookRight') | ForEach-Object { Get-GridKeys $_ } | Where-Object { $_ }) -join ' '
    $lookKeys = if ($lookKeys) { "Mouse; $lookKeys" } else { 'Mouse' }
    # callouts: label, pad control, the point on the pad, left or right side, row
    $callouts = @(
        @('LT', 'LT', ($cx - 77), ($cy - 97), 'L', 0), @('LB', 'LB', ($cx - 75), ($cy - 74), 'L', 1),
        @('View', 'View', $view[0], $view[1], 'L', 2), @('LS', 'LS', $ls[0], $ls[1], 'L', 3),
        @('Left stick', 'Move', ($ls[0] - 17), $ls[1], 'L', 4),
        @('D-pad up', 'DpadUp', $dp[0], ($dp[1] - 16), 'L', 5), @('D-pad left', 'DpadLeft', ($dp[0] - 16), $dp[1], 'L', 6),
        @('D-pad down', 'DpadDown', $dp[0], ($dp[1] + 16), 'L', 7), @('D-pad right', 'DpadRight', ($dp[0] + 16), $dp[1], 'L', 8),
        @('RT', 'RT', ($cx + 77), ($cy - 97), 'R', 0), @('RB', 'RB', ($cx + 75), ($cy - 74), 'R', 1),
        @('Menu', 'Menu', $menu[0], $menu[1], 'R', 2), @('Y', 'Y', $face.Y[0], $face.Y[1], 'R', 3),
        @('B', 'B', $face.B[0], $face.B[1], 'R', 4), @('X', 'X', $face.X[0], $face.X[1], 'R', 5),
        @('A', 'A', $face.A[0], $face.A[1], 'R', 6), @('RS', 'RS', $rs[0], $rs[1], 'R', 7),
        @('Right stick', 'Look', ($rs[0] + 17), $rs[1], 'R', 8)
    )
    foreach ($c in $callouts) {
        $act = $a[$c[1]]
        $keys = switch ($c[1]) { 'Move' { $moveKeys } 'Look' { $lookKeys } default { Get-PlainKeys (Get-GridKeys $c[1]) } }
        $ty = 12 + $c[5] * 50
        if ($c[4] -eq 'L') { $tx = 6; $ax = 140 } else { $tx = 418; $ax = 414 }
        $g.DrawLine($line, $ax, $ty + 8, $c[2], $c[3])
        $g.DrawString("$($c[0]): $($act[0])", $f1, $white, (New-Object System.Drawing.RectangleF($tx, $ty, 134, 16)))
        $g.DrawString("car: $($act[1])", $f2, $grey, (New-Object System.Drawing.RectangleF($tx, ($ty + 15), 134, 15)))
        if ($keys) { $g.DrawString($keys, $f2, $blue, (New-Object System.Drawing.RectangleF($tx, ($ty + 29), 134, 15))) }
    }
    $g.DrawString("Control $(if ((Get-Scheme) -eq 'classic') { 'Classic' } else { 'Default' }) layout. Black: on foot, grey: in a vehicle, blue: your keys.", $f2, $grey, 120, 458)
    $body.Dispose(); $dark.Dispose(); $line.Dispose(); $f1.Dispose(); $f2.Dispose(); $blue.Dispose(); $grey.Dispose(); $white.Dispose()
})

$initial = if (Test-Path -LiteralPath $bindFile) { $bindFile } else { Join-Path $presetDir 'default.ini' }
Set-BindingsView (Read-Bindings $initial)
# The keys this install had (bindings.ini) become the preset "Controls", the first time; the one last chosen
# is remembered in controls\active.txt.
try {
    New-Item -ItemType Directory -Force $controlsDir | Out-Null
    $ctlStart = if (Test-Path -LiteralPath $ctlActiveFile) { ([string](Get-Content -LiteralPath $ctlActiveFile -TotalCount 1)).Trim() } else { $null }
    if (-not @(Get-UserControlPresets).Count -and $null -eq $ctlStart) {
        if (Test-Path -LiteralPath $bindFile) { Copy-Item -LiteralPath $bindFile (Join-Path $controlsDir 'Controls.ini'); $ctlStart = 'Controls' }
        else { $ctlStart = 'Launcher default (Default scheme)' }
    }
    if (-not ($ctlBuiltIn.Contains([string]$ctlStart) -or (Test-UserControlPreset $ctlStart))) { $ctlStart = '' }
    Set-ControlPresetActive $ctlStart
} catch { Update-ControlPresetList }

# The DualSense's options on the Controls tab too, below the controller (the same rows as the wizard's DualSense step).
$dsTop = 0; foreach ($c in $keysPage.Controls) { if ($c.Bottom -gt $dsTop) { $dsTop = $c.Bottom } }
$dsHead = New-Object System.Windows.Forms.Label
$dsHead.Text = 'DualSense (PlayStation controller): haptics, adaptive triggers, trigger rumble, light bar'
$dsHead.Location = New-Object System.Drawing.Point(10, ($dsTop + 24)); $dsHead.Size = New-Object System.Drawing.Size(1000, 24)
$dsHead.Font = New-Object System.Drawing.Font('Segoe UI Semibold', 10); $dsHead.ForeColor = $Theme.Heading
$keysPage.Controls.Add($dsHead)
$keysDs = New-DualSenseRows $keysPage 10 ($dsTop + 56) 2
$keysPage.Add_Enter({ Update-DualSenseRows })
foreach ($k in $dsLabels.Keys) { $choices[$k].Add_SelectedIndexChanged({ if (-not $script:dsSyncing) { Update-DualSenseRows -NoCheck } }) }

# (Optional plugins tab omitted on this build)
function Update-ModsPage { }

# ================= tab order and the makers' warnings =================
$order = @('Setup', 'Game', 'Display', 'Input', 'NVIDIA', 'AMD', 'Intel', 'In-game (F10)', 'Performance', 'Diagnostics')
$hiddenTabs = @('Controls')
$pages = @($tabs.TabPages | ForEach-Object { $_ })
$tabs.TabPages.Clear()
foreach ($n in $order) { foreach ($pg in $pages) { if ($pg.Text -eq $n) { [void]$tabs.TabPages.Add($pg) } } }
foreach ($pg in $pages) { if ($pg.Text -notin $order -and $pg.Text -notin $hiddenTabs) { [void]$tabs.TabPages.Add($pg) } }
# (Another maker's page says so at its top, in the warning colour; no message box, which a pad cannot close.)
Sync-MakerPicks
if ($gameChoices.Contains('frame_generation')) { $gameChoices['frame_generation'].Add_SelectedIndexChanged({ Update-DeveloperModeNotice }) }
if ($choices.Contains('xess_fg')) { $choices['xess_fg'].Add_SelectedIndexChanged({ Update-DeveloperModeNotice }) }
$form.Add_Activated({ Update-DeveloperModeNotice })

# ================= saving: every change, as it is made =================
# No Save button: a change is written a moment after it is made (several at once, as a preset loads, are
# one write), the footer says when, and anything not yet written is written when the window closes.
function Set-SaveState([string]$text, [bool]$bad = $false) {
    $saveState.Text = $text
    $saveState.ForeColor = if ($bad) { [System.Drawing.Color]::FromArgb(120, 0, 0) } else { [System.Drawing.Color]::FromArgb(40, 14, 40) }
    $saveState.Font = New-Object System.Drawing.Font($saveState.Font, $(if ($bad) { [System.Drawing.FontStyle]::Bold } else { [System.Drawing.FontStyle]::Regular }))
}
function Write-LauncherState {
    $lines = @((Get-Choice '_console'), ('zoom=' + $script:zoom.ToString('0.0#', [Globalization.CultureInfo]::InvariantCulture)))
    if ($script:mode) { $lines += "mode=$($script:mode)" }
    if ($script:artAsked) { $lines += 'artwork=asked' }
    Set-Content -LiteralPath $state -Value $lines -Encoding ascii
}
function Get-LauncherOptionValues {
    $values = [ordered]@{}
    foreach ($k in $choices.Keys) { if ($k -ne '_console') { $values[$k] = Get-Choice $k } }
    $values
}
function Save-Choices {
    try { Save-Keys } catch { Set-SaveState "Not saved: Controls tab: $($_.Exception.Message)" $true; return $false }
    try { Save-Env } catch { Set-SaveState "Not saved: environment variables (Diagnostics): $($_.Exception.Message)" $true; return $false }
    $current = Get-LauncherOptionValues
    $values = [ordered]@{}
    foreach ($k in $current.Keys) {
        if ($script:presetGameRows -or $current[$k] -ne $script:savedLauncherOptions[$k]) { $values[$k] = $current[$k] }
    }
    # The game's settings: only rows changed here, so a value F10 wrote meanwhile is not overwritten.
    $game = [ordered]@{}
    foreach ($k in $gameChoices.Keys) { $v = Get-GameChoice $k; if ($v -ne $gameChoices[$k].AccessibleName) { $game[$k] = $v } }
    try {
        if ($game.Count -gt 0) {
            $supersedingGameEdit = Test-SupersedingGameEdit $game.Keys
            if ($supersedingGameEdit) { $script:userSupersededPreset = $true }
            $clearMark = [bool]$script:presetGameRows
            Invoke-WithGameSettingsLock $gameIni {
                $writeRes = @{ RowsChanged = $false }
                $gameToWrite = Get-GameSettingsToWrite $gameIni $game $supersedingGameEdit
                Write-GameSettings $gameIni $gameToWrite -ClearProfileMarker:$clearMark -Result $writeRes
                if ($clearMark -and $writeRes['RowsChanged']) {
                    try { Remove-Item -LiteralPath (Join-Path (Split-Path -Parent $gameIni) 'profile-applied.txt') -Force -ErrorAction SilentlyContinue } catch { }
                }
            }
            foreach ($k in $game.Keys) { $gameChoices[$k].AccessibleName = $game[$k] }
        }
    } catch { Set-SaveState "Not saved: settings.ini: $($_.Exception.Message)" $true; return $false }
    try {
        if ($values.Count) { Write-Options $values }
        $script:savedLauncherOptions = $current
        $script:presetGameRows = $false
        Write-LauncherState
        if ($script:userSupersededPreset) {
            try { Remove-Item -LiteralPath (Join-Path (Split-Path -Parent $gameIni) 'auto-profile.txt') -Force -ErrorAction SilentlyContinue } catch { }
        }
    } catch { Set-SaveState "Not saved: options.ini: $($_.Exception.Message)" $true; return $false }
    Set-SaveState ('Saved at {0}' -f (Get-Date -Format 'HH:mm:ss'))
    return $true
}
# An options.ini with the old one- and two-letter lines (Write-Options leaves them out): cleaned once
# at the start, so they stop being warned of even when nothing is changed here.
try {
    if ((Test-Path -LiteralPath $ini) -and (Select-String -LiteralPath $ini -Pattern '^\s*[A-Za-z0-9_]{1,2}\s*=' -Quiet)) { Write-Options ([ordered]@{}) }
} catch { }
$script:loading = $true
$script:userSupersededPreset = $false
$script:wzAutoConsole = $true
$script:wzDisplaySetResolution = $false
$script:nonSupersedingGameKeys = @('borderless', 'language', 'vehicle_camera')
function Test-SupersedingGameEdit($ChangedGameKeys) {
    foreach ($gk in @($ChangedGameKeys)) {
        if ($gk -notin $script:nonSupersedingGameKeys) { return $true }
    }
    return $false
}
function Get-GameSettingsToWrite([string]$GameIniPath, $ChangedGame, [bool]$SupersedingEdit) {
    $out = [ordered]@{}
    # Keep wizard display writes from seeding a frame cap before launch.ps1 checks for a fresh install.
    if (-not $SupersedingEdit -and -not (Test-Path -LiteralPath $GameIniPath) -and -not $ChangedGame.Contains('frame_rate')) {
        $out['frame_rate'] = 'default'
    }
    foreach ($k in $ChangedGame.Keys) { $out[$k] = $ChangedGame[$k] }
    return $out
}
$saveTimer = New-Object System.Windows.Forms.Timer
$saveTimer.Interval = 600
$saveTimer.Add_Tick({ $saveTimer.Stop(); [void](Save-Choices) })
function Request-Save {
    if ($script:loading) { return }
    Set-SaveState 'Saving...'
    $saveTimer.Stop()
    $saveTimer.Start()
}
foreach ($c in @(@($choices.Values) + @($gameChoices.Values))) { $c.Add_SelectedIndexChanged({ Request-Save }) }
$script:profileOwnedLauncherKeys = @('_console', 'resolution', 'stream_budget', 'kept_textures', 'ui_half', 'rt_experimental', 'rr_rt_blend', 'stream_pool_12g')
foreach ($pk in $script:profileOwnedLauncherKeys) {
    if ($choices.Contains($pk)) {
        $choices[$pk].Add_SelectedIndexChanged({ if (-not $script:loading) { $script:userSupersededPreset = $true } })
    }
}
if ($choices.Contains('_console')) {
    $choices['_console'].Add_SelectedIndexChanged({ if (-not $script:loading) { $script:wzAutoConsole = $false } })
}
$grid.Add_CellEndEdit({ Request-Save })
$grid.Add_CellValueChanged({ Step-ControlsChanged; Request-Save })
$nSens.Add_ValueChanged({ Step-ControlsChanged; Request-Save })
$tAim.Add_TextChanged({ Step-ControlsChanged; Request-Save })
foreach ($c in $kInvert, $kNative, $kMenu) { $c.Add_CheckedChanged({ Step-ControlsChanged; Request-Save }) }
$cScheme.Add_SelectedIndexChanged({ Step-ControlsChanged; Request-Save })
$envBox.Add_TextChanged({ Request-Save })
$leaveOut.Add_TextChanged({ Request-Save })
$cPacingFps.Add_TextChanged({ Request-Save })
$form.Add_FormClosing({ if ($saveTimer.Enabled) { $saveTimer.Stop(); [void](Save-Choices) } })

# Builds a clean [string[]] for Start-Process -ArgumentList with zero null/empty
# elements (Windows PowerShell 5.1 rejects $null elements in -ArgumentList).
function Build-LaunchArguments(
    [string]$BinDir,
    [string]$ProgressFile,
    [string]$ConsoleMode,
    [bool]$UserSupersededPreset
) {
    $list = [System.Collections.Generic.List[string]]::new()
    $list.Add('-NoProfile')
    $list.Add('-ExecutionPolicy')
    $list.Add('Bypass')
    $list.Add('-File')
    $list.Add("`"$(Join-Path $BinDir 'launch.ps1')`"")
    $list.Add('-ProgressFile')
    $list.Add("`"$ProgressFile`"")
    if ($ConsoleMode -eq 's') {
        $list.Add('-SeriesS')
    } elseif ($ConsoleMode -eq 'x' -and $UserSupersededPreset) {
        $list.Add('-NoAutoPreset')
    }
    return [string[]]$list.ToArray()
}

function Start-Game([string]$which) {
    # This install an Experimental build behind the Release Candidate: not started until its warning is accepted.
    $mine = Get-InstalledBuild $Root
    if ($mine -and (Get-BuildTrack $mine.Version) -eq 'experimental' -and -not (Confirm-ExperimentalBehind $mine.Version)) {
        Set-SaveState 'Not started: this Experimental build is behind the Release Candidate (the warning was not accepted).' $true
        return
    }
    $saveTimer.Stop()
    if (-not (Save-Choices)) { return }
    $dir = Get-GameDir
    if (-not ($dir -and (Test-GameDir $dir))) {
        $tabs.SelectedIndex = 0
        Set-SaveState 'Choose the game''s folder on the Setup page first.' $true
        return
    }
    if ($NoStart) { $form.Close(); return }
    $allowLowHeapForRun = $false
    if ($isNvidia) {
        $activeExe = Get-ActiveVeloExe -BinDir $Bin -RootDir $Root
        $wantHeap = Get-WantedShaderHeapMb
        $haveHeap = Get-ShaderHeapMb -ExePath $activeExe
        if ($haveHeap -lt $wantHeap) {
            $heapDecision = Invoke-ShaderHeapMissingGuard -ExePath $activeExe -HaveMb $haveHeap -WantMb $wantHeap -RetryAction {
                [bool](Set-ShaderHeap -Yes -ExePath $activeExe 6>$null)
            }
            Update-Status
            if ($heapDecision -eq 'Cancel') {
                $manualCmd = Format-ShaderHeapManualCommand -ExePath $activeExe -Mb $wantHeap
                $out.AppendText("Launch cancelled: REQUIRED $wantHeap MiB NVIDIA Shader Heap missing.`r`nRun in an Administrator PowerShell:`r`n  $manualCmd`r`n")
                Set-SaveState 'Launch cancelled: 2048 MiB NVIDIA shader heap required (see Setup tab for manual command).' $true
                return
            }
            if ($heapDecision -eq 'ContinueAnyway') {
                $allowLowHeapForRun = $true
            }
        }
    }
    # In this window, never one of its own: launch.ps1 runs with no console (on this one, which is hidden),
    # its output to logs\launch.log, and the shader build shows here as a full-window view (buildview.ps1)
    # until the game starts; then the launcher closes. A start that ends before the game says why here.
    $prog = Join-Path ([IO.Path]::GetTempPath()) "velo-start-$PID.txt"
    Set-Content -LiteralPath $prog -Value "check`t0`t0`t0`t0`t0" -Encoding ascii
    $logs = Join-Path $Root 'logs'
    New-Item -ItemType Directory -Force $logs | Out-Null
    $argv = Build-LaunchArguments $Bin $prog $which ([bool]$script:userSupersededPreset)
    $prevAllowLowHeap = $env:VELO_ALLOW_LOW_NV_HEAP
    try {
        if ($allowLowHeapForRun) { $env:VELO_ALLOW_LOW_NV_HEAP = '1' }
        $script:startProc = Start-Process -FilePath 'powershell.exe' -ArgumentList $argv -WorkingDirectory $Root -NoNewWindow -PassThru `
            -RedirectStandardOutput (Join-Path $logs 'launch.log') -RedirectStandardError (Join-Path $logs 'launch.err.log')
    } catch {
        Set-SaveState "Not started: $($_.Exception.Message)" $true
        return
    } finally {
        if ($null -eq $prevAllowLowHeap) { Remove-Item env:VELO_ALLOW_LOW_NV_HEAP -ErrorAction SilentlyContinue }
        else { $env:VELO_ALLOW_LOW_NV_HEAP = $prevAllowLowHeap }
    }
    $script:hiddenForBuild = @($sidebar, $content, $footer, $wizard) | Where-Object { $_.Visible }
    foreach ($c in $script:hiddenForBuild) { $c.Visible = $false }
    Show-BuildView $form $prog {
        # The game is starting: the launcher's work is done.
        $t = New-Object System.Windows.Forms.Timer; $t.Interval = 1500
        $t.Add_Tick({ $this.Stop(); $form.Close() }); $t.Start()
    } { -not $script:startProc.HasExited } {
        Close-BuildView
        foreach ($c in $script:hiddenForBuild) { $c.Visible = $true }
        $why = ''
        foreach ($f in 'launch.err.log', 'launch.log') {
            $l = Join-Path $logs $f
            if (-not $why -and (Test-Path -LiteralPath $l)) { $why = (@(Get-Content -LiteralPath $l -Tail 6 -ErrorAction SilentlyContinue) -join "`r`n").Trim() }
        }
        [void][System.Windows.Forms.MessageBox]::Show("The game did not start.`r`n`r`n$why`r`n`r`n(logs\launch.log has the whole of it.)", 'velo')
    }
}

# ================= the footer's buttons =================
function New-FooterButton([string]$text, [int]$width, $parent, [scriptblock]$click) {
    $b = New-Object System.Windows.Forms.Button
    $b.Text = $text
    $b.Size = New-Object System.Drawing.Size($width, 38)
    $b.Margin = New-Object System.Windows.Forms.Padding(4, 0, 4, 0)
    $b.FlatStyle = 'Flat'
    $b.FlatAppearance.BorderColor = $Theme.Border
    $b.FlatAppearance.MouseOverBackColor = $Theme.FieldHover
    $b.BackColor = $Theme.Field
    $b.ForeColor = $Theme.Text
    $b.Add_Click($click)
    $parent.Controls.Add($b)
    $b
}
$footLeft.Width = 820
New-FooterButton 'Open logs' 90 $footLeft {
    $dir = Join-Path $Root 'logs'
    New-Item -ItemType Directory -Force $dir | Out-Null
    Start-Process explorer.exe $dir
} | Out-Null
New-FooterButton 'Zip logs' 90 $footLeft {
    # logs\*.log, options.ini, bindings.ini and the game's settings in one zip, the Windows user name taken out
    $tmp = Join-Path $env:TEMP ('velo-logs-' + [guid]::NewGuid().ToString('n'))
    New-Item -ItemType Directory -Force $tmp | Out-Null
    $files = @(Get-ChildItem (Join-Path $Root 'logs') -Filter *.log -ErrorAction SilentlyContinue)
    $files += @(Get-Item (Join-Path $Root 'options.ini'), $bindFile, $envFile -ErrorAction SilentlyContinue)
    $files += @(Get-ChildItem (Join-Path $Root 'data') -Recurse -Include settings.ini, crashes.log -ErrorAction SilentlyContinue)
    foreach ($f in $files) {
        $text = [IO.File]::ReadAllText($f.FullName)
        $profilePath = "\Users\$env:USERNAME"
        $redactedPath = '\Users\<user>'
        $text = $text.Replace($profilePath, $redactedPath).Replace($profilePath.Replace('\', '/'), $redactedPath.Replace('\', '/'))
        [IO.File]::WriteAllText((Join-Path $tmp $f.Name), $text)
    }
    $made = Join-Path $Root ('velo-logs-' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '.zip')
    if ($files.Count -gt 0) {
        Compress-Archive -Path (Join-Path $tmp '*') -DestinationPath $made -Force
        Set-SaveState "Logs zipped: $(Split-Path -Leaf $made)"
        Start-Process explorer.exe "/select,`"$made`""
    } else {
        Set-SaveState 'No logs yet: start the game once.' $true
    }
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
} | Out-Null
# Right to left: Series X at the right edge.
$startX = New-FooterButton 'Start (Series X)' 150 $footRight { Start-Game 'x' }
$startS = New-FooterButton 'Start (Series S)' 150 $footRight { Start-Game 's' }
# The console chosen on the Game tab is the bright one (and the one the pad's Menu button goes to).
function Update-StartButtons {
    $x = (Get-Choice '_console') -ne 's'
    foreach ($p in @(@($startX, $x), @($startS, -not $x))) {
        $p[0].BackColor = if ($p[1]) { $Theme.Accent } else { $Theme.Field }
        $p[0].ForeColor = if ($p[1]) { [System.Drawing.Color]::White } else { $Theme.Text }
        $p[0].FlatAppearance.MouseOverBackColor = if ($p[1]) { $Theme.AccentHover } else { $Theme.FieldHover }
    }
}
$cConsole.Add_SelectedIndexChanged({ Update-StartButtons })
function Get-StartButton { if ((Get-Choice '_console') -eq 's') { $startS } else { $startX } }

# ================= the sections: tabs across the top =================
function Update-Sidebar {
    foreach ($b in $sidebar.Controls) {
        $on = $b.Tag -eq $tabs.SelectedTab
        $b.Text = $b.Tag.Text
        $b.BackColor = if ($on) { $Theme.AccentDim } else { $Theme.Panel }
        $b.ForeColor = if ($on) { $Theme.Text } elseif ($b.Tag.Text -match '\(!\)') { $Theme.Warn } else { $Theme.Muted }
    }
}
foreach ($pg in $tabs.TabPages) {
    $b = New-Object System.Windows.Forms.Button
    $b.Tag = $pg
    $b.Text = $pg.Text
    $b.AutoSize = $true
    $b.AutoSizeMode = 'GrowAndShrink'
    $b.MinimumSize = New-Object System.Drawing.Size(0, 34)
    $b.Margin = New-Object System.Windows.Forms.Padding(0, 0, 4, 0)
    $b.TextAlign = 'MiddleCenter'
    $b.Padding = New-Object System.Windows.Forms.Padding(8, 0, 8, 0)
    $b.FlatStyle = 'Flat'
    $b.FlatAppearance.BorderSize = 0
    $b.FlatAppearance.MouseOverBackColor = $Theme.FieldHover
    $b.Font = New-Object System.Drawing.Font('Segoe UI', 10)
    $b.Add_Click({ $tabs.SelectedTab = $this.Tag })
    $sidebar.Controls.Add($b)
}
$tabs.Add_SelectedIndexChanged({ Update-Sidebar; try { Invoke-L10n $tabs.SelectedTab } catch { } })

# ================= the skin =================
# Every control of the pages in the launcher's colours, and a clear mark on the one that
# has focus (keyboard and pad): an accent border on a button, an accent field behind the rest, scrolled
# into view.
$script:focusRestore = @{}
function Get-ScrollParent($c) {
    for ($p = $c.Parent; $p; $p = $p.Parent) { if ($p -is [System.Windows.Forms.ScrollableControl] -and $p.AutoScroll) { return $p } }
    $null
}
function Add-FocusMark($c) {
    $c.Add_Enter({
        $me = $this
        if ($me -is [System.Windows.Forms.Button]) {
            $script:focusRestore[$me] = @($me.FlatAppearance.BorderColor, $me.FlatAppearance.BorderSize)
            $me.FlatAppearance.BorderColor = $Theme.Accent
            $me.FlatAppearance.BorderSize = 2
        } else {
            $script:focusRestore[$me] = $me.BackColor
            $me.BackColor = $Theme.Focus
        }
        $sp = Get-ScrollParent $me
        if ($sp) { $sp.ScrollControlIntoView($me) }
    })
    $c.Add_Leave({
        $me = $this
        if (-not $script:focusRestore.ContainsKey($me)) { return }
        $was = $script:focusRestore[$me]
        if ($me -is [System.Windows.Forms.Button]) { $me.FlatAppearance.BorderColor = $was[0]; $me.FlatAppearance.BorderSize = $was[1] }
        else { $me.BackColor = $was }
        $script:focusRestore.Remove($me)
    })
}
# The Controls tab's DualSense rows were made before this function: they get their mark now.
foreach ($cb in $keysDs.Rows.Values) { Add-FocusMark $cb }
function Set-Skin($parent) {
    foreach ($c in $parent.Controls) {
        switch ($c.GetType().Name) {
            'ComboBox' { $c.FlatStyle = 'Flat'; $c.BackColor = $Theme.Field; $c.ForeColor = $Theme.Text; Add-FocusMark $c }
            'TextBox' {
                # The environment box keeps its own colours (near black, white text) and is not
                # recoloured on focus, so what is typed and selected stays readable.
                if ($c -eq $envBox) { continue }
                $c.BorderStyle = 'FixedSingle'; $c.BackColor = $Theme.Field; $c.ForeColor = $Theme.Text; Add-FocusMark $c
            }
            'NumericUpDown' { $c.BorderStyle = 'FixedSingle'; $c.BackColor = $Theme.Field; $c.ForeColor = $Theme.Text; Add-FocusMark $c }
            'CheckBox' { $c.FlatStyle = 'Flat'; $c.ForeColor = $Theme.Text; Add-FocusMark $c }
            'RadioButton' { $c.FlatStyle = 'Flat'; $c.ForeColor = $Theme.Text; Add-FocusMark $c }
            'Button' {
                if ($c.Parent -ne $sidebar -and $c.Parent -ne $footLeft -and $c.Parent -ne $footRight) {
                    $c.FlatStyle = 'Flat'
                    $c.BackColor = $Theme.Field
                    $c.ForeColor = $Theme.Text
                    $c.FlatAppearance.BorderColor = $Theme.Border
                    $c.FlatAppearance.MouseOverBackColor = $Theme.FieldHover
                }
                Add-FocusMark $c
            }
            'DataGridView' { Add-FocusMark $c }
        }
        if ($c.Controls.Count -gt 0) { Set-Skin $c }
    }
}

# ================= launcher presets =================
# bin\presets\launcher\<name>.ini: every setting at once. Lines, in order:
#   launcher.* = default      every option of options.ini at its default (a fresh options.ini)
#   game.* = default          every row of the game's settings at the game's own value, where it has one
#   bindings.preset = <name>  the keys of bin\presets\<name>.ini (default or classic)
#   launcher.<key> = value    one option (_console: x or s)
#   bindings.<row> = keys     one row of the Controls tab, or one of its settings (Sensitivity, SprintMode...)
#   <key> = value             one row of the game's settings (as the visual presets)
# A preset saved here is named by the date, dd-MM-yyyy ("07-12-2026"; a second one that day "07-12-2026 (2)").
$launcherPresetDir = Join-Path $presetDir 'launcher'
# Your own presets: presets\ in the install's folder, beside data\ and controls\, which an update leaves as they are
# (bin\ is replaced by it; 12 Dec). bin\presets\launcher keeps the ones the launcher brings. Presets saved in bin\
# by earlier builds are moved here once.
$userPresetDir = Join-Path $Root 'presets'
$builtInLauncherPresets = @('High End PC', 'PS5 Pro', 'XSX', 'Series S', 'Low-End (6 GB)', 'Default')
try {
    # Recover any built-in preset previously migrated into user storage before it joined $builtInLauncherPresets.
    if (Test-Path -LiteralPath $userPresetDir) {
        foreach ($bn in $builtInLauncherPresets) {
            $packaged = Join-Path $launcherPresetDir "$bn.ini"
            $migrated = Join-Path $userPresetDir "$bn.ini"
            if (-not (Test-Path -LiteralPath $packaged) -and (Test-Path -LiteralPath $migrated)) {
                New-Item -ItemType Directory -Force $launcherPresetDir | Out-Null
                Move-Item -LiteralPath $migrated -Destination $packaged -ErrorAction SilentlyContinue
            }
        }
    }
    if (Test-Path -LiteralPath $launcherPresetDir) {
        foreach ($old in @(Get-ChildItem -LiteralPath $launcherPresetDir -Filter *.ini | Where-Object { $_.BaseName -notin $builtInLauncherPresets })) {
            New-Item -ItemType Directory -Force $userPresetDir | Out-Null
            $to = Join-Path $userPresetDir $old.Name
            if (-not (Test-Path -LiteralPath $to)) { Move-Item -LiteralPath $old.FullName -Destination $to }
        }
    }
} catch { }
# Every preset's name: the launcher's and yours (before Update-LauncherPresetList, which the footer runs at once).
function Get-LauncherPresetNames {
    $names = [System.Collections.Generic.List[string]]::new()
    foreach ($d in $launcherPresetDir, $userPresetDir) {
        if (Test-Path -LiteralPath $d) { foreach ($f in Get-ChildItem -LiteralPath $d -Filter *.ini) { if (-not $names.Contains($f.BaseName)) { $names.Add($f.BaseName) } } }
    }
    $hero = @('High End PC', 'PS5 Pro', 'XSX', 'Series S', 'Low-End (6 GB)', 'Default')
    $ordered = [System.Collections.Generic.List[string]]::new()
    foreach ($h in $hero) { if ($names.Contains($h)) { $ordered.Add($h) } }
    foreach ($n in @($names | Sort-Object)) { if (-not $ordered.Contains($n)) { $ordered.Add($n) } }
    @($ordered)
}
# A preset's file: yours, else one the launcher brings.
function Get-PresetFile([string]$name) {
    $mine = Join-Path $userPresetDir "$name.ini"
    if (Test-Path -LiteralPath $mine) { $mine } else { Join-Path $launcherPresetDir "$name.ini" }
}
function Set-ChoiceValue([string]$key, [string]$v) {
    $c = $choices[$key]
    for ($i = 0; $i -lt $c.Tag.Count; $i++) { if ($c.Tag[$i][1] -eq $v) { $c.SelectedIndex = $i; return } }
    # One custom entry, replaced each time (a slider's drag gave one a step).
    for ($i = 0; $i -lt $c.Tag.Count; $i++) { if ($c.Tag[$i].Count -gt 2 -and $c.Tag[$i][2] -eq 'custom') { $c.Tag[$i] = @("Custom: $v", $v, 'custom'); $c.Items[$i] = "Custom: $v"; $c.SelectedIndex = $i; return } }
    $c.Tag.Add(@("Custom: $v", $v, 'custom')); [void]$c.Items.Add("Custom: $v"); $c.SelectedIndex = $c.Items.Count - 1
}
function Use-LauncherPreset([string]$file, [switch]$NoKeys, [switch]$ResetAll) {
    $script:wzAutoConsole = $false
    $script:userSupersededPreset = $true
    $script:loadingPreset = $true
    try { Use-LauncherPresetLines $file -NoKeys:$NoKeys -ResetAll:$ResetAll } finally { $script:loadingPreset = $false }
}
function Use-LauncherPresetLines([string]$file, [switch]$NoKeys, [switch]$ResetAll) {
    $keys = $null; $bindPreset = $null; $bindRows = $false
    $presetLauncherRes = $null; $presetGameRes = $null
    $savedLauncherRes = if ($choices.Contains('resolution')) { Get-Choice 'resolution' }
    $savedGameRes = if ($gameChoices.Contains('resolution')) { Get-GameChoice 'resolution' }
    foreach ($line in [IO.File]::ReadAllLines($file)) {
        $t = ($line -replace '^\s*;.*$', '').Trim()
        if ($t -cnotmatch '^([A-Za-z0-9_.*]+( [A-Za-z0-9_]+)?)\s*=\s*(.*?)\s*$') { continue }
        $k = $Matches[1]; $v = $Matches[3]
        if ($k -eq 'launcher.*') {
            foreach ($ck in @($choices.Keys)) {
                if ($ck -eq 'low_memory' -and -not $ResetAll) { continue }
                if ($choiceDefaults.ContainsKey($ck)) { Set-ChoiceValue $ck $choiceDefaults[$ck] }
            }
            continue
        }
        if ($k -eq 'game.*') {
            foreach ($gk in @($gameChoices.Keys)) { if ($gk -notin $presetRows -and @($gameChoices[$gk].Tag | Where-Object { $_[1] -eq 'default' }).Count) { Set-GameChoice $gk 'default' } }
            continue
        }
        # -NoKeys leaves the player's bindings in place.
        if ($NoKeys -and $k -like 'bindings.*') { continue }
        if ($k -eq 'bindings.preset') {
            $pf = Join-Path $presetDir "$v.ini"
            if (Test-Path -LiteralPath $pf) { $keys = Read-Bindings $pf; $bindPreset = $v }
            continue
        }
        if ($k -like 'bindings.*') {
            $bindRows = $true
            if ($null -eq $keys) { $keys = Read-Bindings $bindFile }
            $keys[$k.Substring(9)] = $v
            continue
        }
        if ($k -like 'launcher.*') {
            $ck = $k.Substring(9)
            if ($ck -eq 'resolution') { $presetLauncherRes = $v }
            if ($choices.Contains($ck)) { Set-ChoiceValue $ck $v }
            continue
        }
        if ($k -eq 'resolution') { $presetGameRes = $v }
        if ($gameChoices.Contains($k) -and $k -notin $presetRows) { Set-GameChoice $k $v }
    }
    # When a preset sets the same concrete resolution on both launcher and game (e.g. High End PC 3840x2160),
    # keep launcher.resolution at 'default' so settings.ini owns it and F10 resolution changes remain effective (#45).
    if ($presetGameRes -and $presetLauncherRes -and $presetLauncherRes -ne 'monitor' -and $presetLauncherRes -ieq $presetGameRes -and $choices.Contains('resolution')) {
        Set-ChoiceValue 'resolution' 'default'
    } elseif ($presetLauncherRes -eq 'monitor' -and $presetGameRes -eq 'default') {
        # Monitor-native presets fill an unset resolution and leave explicit sizes in control.
        if ($savedGameRes -match '^\d+x\d+$') { Set-GameChoice 'resolution' $savedGameRes }
        if ($savedLauncherRes -match '^\d+x\d+$') { Set-ChoiceValue 'resolution' $savedLauncherRes }
        elseif ($savedGameRes -match '^\d+x\d+$' -and $savedLauncherRes -ne 'monitor' -and $choices.Contains('resolution')) {
            Set-ChoiceValue 'resolution' 'default'
        }
    }
    if ($null -ne $keys) {
        # The keys a launcher preset brings are the launcher default it names, or keys of their own (not
        # written into a controls preset of yours).
        $script:ctlLoading = $true
        try { Set-BindingsView $keys } finally { $script:ctlLoading = $false }
        $bn = @($ctlBuiltIn.Keys | Where-Object { $ctlBuiltIn[$_] -eq $bindPreset })
        Set-ControlPresetActive $(if ($bn.Count -and -not $bindRows) { $bn[0] } else { '' })
    }
    Sync-MakerPicks
    Update-Ultra
    $script:presetGameRows = $true
}
# -Path: written there instead (an export); -NoGame, -NoLauncher, -NoKeys: that part left out (the preset then leaves
# it as it is where it is loaded).
function Save-LauncherPreset([string]$name, [string]$Path = '', [switch]$NoGame, [switch]$NoLauncher, [switch]$NoKeys) {
    $grid.EndEdit() | Out-Null
    if (-not $Path) { New-Item -ItemType Directory -Force $userPresetDir | Out-Null; $Path = Join-Path $userPresetDir "$name.ini" }
    $out = [System.Collections.Generic.List[string]]::new()
    $parts = @($(if (-not $NoGame) { 'the game''s settings' }), $(if (-not $NoLauncher) { 'the launcher''s options' }), $(if (-not $NoKeys) { 'the keys' })) | Where-Object { $_ }
    $out.Add("; velo preset '$name', $(Get-Date -Format 'yyyy-MM-dd HH:mm'): $($parts -join ', ').")
    if (-not $NoLauncher) {
        $out.Add('launcher.* = default')
        foreach ($k in $choices.Keys) { $out.Add("launcher.$k = $(Get-Choice $k)") }
    }
    if (-not $NoGame) {
        $out.Add('game.* = default')
        foreach ($k in $gameChoices.Keys) { if ($k -notin $presetRows) { $out.Add("$k = $(Get-GameChoice $k)") } }
    }
    if ($NoKeys) { [IO.File]::WriteAllLines($Path, $out); return }
    $out.Add("bindings._scheme = $(Get-Scheme)")
    $out.Add('bindings.Sensitivity = ' + $nSens.Value.ToString([Globalization.CultureInfo]::InvariantCulture))
    if ($tAim.Text.Trim()) { $out.Add("bindings.AimSensitivity = $($tAim.Text.Trim())") }
    $out.Add('bindings.InvertY = ' + $(if ($kInvert.Checked) { 'on' } else { 'off' }))
    $out.Add('bindings.NativeAim = ' + $(if ($kNative.Checked) { 'on' } else { 'off' }))
    $out.Add('bindings.MenuMouse = ' + $(if ($kMenu.Checked) { 'on' } else { 'off' }))
    foreach ($r in $rows) { $out.Add("bindings.$($r[0]) = $(Get-GridKeys $r[0])") }
    [IO.File]::WriteAllLines($Path, $out)
}
$lpLabel = New-Object System.Windows.Forms.Label
$lpLabel.Text = 'Preset'
$lpLabel.AutoSize = $false
$lpLabel.Size = New-Object System.Drawing.Size(50, 38)
$lpLabel.TextAlign = 'MiddleRight'
$lpLabel.ForeColor = $Theme.Muted
$lpLabel.Margin = New-Object System.Windows.Forms.Padding(10, 0, 2, 0)
$footLeft.Controls.Add($lpLabel)
$lp = New-Object System.Windows.Forms.ComboBox
$lp.DropDownStyle = 'DropDownList'
$lp.Size = New-Object System.Drawing.Size(190, 24)
$lp.Margin = New-Object System.Windows.Forms.Padding(2, 8, 4, 0)
$lp.FlatStyle = 'Flat'
$lp.BackColor = $Theme.Field
$lp.ForeColor = $Theme.Text
$footLeft.Controls.Add($lp)
Add-FocusMark $lp
$tips.SetToolTip($lp, 'Every tab at once: the launcher''s options, the game''s settings (F10) and your keys, saved as soon as it loads. "Default" puts everything back to the game''s and the launcher''s own values.')
function Update-LauncherPresetList {
    $lp.Items.Clear(); [void]$lp.Items.Add('(load a preset)')
    foreach ($n in Get-LauncherPresetNames) { [void]$lp.Items.Add($n) }
    $lp.SelectedIndex = 0
}
Update-LauncherPresetList
if (Get-Command Update-VisualList -ErrorAction SilentlyContinue) { Update-VisualList }
$lp.Add_SelectedIndexChanged({
    if ($lp.SelectedIndex -le 0) { return }
    $name = [string]$lp.SelectedItem
    try { Use-LauncherPreset (Get-PresetFile $name) }
    catch { Set-SaveState "Preset ${name}: $($_.Exception.Message)" $true; $lp.SelectedIndex = 0; return }
    $lp.SelectedIndex = 0
    Request-Save
    Set-SaveState "'$name' loaded on every tab; saving..."
})
# The footer calls this only after the user confirms Reset all.
function Invoke-ResetAll {
    $file = Join-Path $launcherPresetDir 'Default.ini'
    try { Use-LauncherPreset $file -ResetAll } catch { Set-SaveState "Reset: $($_.Exception.Message)" $true; return }
    if ($gameChoices.Contains('frame_rate')) { Set-GameChoice 'frame_rate' 'unlimited' }
    if ($gameChoices.Contains('desired_fps')) { Set-GameChoice 'desired_fps' '30' }
    $lp.SelectedIndex = 0
    if ($vp) { $vp.SelectedIndex = 0 }
    Request-Save
    Set-SaveState 'Every setting reset to its default; saving...'
}
New-FooterButton 'Reset all' 80 $footLeft {
    $q = [System.Windows.Forms.MessageBox]::Show("Reset every setting to its default?`r`n`r`nEvery launcher option, the game's settings (F10) and your keys go back to their defaults. Your saves, mods and the shader cache stay. (To keep the current settings, press No and use Save preset first.)", 'Reset all settings', 'YesNo', 'Warning')
    if ($q -ne 'Yes') { return }
    Invoke-ResetAll
} | Out-Null
New-FooterButton 'Presets...' 100 $footLeft { Show-PresetManager } | Out-Null
New-FooterButton 'Save preset' 110 $footLeft {
    # Named by today's date (dd-MM-yyyy); a second one the same day gets (2), (3) and so on.
    $day = Get-Date -Format 'dd-MM-yyyy'
    $name = $day
    for ($n = 2; Test-Path -LiteralPath (Join-Path $userPresetDir "$name.ini"); $n++) { $name = "$day ($n)" }
    try { Save-LauncherPreset $name; Update-LauncherPresetList; if (Get-Command Update-VisualList -ErrorAction SilentlyContinue) { Update-VisualList }; Set-SaveState "Preset saved as $name (presets\$name.ini)" }
    catch { Set-SaveState "Preset: $($_.Exception.Message)" $true }
} | Out-Null

# ================= the preset manager =================
# Every-tab presets (bin\presets\launcher\<name>.ini, the lines above) managed in one window: load, save the
# current settings under a name, rename, delete, and export to / import from a file anywhere, to share them. An
# export can leave out the keys or the launcher options (a graphics-only preset for someone else's PC). Opened
# from the wizard (every page) and from All options' footer (12 Dec, the user's).
# The presets the package brings ($builtInLauncherPresets, bin\presets\launcher): not renamed or deleted here (Default
# is Reset all's). Yours are in presets\ ($userPresetDir).
function Test-PresetName([string]$name) {
    $name -and $name.Trim() -eq $name -and $name.IndexOfAny([IO.Path]::GetInvalidFileNameChars()) -lt 0 -and $name.Length -le 80
}
# The lines of a preset file that a preset takes (the keys Use-LauncherPresetLines reads): how many of each kind.
function Measure-PresetFile([string]$file) {
    $n = [ordered]@{ launcher = 0; game = 0; keys = 0 }
    foreach ($line in [IO.File]::ReadAllLines($file)) {
        $t = ($line -replace '^\s*;.*$', '').Trim()
        if ($t -cnotmatch '^([A-Za-z0-9_.*]+( [A-Za-z0-9_]+)?)\s*=\s*(.*?)\s*$') { continue }
        $k = $Matches[1]
        if ($k -like 'launcher.*') { $n.launcher++ } elseif ($k -like 'bindings.*') { $n.keys++ } elseif ($k -ne 'game.*') { $n.game++ }
    }
    $n
}
function Read-PresetName([string]$title, [string]$suggest) {
    Add-Type -AssemblyName Microsoft.VisualBasic
    while ($true) {
        $name = ([string][Microsoft.VisualBasic.Interaction]::InputBox('A name for the preset (kept as presets\<name>.ini in this install, which updates leave alone).', $title, $suggest)).Trim()
        if (-not $name) { return $null }
        if (-not (Test-PresetName $name)) { [void][System.Windows.Forms.MessageBox]::Show("'$name' can't be a preset's name (no \ / : * ? "" < > |).", $title); $suggest = $name; continue }
        if ($name -in $builtInLauncherPresets) { [void][System.Windows.Forms.MessageBox]::Show("'$name' is one of the presets the launcher brings: choose another name.", $title); $suggest = "$name 2"; continue }
        return $name
    }
}
function Show-PresetManager {
    $f = New-Object System.Windows.Forms.Form
    $f.Text = 'Presets'
    $f.StartPosition = 'CenterParent'
    $f.FormBorderStyle = 'FixedDialog'; $f.MaximizeBox = $false; $f.MinimizeBox = $false
    $f.ClientSize = New-Object System.Drawing.Size(720, 470)
    $f.BackColor = $Theme.Back; $f.ForeColor = $Theme.Text
    $f.Font = New-Object System.Drawing.Font('Segoe UI', 10)
    $intro = New-Object System.Windows.Forms.Label
    $intro.Text = 'A preset holds every setting at once: the launcher''s options, the game''s settings (F10) and your keys. Load one, save yours, or export it to a file to share (and import one someone shared).'
    $intro.Location = New-Object System.Drawing.Point(16, 12); $intro.Size = New-Object System.Drawing.Size(690, 44); $intro.ForeColor = $Theme.Muted
    $f.Controls.Add($intro)
    $list = New-Object System.Windows.Forms.ListBox
    $list.Location = New-Object System.Drawing.Point(16, 62); $list.Size = New-Object System.Drawing.Size(420, 330)
    $list.BackColor = $Theme.Field; $list.ForeColor = $Theme.Text; $list.BorderStyle = 'FixedSingle'
    $f.Controls.Add($list)
    $info = New-Object System.Windows.Forms.Label
    $info.Location = New-Object System.Drawing.Point(16, 400); $info.Size = New-Object System.Drawing.Size(690, 58); $info.ForeColor = $Theme.Muted
    $f.Controls.Add($info)
    $fill = {
        param([string]$select)
        $list.Items.Clear()
        foreach ($n in Get-LauncherPresetNames) { [void]$list.Items.Add($n) }
        if ($select -and $list.Items.Contains($select)) { $list.SelectedItem = $select } elseif ($list.Items.Count) { $list.SelectedIndex = 0 }
    }
    $picked = { if ($list.SelectedIndex -ge 0) { [string]$list.SelectedItem } else { $null } }
    $by = 62
    $btn = {
        param([string]$text, [scriptblock]$click)
        $b = New-Object System.Windows.Forms.Button
        $b.Text = $text; $b.Location = New-Object System.Drawing.Point(452, $script:pmY); $b.Size = New-Object System.Drawing.Size(252, 36)
        $b.FlatStyle = 'Flat'; $b.FlatAppearance.BorderColor = $Theme.Border; $b.FlatAppearance.MouseOverBackColor = $Theme.FieldHover
        $b.BackColor = $Theme.Field; $b.ForeColor = $Theme.Text
        $b.Add_Click($click)
        $f.Controls.Add($b); $script:pmY += 42
        $b
    }
    $script:pmY = $by
    $bLoad = & $btn 'Load (every tab)' {
        $n = & $picked; if (-not $n) { return }
        if ([System.Windows.Forms.MessageBox]::Show("Load '$n'? Every setting it holds replaces yours (save yours first to keep them).", 'Presets', 'YesNo') -ne 'Yes') { return }
        try { Use-LauncherPreset (Get-PresetFile $n) } catch { [void][System.Windows.Forms.MessageBox]::Show("Not loaded: $($_.Exception.Message)", 'Presets'); return }
        $saveTimer.Stop(); [void](Save-Choices)
        if ($wizard -and $wizard.Visible -and (Get-Command Update-WizardStep -ErrorAction SilentlyContinue)) { Update-WizardStep }
        Set-SaveState "'$n' loaded on every tab and saved"
        $info.Text = "'$n' loaded and saved."
    }
    & $btn 'Save my settings as a preset...' {
        $n = Read-PresetName 'Save preset' (Get-Date -Format 'dd-MM-yyyy')
        if (-not $n) { return }
        if ((Test-Path -LiteralPath (Join-Path $userPresetDir "$n.ini")) -and [System.Windows.Forms.MessageBox]::Show("Replace the preset '$n' with your settings?", 'Presets', 'YesNo') -ne 'Yes') { return }
        try { Save-LauncherPreset $n } catch { [void][System.Windows.Forms.MessageBox]::Show("Not saved: $($_.Exception.Message)", 'Presets'); return }
        & $fill $n; Update-LauncherPresetList; if (Get-Command Update-VisualList -ErrorAction SilentlyContinue) { Update-VisualList }
        $info.Text = "Saved as '$n'."
    } | Out-Null
    & $btn 'Rename...' {
        $n = & $picked; if (-not $n) { return }
        if ($n -in $builtInLauncherPresets) { $info.Text = "'$n' comes with the launcher: it can't be renamed (save it under another name instead)."; return }
        $to = Read-PresetName 'Rename preset' $n
        if (-not $to -or $to -eq $n) { return }
        if (Test-Path -LiteralPath (Join-Path $userPresetDir "$to.ini")) { $info.Text = "There is a preset called '$to' already."; return }
        try { Rename-Item -LiteralPath (Join-Path $userPresetDir "$n.ini") -NewName "$to.ini" } catch { $info.Text = "Not renamed: $($_.Exception.Message)"; return }
        & $fill $to; Update-LauncherPresetList; if (Get-Command Update-VisualList -ErrorAction SilentlyContinue) { Update-VisualList }
        $info.Text = "Renamed to '$to'."
    } | Out-Null
    & $btn 'Delete' {
        $n = & $picked; if (-not $n) { return }
        if ($n -in $builtInLauncherPresets) { $info.Text = "'$n' comes with the launcher: it can't be deleted."; return }
        if ([System.Windows.Forms.MessageBox]::Show("Delete the preset '$n'? This can't be undone (export it first to keep a copy).", 'Presets', 'YesNo', 'Warning') -ne 'Yes') { return }
        try { Remove-Item -LiteralPath (Join-Path $userPresetDir "$n.ini") } catch { $info.Text = "Not deleted: $($_.Exception.Message)"; return }
        & $fill $null; Update-LauncherPresetList; if (Get-Command Update-VisualList -ErrorAction SilentlyContinue) { Update-VisualList }
        $info.Text = "'$n' deleted."
    } | Out-Null
    $script:pmY += 10
    & $btn 'Import from a file...' {
        $d = New-Object System.Windows.Forms.OpenFileDialog
        $d.Filter = 'velo preset (*.ini)|*.ini|All files (*.*)|*.*'; $d.Title = 'Import a preset'
        if ($d.ShowDialog($f) -ne 'OK') { return }
        try {
            if ((Get-Item -LiteralPath $d.FileName).Length -gt 1MB) { throw 'the file is too big for a preset' }
            $m = Measure-PresetFile $d.FileName
            if (($m.launcher + $m.game + $m.keys) -eq 0) { throw 'no settings in it (not a velo preset?)' }
            $suggest = [IO.Path]::GetFileNameWithoutExtension($d.FileName)
            if (-not (Test-PresetName $suggest) -or $suggest -in $builtInLauncherPresets) { $suggest = 'Imported' }
            $n = Read-PresetName 'Import preset' $suggest
            if (-not $n) { return }
            $to = Join-Path $userPresetDir "$n.ini"
            if ((Test-Path -LiteralPath $to) -and [System.Windows.Forms.MessageBox]::Show("Replace the preset '$n' with the imported one?", 'Presets', 'YesNo') -ne 'Yes') { return }
            New-Item -ItemType Directory -Force $userPresetDir | Out-Null
            Copy-Item -LiteralPath $d.FileName -Destination $to -Force
            & $fill $n; Update-LauncherPresetList
            $info.Text = "Imported as '$n': $($m.game) game settings, $($m.launcher) launcher options, $($m.keys) key rows. Nothing changes until you Load it."
        } catch { $info.Text = "Not imported: $($_.Exception.Message)" }
    } | Out-Null
    & $btn 'Export to a file...' {
        $n = & $picked
        # What to put in it: the selected preset as it is, or your settings now, and which parts.
        $q = New-Object System.Windows.Forms.Form
        $q.Text = 'Export a preset'; $q.StartPosition = 'CenterParent'; $q.FormBorderStyle = 'FixedDialog'; $q.MaximizeBox = $false; $q.MinimizeBox = $false
        $q.ClientSize = New-Object System.Drawing.Size(460, 250); $q.BackColor = $Theme.Back; $q.ForeColor = $Theme.Text; $q.Font = $f.Font
        $rNow = New-Object System.Windows.Forms.RadioButton; $rNow.Text = 'My settings now'; $rNow.Location = New-Object System.Drawing.Point(16, 14); $rNow.AutoSize = $true; $rNow.Checked = $true
        $rSel = New-Object System.Windows.Forms.RadioButton; $rSel.Text = $(if ($n) { "The preset '$n' as it is" } else { '(no preset selected)' }); $rSel.Location = New-Object System.Drawing.Point(16, 40); $rSel.AutoSize = $true; $rSel.Enabled = [bool]$n
        $cGame = New-Object System.Windows.Forms.CheckBox; $cGame.Text = 'The game''s settings (graphics, F10)'; $cGame.Location = New-Object System.Drawing.Point(36, 76); $cGame.AutoSize = $true; $cGame.Checked = $true
        $cLaunch = New-Object System.Windows.Forms.CheckBox; $cLaunch.Text = 'The launcher''s options'; $cLaunch.Location = New-Object System.Drawing.Point(36, 102); $cLaunch.AutoSize = $true; $cLaunch.Checked = $true
        $cKeys = New-Object System.Windows.Forms.CheckBox; $cKeys.Text = 'My keys and mouse settings'; $cKeys.Location = New-Object System.Drawing.Point(36, 128); $cKeys.AutoSize = $true; $cKeys.Checked = $true
        foreach ($c in $cGame, $cLaunch, $cKeys) { $c.ForeColor = $Theme.Text }
        $rSel.Add_CheckedChanged({ foreach ($c in $cGame, $cLaunch, $cKeys) { $c.Enabled = -not $rSel.Checked } })
        $ok = New-Object System.Windows.Forms.Button; $ok.Text = 'Export...'; $ok.Location = New-Object System.Drawing.Point(230, 196); $ok.Size = New-Object System.Drawing.Size(110, 34); $ok.DialogResult = 'OK'
        $no = New-Object System.Windows.Forms.Button; $no.Text = 'Cancel'; $no.Location = New-Object System.Drawing.Point(346, 196); $no.Size = New-Object System.Drawing.Size(100, 34); $no.DialogResult = 'Cancel'
        foreach ($b in $ok, $no) { $b.FlatStyle = 'Flat'; $b.FlatAppearance.BorderColor = $Theme.Border; $b.BackColor = $Theme.Field; $b.ForeColor = $Theme.Text }
        $q.Controls.AddRange(@($rNow, $rSel, $cGame, $cLaunch, $cKeys, $ok, $no)); $q.AcceptButton = $ok; $q.CancelButton = $no
        if ($q.ShowDialog($f) -ne 'OK') { return }
        if ($rNow.Checked -and -not ($cGame.Checked -or $cLaunch.Checked -or $cKeys.Checked)) { $info.Text = 'Nothing to export: tick at least one part.'; return }
        $d = New-Object System.Windows.Forms.SaveFileDialog
        $d.Filter = 'velo preset (*.ini)|*.ini'; $d.Title = 'Export a preset'
        $d.FileName = $(if ($rSel.Checked) { "$n.ini" } else { "velo preset $(Get-Date -Format 'dd-MM-yyyy').ini" })
        if ($d.ShowDialog($f) -ne 'OK') { return }
        try {
            if ($rSel.Checked) { Copy-Item -LiteralPath (Get-PresetFile $n) -Destination $d.FileName -Force }
            else { Save-LauncherPreset ([IO.Path]::GetFileNameWithoutExtension($d.FileName)) -Path $d.FileName -NoGame:(-not $cGame.Checked) -NoLauncher:(-not $cLaunch.Checked) -NoKeys:(-not $cKeys.Checked) }
            $info.Text = "Exported to $($d.FileName)"
        } catch { $info.Text = "Not exported: $($_.Exception.Message)" }
    } | Out-Null
    $script:pmY = 418
    $close = New-Object System.Windows.Forms.Button
    $close.Text = 'Close'; $close.Location = New-Object System.Drawing.Point(604, 424); $close.Size = New-Object System.Drawing.Size(100, 34); $close.DialogResult = 'Cancel'
    $close.FlatStyle = 'Flat'; $close.FlatAppearance.BorderColor = $Theme.Border; $close.BackColor = $Theme.Field; $close.ForeColor = $Theme.Text
    $f.Controls.Add($close); $f.CancelButton = $close
    $info.Size = New-Object System.Drawing.Size(580, 58)
    $list.Add_SelectedIndexChanged({
        $n = & $picked; if (-not $n) { $info.Text = ''; return }
        try {
            $m = Measure-PresetFile (Get-PresetFile $n)
            $info.Text = "'$n': $($m.game) game settings, $($m.launcher) launcher options, $($m.keys) key rows" + $(if ($n -in $builtInLauncherPresets) { ' (comes with the launcher)' } else { '' }) + '.'
        } catch { $info.Text = '' }
    })
    $list.Add_DoubleClick({ $bLoad.PerformClick() })
    & $fill $null
    [void]$f.ShowDialog($form)
    $f.Dispose()
}

# ================= the setup guide =================
# Walks through the pages that matter for this PC's card, in order, saying what to look at on each, then
# to Start. Shown by itself at the first start of the launcher (until guide.done is written), and by the
# Setup guide button. It sits in a bar under the page; LB / RB (Ctrl+Tab) move through its steps.
$makerStep = @{
    nvidia = @('NVIDIA', 'Upscaler: DLSS (or DLAA, or DLSS-RR for Ray Reconstruction). Frame generator: DLSS, or Skodar for fewer HUD smears. Reflex on with frame generation. RTX 40 with DLSS as the generator: Streamline on, then the 3x/4x unlock. DLSS 5 is known to be buggy: leave it off. Skodar replaces the Streamline option (it loads Streamline itself).')
    amd = @('AMD', 'Upscaler and frame generator: FSR. If an RX 9000 goes black with frame generation, set the FSR version to 3.1. The crash fixes are for crashes only: RX 6000 world or cutscene crashes, RX 9000 mission crashes; leave them at Default otherwise.')
    intel = @('Intel', 'XeSS frame generation (2x to 4x) runs on any card; for upscaling use FSR (AMD tab). Intel CPUs with E-cores that stutter: CPU cores = Free on the Performance tab.')
}
function Get-GuideSteps {
    $s = [System.Collections.Generic.List[object]]::new()
    $s.Add(@('Setup', 'Choose the game''s folder (the one with MicrosoftGame.config) and press Use this folder. NVIDIA: Set shader heap once. (velo.exe is put on the high-performance GPU by itself.) Under Start: Series X for cards with 12 GB or more, Series S for 8 GB; skip the intro if you like. To start from a preset, choose one in Preset (bottom bar). Every change is saved as you make it.'))
    # A question, answered with its own buttons in the guide's bar (the third element marks it).
    $s.Add(@('Input', 'How will you play? Controller: the game''s own pad controls (a PlayStation pad gets its adaptive triggers, haptics and light bar). Mouse and keyboard: velo''s native mouse and keyboard, keys on the Controls tab. Either can be changed here later.', 'input'))
    $s.Add(@('Game', 'Sharpening, vibrance, the aim vignette and lens flare are to taste. The upscaling rows (render size, sharpening, frame generation) apply whichever card''s upscaler runs. (The weather fix is always on.) Optional: place .dll / .asi plugins in the mods\ folder.'))
    $s.Add(@('Display', 'Monitor and output resolution (ultrawide sizes need the Series X). Borderless for quick alt-tab. Frame cap: Auto keeps G-Sync/FreeSync on. HDR10 only with Windows'' HDR on; then the tone mapper (RenoDRT) and peak brightness.'))
    $makers = if ($mine) { @($mine) } else { @('nvidia', 'amd', 'intel') }
    foreach ($m in $makers) { $s.Add($makerStep[$m]) }
    $s.Add(@('In-game (F10)', 'A visual preset or All quality options for a start, and the frame rate. Ray tracing above the console''s levels can show corruption: raise one row at a time. F10 changes all of these while you play.'))
    $s.Add(@('Performance', 'The defaults suit most PCs. 8 GB cards: a video memory limit (85%) and kept textures capped. Black materials: When a shader is late = Wait for it. Diagnostics is for tests and crash reports only.'))
    $s.Add(@('Controls', 'With mouse and keyboard on: choose the same control scheme as the game, Load the scheme''s keys, then Record any key you want changed. Look speed and sprint style are below the keys.'))
    $s.Add(@('', 'All set. Press Start (Series X), or Start (Series S) for an 8 GB card. Everything you changed is saved already. The first start builds every shader once (a few minutes). Setup guide (bottom bar) shows this guide again.'))
    , $s
}
$guideBar = New-Object System.Windows.Forms.Panel
$guideBar.Dock = 'Bottom'
$guideBar.Height = 72
$guideBar.BackColor = $Theme.AccentDim
$guideBar.Padding = New-Object System.Windows.Forms.Padding(12, 8, 12, 8)
$guideBar.Visible = $false
$content.Controls.Add($guideBar)
$guideButtons = New-Object System.Windows.Forms.FlowLayoutPanel
$guideButtons.Dock = 'Right'
$guideButtons.Width = 500
$guideButtons.FlowDirection = 'RightToLeft'
$guideButtons.WrapContents = $false
$guideButtons.Padding = New-Object System.Windows.Forms.Padding(0, 8, 0, 0)
$guideBar.Controls.Add($guideButtons)
$guideText = New-Object System.Windows.Forms.Label
$guideText.Dock = 'Fill'
$guideText.ForeColor = $Theme.Text
$guideText.TextAlign = 'MiddleLeft'
$guideBar.Controls.Add($guideText)
$guideText.BringToFront()
$gEnd = New-FooterButton 'Close guide' 100 $guideButtons { Stop-Guide }
$gNext = New-FooterButton 'Next' 100 $guideButtons { Move-Guide 1 }
# The input question's answers (shown in place of Next on that step).
$gKbm = New-FooterButton 'Mouse and keyboard' 150 $guideButtons { Set-GuideInput 'on' }
$gPad = New-FooterButton 'Controller' 110 $guideButtons { Set-GuideInput 'off' }
$gBack = New-FooterButton 'Back' 90 $guideButtons { Move-Guide -1 }
$gKbm.Visible = $false; $gPad.Visible = $false
# The answer: mouse and keyboard on or off (Input tab), and the Controls step kept only for mouse and keyboard.
function Set-GuideInput([string]$mouse) {
    Set-ChoiceValue 'kbm_controls' $mouse
    $keep = [System.Collections.Generic.List[object]]::new()
    foreach ($st in $script:guideSteps) { if ($mouse -eq 'on' -or $st[0] -ne 'Controls') { $keep.Add($st) } }
    $script:guideSteps = $keep
    Move-Guide 1
}
$script:guideSteps = $null; $script:guideAt = 0
function Show-GuideStep {
    $step = $script:guideSteps[$script:guideAt]
    $n = $script:guideSteps.Count
    $title = if ($step[0]) { $step[0] } else { 'Start' }
    $guideText.Text = "Step $($script:guideAt + 1) of ${n}: $title.  $($step[1])"
    if ($step[0]) { foreach ($pg in $tabs.TabPages) { $en = Get-EnText $pg; if ($en -eq $step[0] -or ($step[0] -eq 'Setup' -and $en -like 'Setup*')) { $tabs.SelectedTab = $pg } } }
    $gBack.Enabled = $script:guideAt -gt 0
    $gNext.Text = if ($script:guideAt -ge $n - 1) { 'Finish' } else { 'Next' }
    $ask = $step.Count -gt 2 -and $step[2] -eq 'input'
    $gKbm.Visible = $ask; $gPad.Visible = $ask; $gNext.Visible = -not $ask
}
function Move-Guide([int]$by) {
    if ($by -gt 0 -and $script:guideAt -ge $script:guideSteps.Count - 1) { Stop-Guide; [void](Get-StartButton).Focus(); return }
    $script:guideAt = [Math]::Max(0, $script:guideAt + $by)
    Show-GuideStep
    if ($gNext.Visible) { [void]$gNext.Focus() } else { [void]$gPad.Focus() }
}
function Start-Guide {
    if ($guideBar.Visible) { return }
    $script:guideSteps = Get-GuideSteps; $script:guideAt = 0
    $guideBar.Visible = $true
    Show-GuideStep
    [void]$gNext.Focus()
}
function Stop-Guide {
    if (-not $guideBar.Visible) { return }
    $guideBar.Visible = $false
    try { Set-Content -LiteralPath $guideDone -Value (Get-Date -Format 'yyyy-MM-dd HH:mm') -Encoding ascii } catch { }
}
New-FooterButton 'Tour' 70 $footLeft { Start-Guide } | Out-Null
# ================= scale: by the screen, and Ctrl+Plus / Ctrl+Minus =================
# Everything is laid out at 96 DPI. Sizes and positions scale with Control.Scale; fonts are in points,
# which Windows already draws at the screen's DPI (the window is DPI-aware), so they scale by the zoom
# alone.
$gfx = $form.CreateGraphics()
$dpiScale = $gfx.DpiX / 96.0
$gfx.Dispose()
$script:uiScale = 1.0
$script:fontScale = $dpiScale
function Set-FontScale($parent, [double]$r) {
    foreach ($c in $parent.Controls) {
        $f = $c.Font
        $c.Font = New-Object System.Drawing.Font($f.FontFamily, [single]($f.Size * $r), $f.Style)
        if ($c.Controls.Count -gt 0) { Set-FontScale $c $r }
    }
}
# (Every control's font made its own, from the font it shows now, before any scaling: a child that took
# its parent's would otherwise be scaled twice.)
function Set-OwnFonts($parent) { foreach ($c in $parent.Controls) { $c.Font = $c.Font; if ($c.Controls.Count -gt 0) { Set-OwnFonts $c } } }
function Set-UiScale([double]$k) {
    $k = [Math]::Max(0.7, [Math]::Min(4.0, $k))
    $rc = $k / $script:uiScale
    $rf = ($k / $dpiScale) / ($script:fontScale / $dpiScale)
    if ([Math]::Abs($rc - 1) -lt 0.005 -and [Math]::Abs($rf - 1) -lt 0.005) { return }
    $form.SuspendLayout()
    foreach ($pg in $tabs.TabPages) { $pg.AutoScrollPosition = New-Object System.Drawing.Point(0, 0) }
    foreach ($c in @($form.Controls)) { $c.Scale((New-Object System.Drawing.SizeF([single]$rc, [single]$rc))) }
    Set-FontScale $form $rf
    $form.ResumeLayout()
    $script:uiScale = $k
    $script:fontScale = $k
    $pad.Invalidate()
}
# The scale for this screen: its DPI, larger on a big screen at 100% (a 4K monitor), smaller where the
# window would not fit; then the player's zoom.
$screenArea = [System.Windows.Forms.Screen]::FromPoint([System.Windows.Forms.Cursor]::Position).WorkingArea
$designW = 1200 + 16; $designH = 790 + 40
$fitScale = [Math]::Min($screenArea.Width * 0.96 / $designW, $screenArea.Height * 0.94 / $designH)
$script:baseScale = [Math]::Max(0.8, [Math]::Min([Math]::Max($dpiScale, $screenArea.Height / 1250.0), $fitScale))
function Set-Zoom([double]$z) {
    $script:zoom = [Math]::Round([Math]::Min(2.0, [Math]::Max(0.6, $z)), 1)
    Set-UiScale ($script:baseScale * $script:zoom)
    try { Write-LauncherState } catch { }
    Set-SaveState ("Zoom {0:0}% (Ctrl+Plus, Ctrl+Minus, Ctrl+0)" -f ($script:zoom * 100))
}

# ================= keyboard =================
# Tab / Shift+Tab move between the controls of a page, Ctrl+Tab / Ctrl+PageDown and Ctrl+Shift+Tab /
# Ctrl+PageUp between the sections (the guide's steps while it shows), Enter presses the focused button,
# Ctrl+Plus / Ctrl+Minus / Ctrl+0 zoom.
function Move-Section([int]$by) {
    if ($wizard.Visible) { return }
    if ($guideBar.Visible) { Move-Guide $by; return }
    $n = $tabs.TabPages.Count
    $i = $tabs.SelectedIndex
    $i = (($i + $by) % $n + $n) % $n
    $tabs.SelectedIndex = $i
    Enter-Page
}
function Enter-Page {
    $pg = $tabs.SelectedTab
    if ($pg) { [void]$pg.SelectNextControl($null, $true, $true, $true, $true) }
}
$form.Add_KeyDown({
    param($s, $e)
    $handled = $true
    if ($script:bv.Canvas -and (Send-BuildKey $e.KeyCode)) { }
    elseif ($script:hdrFull -and $e.KeyCode -eq 'Escape') { Exit-HdrFull }
    elseif ($script:hdrFull -and $e.KeyCode -eq 'H') { $script:hdrFull.Over.Visible = -not $script:hdrFull.Over.Visible }
    elseif ($e.Control -and ($e.KeyCode -eq 'Next' -or ($e.KeyCode -eq 'Tab' -and -not $e.Shift))) { Move-Section 1 }
    elseif ($e.Control -and ($e.KeyCode -eq 'Prior' -or ($e.KeyCode -eq 'Tab' -and $e.Shift))) { Move-Section -1 }
    elseif ($e.Control -and ($e.KeyCode -eq 'Oemplus' -or $e.KeyCode -eq 'Add')) { Set-Zoom ($script:zoom + 0.1) }
    elseif ($e.Control -and ($e.KeyCode -eq 'OemMinus' -or $e.KeyCode -eq 'Subtract')) { Set-Zoom ($script:zoom - 0.1) }
    elseif ($e.Control -and ($e.KeyCode -eq 'D0' -or $e.KeyCode -eq 'NumPad0')) { Set-Zoom 1.0 }
    else { $handled = $false }
    if ($handled) { $e.Handled = $true; $e.SuppressKeyPress = $true }
})

# ================= controller =================
# A pad moves around the window as the keyboard does: the d-pad or left stick up and down from control
# to control (held: repeats), left and right change a choice (or go to the sections and back), A
# chooses (opens a list, presses a button, ticks a box, edits a key), B closes a list or goes back to the
# sections, LB and RB change section (the guide's step while it shows), Menu goes to the Start button. Only while this
# window is the active one.
$PadButton = @{ Up = 0x1; Down = 0x2; Left = 0x4; Right = 0x8; Menu = 0x10; LB = 0x100; RB = 0x200; A = 0x1000; B = 0x2000 }
$script:padPrev = 0
$script:padNext = @{}
function Test-Inside($c, $container) { for ($p = $c; $p; $p = $p.Parent) { if ($p -eq $container) { return $true } }; $false }
function Get-Focused {
    $c = $form.ActiveControl
    while ($c -is [System.Windows.Forms.ContainerControl] -and $c.ActiveControl) { $c = $c.ActiveControl }
    # A grid's cell being edited: the grid.
    for ($p = $c; $p; $p = $p.Parent) { if ($p -is [System.Windows.Forms.DataGridView]) { return $p } }
    $c
}
function Get-NavScope($c) {
    if ($wizard.Visible) { return $wizard }
    if ($c -and (Test-Inside $c $guideBar)) { return $guideBar }
    if ($c -and (Test-Inside $c $sidebar)) { return $sidebar }
    if ($c -and (Test-Inside $c $footer)) { return $footer }
    $tabs.SelectedTab
}
function Focus-Sidebar { foreach ($b in $sidebar.Controls) { if ($b.Tag -eq $tabs.SelectedTab) { [void]$b.Focus() } } }
function Invoke-PadMove([int]$dir) {
    $c = Get-Focused
    $vertical = $dir -le 2
    $forward = $dir -eq 2 -or $dir -eq 8
    # While typing in the environment box a pad's stick (or a drifting one) does not take the focus
    # away; B goes back to the sections.
    if ($c -eq $envBox) { return }
    $step = if ($forward) { 1 } else { -1 }
    if ($c -is [System.Windows.Forms.ComboBox] -and ($c.DroppedDown -or -not $vertical)) {
        $i = $c.SelectedIndex + $step
        if ($i -ge 0 -and $i -lt $c.Items.Count) { $c.SelectedIndex = $i }
        return
    }
    if (-not $vertical -and $wizard.Visible) {
        if ($c -and (Test-Inside $c $wizard)) { [void]$wizard.SelectNextControl($c, $forward, $true, $true, $true) } else { [void]$wizard.SelectNextControl($null, $true, $true, $true, $true) }
        return
    }
    if (-not $vertical) {
        if ($c -is [System.Windows.Forms.NumericUpDown]) { if ($forward) { $c.UpButton() } else { $c.DownButton() }; return }
        if ($c -is [System.Windows.Forms.CheckBox]) { $c.Checked = $forward; return }
        if ($c -and (Test-Inside $c $guideBar)) { [void]$guideBar.SelectNextControl($c, $forward, $true, $true, $true); return }
        if ($c -and (Test-Inside $c $sidebar)) { [void]$sidebar.SelectNextControl($c, $forward, $true, $true, $true); return }
        if ($c -and (Test-Inside $c $footer)) { [void]$footer.SelectNextControl($c, $forward, $true, $true, $true); return }
        if (-not $forward) { Focus-Sidebar }
        return
    }
    if ($c -is [System.Windows.Forms.DataGridView] -and $c.CurrentCell) {
        $r = $c.CurrentCell.RowIndex + $step
        if ($r -ge 0 -and $r -lt $c.RowCount) { $c.CurrentCell = $c.Rows[$r].Cells[$c.CurrentCell.ColumnIndex]; return }
    }
    # In the tabs (across the top): down goes into the page.
    if ($c -and (Test-Inside $c $sidebar)) { if ($forward) { Enter-Page }; return }
    $scope = Get-NavScope $c
    if ($c -and (Test-Inside $c $scope)) { [void]$scope.SelectNextControl($c, $forward, $true, $true, $true) }
    else { [void]$scope.SelectNextControl($null, $true, $true, $true, $true) }
}
function Invoke-PadPress([int]$button) {
    $c = Get-Focused
    switch ($button) {
        0x1000 {
            if ($c -is [System.Windows.Forms.ComboBox]) { $c.DroppedDown = -not $c.DroppedDown }
            elseif ($c -is [System.Windows.Forms.CheckBox]) { $c.Checked = -not $c.Checked }
            elseif ($c -is [System.Windows.Forms.RadioButton]) { $c.Checked = $true }
            elseif ($c -is [System.Windows.Forms.DataGridView]) { [void]$c.BeginEdit($true) }
            elseif ($c -is [System.Windows.Forms.Button]) { $inSidebar = Test-Inside $c $sidebar; $c.PerformClick(); if ($inSidebar) { Enter-Page } }
        }
        0x2000 {
            if ($wizard.Visible -and -not ($c -is [System.Windows.Forms.ComboBox] -and $c.DroppedDown)) { Move-WizardBack; return }
            if ($c -is [System.Windows.Forms.ComboBox] -and $c.DroppedDown) { $c.DroppedDown = $false }
            elseif ($c -is [System.Windows.Forms.DataGridView] -and $c.IsCurrentCellInEditMode) { [void]$c.EndEdit() }
            elseif ($c -and (Test-Inside $c $guideBar)) { Enter-Page }
            elseif ($c -and (Test-Inside $c $footer)) { Enter-Page }
            elseif (-not ($c -and (Test-Inside $c $sidebar))) { Focus-Sidebar }
        }
        0x100 { Move-Section -1 }
        0x200 { Move-Section 1 }
        0x10 { if ($wizard.Visible) { if ($wzHomePlay.Visible -and $script:wzAt -eq 'home') { [void]$wzHomePlay.Focus() } } else { [void](Get-StartButton).Focus() } }
    }
}
function Invoke-PadTick {
    if ([System.Windows.Forms.Form]::ActiveForm -ne $form) { $script:padPrev = 0; return }
    $s = New-Object VeloLauncher.PadApi+State
    if (-not [VeloLauncher.PadApi]::Read([ref]$s)) { $script:padPrev = 0; return }
    $b = [int]$s.Buttons
    # The left stick as the d-pad (past a third of its travel).
    if ($s.LY -gt 11000) { $b = $b -bor 1 } elseif ($s.LY -lt -11000) { $b = $b -bor 2 }
    if ($s.LX -lt -11000) { $b = $b -bor 4 } elseif ($s.LX -gt 11000) { $b = $b -bor 8 }
    $now = [Environment]::TickCount
    $pressed = $b -band (-bnot $script:padPrev)
    $script:padPrev = $b
    foreach ($d in 1, 2, 4, 8) {
        if (-not ($b -band $d)) { continue }
        if ($pressed -band $d) { $script:padNext[$d] = $now + 380; Invoke-PadMove $d }
        elseif ($now - $script:padNext[$d] -ge 0) { $script:padNext[$d] = $now + 110; Invoke-PadMove $d }
    }
    foreach ($k in 0x1000, 0x2000, 0x100, 0x200, 0x10) { if ($pressed -band $k) { Invoke-PadPress $k } }
}
$padTimer = New-Object System.Windows.Forms.Timer
$padTimer.Interval = 40
$padTimer.Add_Tick({ try { Invoke-PadTick } catch { } })

# ================= the setup wizard =================
# Asked at the launcher's first start: set up with the wizard alone (a few questions, one at a time, each
# answered with big buttons a pad can press, then a simple Play screen at every start), or with all the
# options (the tabs, with the guide). launcher.ini's mode= keeps the answer. "All options" (in the wizard)
# and "Setup wizard" (the footer) go between the two at any time. Every answer is an option the tabs show
# too, set through them, so it is saved as it is made and a tab shows it.
$script:mode = ''
if ($stateLines) { foreach ($l in $stateLines) { if ($l -match '^\s*mode\s*=\s*(wizard|full)\s*$') { $script:mode = $Matches[1] } } }
# artwork=asked: user backdrop preference.
$script:artAsked = [bool]($stateLines | Where-Object { $_ -match '^\s*artwork\s*=\s*asked\s*$' })
$script:wzHistory = [System.Collections.Generic.List[string]]::new()
$script:wzAt = ''

$wizard = New-Object System.Windows.Forms.Panel
$wizard.Dock = 'Fill'
$wizard.BackColor = $Theme.Back
$wizard.AutoScroll = $true; Set-DarkScroll $wizard
$wizard.Visible = $false
$wizard.BackgroundImageLayout = 'None'
# Drawn whole off screen and shown at once (WS_EX_COMPOSITED): with its artwork behind see-through labels,
# each label painted its own patch of the picture in turn and the page flickered hard (10 Dec).
$wizard.Add_HandleCreated({ try { $ex = [VeloLauncher.Native]::GetWindowLong($this.Handle, -20); [void][VeloLauncher.Native]::SetWindowLong($this.Handle, -20, ($ex -bor 0x02000000)) } catch { } })
$wizard.GetType().GetProperty('DoubleBuffered', [System.Reflection.BindingFlags]'Instance,NonPublic').SetValue($wizard, $true)
$form.Controls.Add($wizard)
$wizard.BringToFront()
# A random one of the player's artwork behind each page (buildview.ps1's New-WizardBackdrop); the same one
# drawn again at the new size once a resize settles.
function Set-WizardBackdrop([switch]$Again) {
    $old = $wizard.BackgroundImage
    # (A resize to the size it has already: nothing to draw again.)
    if ($Again -and $old -and $old.Width -eq $wizard.ClientSize.Width -and $old.Height -eq $wizard.ClientSize.Height) { return }
    $wizard.BackgroundImage = New-WizardBackdrop $wizard.ClientSize.Width $wizard.ClientSize.Height -Again:$Again
    if ($old) { $old.Dispose() }
}
$wzBackdropTimer = New-Object System.Windows.Forms.Timer
$wzBackdropTimer.Interval = 350
$wzBackdropTimer.Add_Tick({ $this.Stop(); if ($wizard.Visible) { Set-WizardBackdrop -Again } })
$wizard.Add_Resize({ $wzBackdropTimer.Stop(); $wzBackdropTimer.Start() })
$wzTitle = New-Object System.Windows.Forms.Label
$wzTitle.Location = New-Object System.Drawing.Point(40, 22)
$wzTitle.Size = New-Object System.Drawing.Size(1100, 40)
$wzTitle.Font = New-DisplayFont 22
$wzTitle.ForeColor = $Theme.Text
$wizard.Controls.Add($wzTitle)
$wzBody = New-Object System.Windows.Forms.Label
$wzBody.Location = New-Object System.Drawing.Point(42, 68)
$wzBody.Size = New-Object System.Drawing.Size(1000, 78)
$wzBody.Font = New-Object System.Drawing.Font('Segoe UI', 10.5)
$wzBody.ForeColor = $Theme.Muted
# (No & shortcuts in the text: "Custom Radio & Spotify" lost its &.)
$wzBody.UseMnemonic = $false
$wizard.Controls.Add($wzBody)
$wzStepText = New-Object System.Windows.Forms.Label
$wzStepText.Location = New-Object System.Drawing.Point(42, 640)
$wzStepText.Size = New-Object System.Drawing.Size(300, 24)
$wzStepText.ForeColor = $Theme.Muted
$wizard.Controls.Add($wzStepText)

function New-WizardButton($parent, [string]$text, [int]$x, [int]$y, [int]$w, [scriptblock]$click, [bool]$big = $false) {
    $b = New-Object System.Windows.Forms.Button
    $b.Text = $text
    $b.Location = New-Object System.Drawing.Point($x, $y)
    $b.Size = New-Object System.Drawing.Size($w, $(if ($big) { 60 } else { 38 }))
    $b.FlatStyle = 'Flat'
    $b.FlatAppearance.BorderColor = $Theme.Border
    $b.FlatAppearance.MouseOverBackColor = $Theme.FieldHover
    $b.BackColor = $Theme.Field
    $b.ForeColor = $Theme.Text
    if ($big) { $b.Font = New-Object System.Drawing.Font('Segoe UI', 11); $b.TextAlign = 'MiddleLeft'; $b.Padding = New-Object System.Windows.Forms.Padding(14, 0, 0, 0) }
    $b.Add_Click($click)
    Add-FocusMark $b
    $parent.Controls.Add($b)
    $b
}
# A step's own controls, in a panel of their own under the title and the text.
$wzSteps = @{}
# Debugging options (the wizard's last page): the A/B switches a developer may ask a player to try, as
# env.ini lines (launch.ps1 sets them last). Only those for this computer's graphics card are listed
# unless asked; each one at Default leaves no line.
$debugOptions = @(
    @{ Var = 'VELO_SOFTWARE_RT'; Gpu = 'all'; Name = 'Ray tracing in software (as on GTX cards)'; Values = @(@('On', '1'))
       About = 'Cards without DXR 1.1 (GTX 10 and 16) always trace the game''s rays in software, in its own shaders: slow, but its ray-traced effects run. On: the same on any card, to compare the two (its shaders are built and kept apart from the hardware ones).' },
    @{ Var = 'VELO_REA_SCHED'; Gpu = 'all'; Name = 'Performance test: Dynamic render-phase scheduling (CPU-bound PCs)'; Values = @(@('On', '1'))
       About = 'The render phases ordered by how long they take, the lighting phase split 4 ways and the scene/water/SSR phase 2 ways across the recording threads (measured -3.4 ms a frame measured on a CPU-bound Ryzen 7 5700X3D). A/B for CPU time; a freeze or missing lighting mean it is wrong. Each part has its own switch (VELO_LIGHTING_SPLIT, VELO_P11_SPLIT, VELO_SUBRENDER_LPT).' },
    @{ Var = 'VELO_ALIAS_SHARE'; Gpu = 'all'; Name = 'Memory test: share the render targets'' memory (8 GB cards)'; Values = @(@('On', '1'), @('By the card (before 12 Dec)', 'auto'))
       About = 'The game''s render targets share video memory where the game has them share it, saving up to a gigabyte on 8 GB cards. Off by default since 12 Dec: with it, water reflections showed coloured blocks and speckles on an 8 GB card. Turn on only if you run out of video memory, and say whether the speckles come back.' }
    @{ Var = 'VELO_DLSS_REACTIVE'; Gpu = 'nvidia'; Name = 'DLSS test: give DLSS the game''s reactive mask'; Values = @(@('On', '1'))
       About = 'DLSS is told where the game marks water, light shafts and other surfaces whose history misleads it (FSR is always told). From Delusion 2.0.0-experimental.2. A/B for speckles or smearing in light through blinds and over water; say whether it helps.' }
    @{ Var = 'VELO_BARRIER_NARROW'; Gpu = 'all'; Name = 'Performance test: lighter GPU waits between compute jobs'; Values = @(@('On', '1'))
       About = 'A barrier of the game''s that only compute work came before waits for compute work alone, instead of draining the whole card. A/B for performance; flicker or broken shadows mean it is wrong. Turns "Translate lists on velo''s threads" off for that start.' },
    # (The hair's wave64 fold test is gone: the over-lit hair was the ray-traced sun shadows above Low, now held there.)
    @{ Var = 'VELO_RT_LIVE'; Gpu = 'all'; Name = 'Ray tracing settings apply without a restart'; Values = @(@('On', '1'))
       About = 'Default: ray tracing options changed in F10 take effect at the next start. On: at once, as before (can break textures and shadows).' },
    @{ Var = 'VELO_RESIDENCY_ALIAS_POOL'; Gpu = 'all'; Name = 'Keep the shared screen-surface pool in video memory'; Values = @(@('Off', '0'))
       About = 'Default: the shared pool of the game''s render targets has their priority (a fall to 7 fps on 8 GB cards without it). Off: the default priority.' },
    @{ Var = 'VELO_SESSION_WATCH'; Gpu = 'all'; Name = 'Watch memory growth in long sessions (logs it)'; Values = @(@('On', '1'), @('Off', '0'))
       About = 'A log line a minute of the frame rate, the wait for the card and every memory pool, for runs that slow down for good after a while. Default: on only for a card under the console profile''s need.' },
    @{ Var = 'VELO_FG_PACE_MADE'; Gpu = 'all'; Name = 'Frame generation: smoother pacing test'; Values = @(@('Off', '0'))
       About = 'Default: generated frames are spaced from when the card has made the first one (evener steps). Off: from the game''s present, as before EXP10.' },
    @{ Var = 'VELO_SHADOW_WAIT'; Gpu = 'all'; Name = 'Shadows: wait for missing shaders instead of popping in'; Values = @(@('Off', '0'))
       About = 'Default: a shadow draw whose pipeline is still being built waits for it (cached far shadows flickered when one was skipped). Off: skipped, as before EXP10.' },
    @{ Var = 'VELO_COMPILE_ASYNC'; Gpu = 'all'; Name = 'Stutter vs pop-in: skip objects while their shader builds'; Values = @(@('Off (wait)', '0'))
       About = 'Default: a draw whose pipeline is still being built is skipped (no hitch). Off: every draw waits (hitches, but nothing missing for a frame).' },
    @{ Var = 'VELO_TEXTURE_AT_CACHE'; Gpu = 'all'; Name = 'Performance test: faster texture lookups (CPU)'; Values = @(@('On', '1'))
       About = 'Each recording thread keeps its placed texture lookups (less locking). A/B for CPU time.' },
    @{ Var = 'VELO_COPY_MEMO'; Gpu = 'all'; Name = 'Performance test: faster buffer copies (CPU)'; Values = @(@('On', '1'))
       About = 'Each recording thread remembers a list''s buffer copy lookups. A/B for CPU time.' },
    @{ Var = 'VELO_COMPUTE_CHAIN'; Gpu = 'all'; Name = 'Atlas Loom: lighter waits inside compute chains'; Values = @(@('On', '1'))
       About = 'A barrier of the game''s inside a run of compute dispatches waits for compute work only (the Atlas package''s Loom C27). A/B for performance; flicker or broken lighting mean it is wrong.' },
    @{ Var = 'VELO_COMPUTE_CHAIN_TEX'; Gpu = 'all'; Name = 'Atlas Loom: compute chains through texture barriers'; Values = @(@('On', '1'))
       About = 'With the one above: texture barriers that compute can use keep the chain going (Loom C32/C33).' },
    @{ Var = 'VELO_BARRIER_COALESCE'; Gpu = 'all'; Name = 'Atlas Loom: merge back-to-back GPU barriers'; Values = @(@('On', '1'))
       About = 'The game''s barrier calls with nothing between them go to the card as one (Loom C34). A/B for CPU and GPU time.' },
    @{ Var = 'VELO_SYNC_AFTER_COMPUTE'; Gpu = 'all'; Name = 'Atlas Loom: narrower waits before compute jobs'; Values = @(@('On', '1'))
       About = 'Barriers right before a compute dispatch wait for compute shading only; the graphics side waits once before the next draw (Loom C41/C42).' },
    @{ Var = 'VELO_MIDLAYER_BUDGET'; Gpu = 'all'; Name = 'Atlas Mid-Layer: keep textures near the player'; Values = @(@('Budget v2 (atlas)', 'atlas'), @('By place', 'place'), @('Hybrid', 'hybrid'))
       About = 'Default: kept textures leave oldest first. With it, textures used near where you are (read from the game four times a second) are kept, far ones go first (the Atlas package''s Mid-Layer). For texture pop-in or blurry textures on cards that run short of video memory.' },
    @{ Var = 'VELO_TEX_LINKS'; Gpu = 'all'; Name = 'Atlas Mid-Layer: learn which textures load together'; Values = @(@('On', '1'))
       About = 'Notes textures handed out together and where, kept beside the shader cache, for the budget above.' },
    @{ Var = 'VELO_ROOT_SIG_DEDUP'; Gpu = 'all'; Name = 'Atlas Loom: share identical root signatures (new, untested)'; Values = @(@('On', '1'))
       About = 'Pipelines with the same binding layout share one root signature, so fewer switches per draw (Loom C59A). A/B for CPU time.' },
    @{ Var = 'VELO_UPLOAD_POOL'; Gpu = 'all'; Name = 'Atlas Loom: reuse upload buffers (new, untested)'; Values = @(@('On', '1'))
       About = 'Upload buffers of list copies are kept and reused instead of made for each copy (Loom C54/C60). A/B for stutter.' },
    @{ Var = 'VELO_DRIVER_CACHE_QUIET'; Gpu = 'all'; Name = 'Atlas: trim the driver''s shader cache only at quiet times'; Values = @(@('On', '1'))
       About = 'The NVIDIA driver''s shader cache leaves the working set only at the menu after the warm-up or two minutes into the world, never while the world loads (the Atlas package''s C07). For hitches entering the world.' },
    @{ Var = 'VELO_SKIP_EMPTY_LISTS'; Gpu = 'all'; Name = 'Performance test: skip empty GPU work lists'; Values = @(@('Off', '0'))
       About = 'Default: command lists with nothing in them are not sent to the card (fewer submissions). Off: every list is sent, as before EXP9.' },
    @{ Var = 'VELO_JOBPOOL_SCALE'; Gpu = 'all'; Name = 'Crash test: larger game job pool'; Values = @(@('The game''s own', '1'), @('8x', '8'))
       About = 'Default: four times the game''s parallel-for batch contexts (a crash at title+0x8F67E7 when they ran out). The game''s own: as the console; 8x: more still.' },
    @{ Var = 'VELO_VEH_FREELIST_GUARD'; Gpu = 'all'; Name = 'Freeze test: vehicle pool guard'; Values = @(@('Off', '0'))
       About = 'Default: the vehicle buffer pool''s free list is walked first by the layer, and a loop in it is refused instead of freezing the game. Off: the game''s own walks.' },
    @{ Var = 'VELO_TILED_SHADOWS'; Gpu = 'nvidia'; Name = 'Shadows: blocky tiles fix variant'; Values = @(@('Stripped forms (before EXP12)', 'stripped'), @('Default lane pairs', 'pairs'), @('Lane pairs', 'pairs'), @('Lane pairs: both sets', 'all'))
       About = 'Default on NVIDIA (Windows) over 8 GB: lane pairs; on 8 GB or less the stripped forms (RC8.1). Dark blocks on foliage, fences or clothes: try the stripped forms. Shaders are translated again once at the next start. (Also on All options > Diagnostics.)' },
    @{ Var = 'VELO_HAIR_SHADOWS'; Gpu = 'nvidia'; Name = 'Hair and hat shadows: fix variant'; Values = @(@('Lane pairs (as the console runs it)', 'pairs'), @('Stripped, cautious guard kept', 'guarded'))
       About = 'Default: the stripped form. Square blocks in the shadows on hair and hats (8 x 8-pixel tiles of CS_GenerateShadowMasks_HairOnly): try Lane pairs. Shaders are translated again once at the next start.' },
    @{ Var = 'VELO_WEATHER'; Gpu = 'all'; Name = 'Seasonal weather fix'; Values = @(@('On', 'on'), @('Off', 'off'))
       About = 'Default: On (fixes seasonal weather transitions while preserving story chapter weather; early chapters 1-3 are naturally dry). Off: leaves the game''s own weather untouched.' },
    @{ Var = 'VELO_RAIN_FIX'; Gpu = 'all'; Name = 'Free-roam rain fix'; Values = @(@('On', '1'), @('Off', '0'))
       About = 'Default: On (restores falling free-roam rain while preserving missions and cutscenes; early chapters 1-3 are naturally dry). Off: leaves free-roam rain untouched.' },
    @{ Var = 'VELO_RAWINPUT_THREAD'; Gpu = 'all'; Name = 'Mouse: read input on its own thread'; Values = @(@('Off (the window''s thread)', '0'))
       About = 'Default: the mouse is read on a thread of its own. Off: on the game window''s thread, as before EXP3.' },
    @{ Var = 'VELO_RT_LOCAL_SHADOWS_ABOVE_RETAIL'; Gpu = 'all'; Name = 'Ray-traced lamp shadows above the game''s own'; Values = @(@('Allowed', '1'))
       About = 'Default: held at the game''s own value (above it, blocky tiles around lights at night). Allowed: as set.' },
    @{ Var = 'VELO_SOFT_SHADOWS_LOW'; Gpu = 'all'; Name = 'Hold soft shadows at Low (compatibility)'; Values = @(@('Hold at Low', '1'))
       About = 'Default: soft shadows follow your preset/F10 choice. Hold at Low: opt-in clamp if blocky soft-shadow tiles appear.' },
    @{ Var = 'VELO_SUN_SHADOWS_MEDIUM'; Gpu = 'all'; Name = 'Hold sun shadows at Medium (compatibility)'; Values = @(@('Hold at Medium', '1'))
       About = 'Default: sun shadow quality follows your preset/F10 choice. Hold at Medium: opt-in clamp if night local shadows drop out.' },
    @{ Var = 'VELO_RT_SUN_ABOVE_LOW'; Gpu = 'all'; Name = 'Ray-traced sun shadows above Low (hair may glow)'; Values = @(@('Allowed', '1'))
       About = 'Default: held at Low (above it hair is left out of the sun''s shadows and glows in sunlight). Allowed: as set.' },
    @{ Var = 'VELO_TREES_ABOVE_RETAIL'; Gpu = 'all'; Name = 'Tree detail above the game''s own (trees may vanish)'; Values = @(@('Allowed', '1'))
       About = 'Default: tree and imposter quality held at the game''s own value (above it, trees disappear sooner). Allowed: as set.' },
    @{ Var = 'VELO_THIN_LIGHT_ABOVE_RETAIL'; Gpu = 'all'; Name = 'Light through thin surfaces above the game''s own (faces may fill with noise)'; Values = @(@('Allowed', '1'))
       About = 'Default: light through thin surfaces held at the game''s own value (High): at Ultra faces filled with green and magenta noise. Allowed: as set, to test it.' },
    @{ Var = 'VELO_VRAM_TRIM'; Gpu = 'all'; Name = 'Free video memory when it runs short'; Values = @(@('On', '1'))
       About = 'Default: a fixed kept-texture cache. On: textures trimmed to the card''s budget, as before EXP3.' },
    @{ Var = 'VELO_LIST_CUT'; Gpu = 'intel'; Name = 'Intel Arc crash test: split GPU work lists'; Values = @(@('Off', '0'))
       About = 'Default: long command lists are cut into short host lists. Off: not.' },
    @{ Var = 'VELO_ALLOCATOR_PER_LIST'; Gpu = 'intel'; Name = 'Intel Arc crash test: separate memory per work list'; Values = @(@('Off (shared)', '0'))
       About = 'Default: every host list records into its own command allocator. Off: shared, as on other cards.' },
    @{ Var = 'VELO_COMMAND_MEMORY'; Gpu = 'intel'; Name = 'Intel Arc crash test: command memory size'; Values = @(@('Released', 'release'))
       About = 'Default: host command lists kept for the run. Released: given back, as on other cards.' },
    @{ Var = 'VELO_NO_LIVE_QUADS'; Gpu = 'intel'; Name = 'Intel Arc look test: discarded pixels'; Values = @(@('Off', '0'))
       About = 'Default (Intel): a killed pixel leaves at the kill. Off: with its quad, as on other cards.' },
    @{ Var = 'VELO_HOST_BARYCENTRICS'; Gpu = 'intel'; Name = 'Intel Arc look test: hair and foliage shading stand-in'; Values = @(@('Off (as a card that has them)', '1'), @('On for any card', '0'))
       About = 'Default: stand-ins where the card has no SV_Barycentrics (A-series). Off: none; On for any card: always.' },
    @{ Var = 'VELO_INTEL_KEEP'; Gpu = 'intel'; Name = 'Intel Arc test: keep shaders that were left out'; Values = @(@('Kept', '1'))
       About = 'Default: pipelines that crash Intel''s shader compiler are left out. Kept: made anyway (may crash).' }
)
function Show-DebugOptions {
    # Laid out in screen pixels at the launcher's scale ($k: sizes; $fr: fonts, which Windows already draws at
    # the screen's DPI), each description measured at the width it gets, so rows never run into each other.
    $k = if ($script:uiScale) { [double]$script:uiScale } else { 1.0 }
    $fr = if ($dpiScale -and $script:fontScale) { $script:fontScale / $dpiScale } else { 1.0 }
    $px = { param([double]$v) [int][Math]::Round($v * $k) }
    $d = New-Object System.Windows.Forms.Form
    Set-VeloWindow $d
    $d.Text = 'Debugging options (A/B)'
    $d.AutoScaleMode = 'None'
    $wa = [System.Windows.Forms.Screen]::FromControl($form).WorkingArea
    $d.Size = New-Object System.Drawing.Size([Math]::Min((& $px 1080), [int]($wa.Width * 0.92)), [Math]::Min((& $px 820), [int]($wa.Height * 0.92)))
    $d.MinimumSize = New-Object System.Drawing.Size((& $px 720), (& $px 480))
    $d.StartPosition = 'CenterParent'
    $d.BackColor = $Theme.Back; $d.ForeColor = $Theme.Text
    $d.FormBorderStyle = 'Sizable'; $d.MaximizeBox = $true; $d.MinimizeBox = $false
    $d.Font = New-Object System.Drawing.Font('Segoe UI', [single](9 * $fr))
    $m = & $px 16
    $warn = New-Object System.Windows.Forms.Label
    $warn.Text = 'Do not change these unless you have been asked to, to debug a problem (in an issue, a changelog or by a developer). They can make the game slower, unstable, or show broken graphics. Leave every one at Default otherwise.'
    $warn.ForeColor = [System.Drawing.Color]::FromArgb(255, 80, 80)
    $warn.Font = New-Object System.Drawing.Font('Segoe UI', [single](10 * $fr), [System.Drawing.FontStyle]::Bold)
    $warn.Location = New-Object System.Drawing.Point($m, $m)
    $warn.Anchor = 'Top, Left, Right'
    $d.Controls.Add($warn)
    $all = New-Object System.Windows.Forms.CheckBox
    $all.Text = "Show the options for other graphics cards too (this one: $gpu)"
    $all.ForeColor = $Theme.Muted; $all.AutoSize = $true
    $d.Controls.Add($all)
    $list = New-Object System.Windows.Forms.Panel
    $list.AutoScroll = $true; Set-DarkScroll $list; $list.BackColor = $Theme.Panel
    $list.Anchor = 'Top, Bottom, Left, Right'
    $d.Controls.Add($list)
    $bh = & $px 34
    $ok = New-Object System.Windows.Forms.Button
    $ok.Text = 'Save'; $ok.Size = New-Object System.Drawing.Size((& $px 110), $bh)
    $ok.FlatStyle = 'Flat'; $ok.BackColor = $Theme.Accent; $ok.ForeColor = [System.Drawing.Color]::White
    $ok.DialogResult = 'OK'; $ok.Anchor = 'Bottom, Right'
    $cancel = New-Object System.Windows.Forms.Button
    $cancel.Text = 'Cancel'; $cancel.Size = New-Object System.Drawing.Size((& $px 110), $bh)
    $cancel.FlatStyle = 'Flat'; $cancel.BackColor = $Theme.Field; $cancel.ForeColor = $Theme.Text
    $cancel.DialogResult = 'Cancel'; $cancel.Anchor = 'Bottom, Right'
    $reset = New-Object System.Windows.Forms.Button
    $reset.Text = 'All to Default'; $reset.Size = New-Object System.Drawing.Size((& $px 150), $bh)
    $reset.FlatStyle = 'Flat'; $reset.BackColor = $Theme.Field; $reset.ForeColor = $Theme.Text
    $reset.Anchor = 'Bottom, Left'
    $d.Controls.AddRange(@($ok, $cancel, $reset))
    # The frame: the warning measured at the window's width, the list between it and the buttons.
    $frame = {
        $cw = $d.ClientSize.Width; $ch = $d.ClientSize.Height
        $warn.Size = New-Object System.Drawing.Size(($cw - 2 * $m), (Measure-LabelHeight $warn.Text $warn.Font ($cw - 2 * $m) 1.0))
        $all.Location = New-Object System.Drawing.Point($m, ($warn.Bottom + (& $px 6)))
        $top = $all.Bottom + (& $px 8)
        $list.Location = New-Object System.Drawing.Point($m, $top)
        $list.Size = New-Object System.Drawing.Size(($cw - 2 * $m), ($ch - $top - $bh - 2 * $m))
        $by = $ch - $bh - $m
        $cancel.Location = New-Object System.Drawing.Point(($cw - $m - $cancel.Width), $by)
        $ok.Location = New-Object System.Drawing.Point(($cancel.Left - (& $px 8) - $ok.Width), $by)
        $reset.Location = New-Object System.Drawing.Point($m, $by)
    }
    # What env.ini sets now, name -> value.
    $now = @{}
    if (Test-Path -LiteralPath $envFile) {
        foreach ($line in [IO.File]::ReadAllLines($envFile)) {
            $t = ($line -split '#', 2)[0].Trim()
            if ($t -cmatch '^([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)$') { $now[$Matches[1]] = $Matches[2].Trim() }
        }
    }
    # An option with one value, written @(@('On', '1')), comes out of PowerShell flattened to ('On', '1'):
    # each string then read as a pair showed its letters ("O", "C"). Made a list of one pair again.
    foreach ($o in $debugOptions) {
        if ($o.Values.Count -gt 0 -and $o.Values[0] -is [string]) { $o.Values = @(, [object[]]@($o.Values)) }
    }
    $boxes = @{}
    $nameFont = New-Object System.Drawing.Font('Segoe UI', [single](9.5 * $fr), [System.Drawing.FontStyle]::Bold)
    $aboutFont = New-Object System.Drawing.Font('Segoe UI', [single](9 * $fr))
    $fill = {
        $list.SuspendLayout()
        $scroll = $list.VerticalScroll.Value
        $list.AutoScrollPosition = New-Object System.Drawing.Point(0, 0)
        $list.Controls.Clear()
        $pad = & $px 10
        $w = $list.ClientSize.Width - [System.Windows.Forms.SystemInformation]::VerticalScrollBarWidth - 2 * $pad
        $bw = [Math]::Min((& $px 330), [int]($w * 0.42))
        $y = $pad
        foreach ($o in $debugOptions) {
            $set = $now.ContainsKey($o.Var) -and $now[$o.Var]
            if (-not ($all.Checked -or $o.Gpu -eq 'all' -or $o.Gpu -eq $mine -or $set)) { continue }
            $box = $boxes[$o.Var]
            if (-not $box) {
                $box = New-Object System.Windows.Forms.ComboBox
                $box.DropDownStyle = 'DropDownList'; $box.FlatStyle = 'Flat'; $box.BackColor = $Theme.Field; $box.ForeColor = $Theme.Text
                $box.Font = $aboutFont
                [void]$box.Items.Add('Default (as the release ships)')
                # The label; the variable and its value beside it only when short enough to read.
                foreach ($v in $o.Values) { [void]$box.Items.Add($(if ("$($v[1])".Length -le 12) { "$($v[0])  ($($o.Var)=$($v[1]))" } else { "$($v[0])" })) }
                $box.SelectedIndex = 0
                for ($i = 0; $i -lt $o.Values.Count; $i++) { if ($set -and $now[$o.Var] -eq $o.Values[$i][1]) { $box.SelectedIndex = $i + 1 } }
                $widest = 0
                foreach ($it in $box.Items) { $widest = [Math]::Max($widest, [System.Windows.Forms.TextRenderer]::MeasureText([string]$it, $aboutFont).Width) }
                $box.DropDownWidth = [Math]::Max($bw, $widest + (& $px 24))
                $boxes[$o.Var] = $box
            }
            $nw = $w - $bw - $pad
            $name = New-Object System.Windows.Forms.Label
            $name.Text = $o.Name + $(if ($o.Gpu -ne 'all') { "  [$($o.Gpu)]" } else { '' })
            $name.Font = $nameFont; $name.ForeColor = $Theme.Text
            $nh = Measure-LabelHeight $name.Text $nameFont $nw 1.0
            $name.Location = New-Object System.Drawing.Point($pad, $y); $name.Size = New-Object System.Drawing.Size($nw, $nh)
            $list.Controls.Add($name)
            $box.Location = New-Object System.Drawing.Point(($pad + $w - $bw), $y); $box.Width = $bw
            $list.Controls.Add($box)
            $top = $y + [Math]::Max($nh, $box.Height) + (& $px 4)
            $about = New-Object System.Windows.Forms.Label
            $about.Text = $o.About; $about.ForeColor = $Theme.Muted; $about.Font = $aboutFont
            $ah = Measure-LabelHeight $o.About $aboutFont $w 1.0
            $about.Location = New-Object System.Drawing.Point($pad, $top); $about.Size = New-Object System.Drawing.Size($w, $ah)
            $list.Controls.Add($about)
            $y = $top + $ah + (& $px 10)
            $line = New-Object System.Windows.Forms.Label
            $line.BackColor = $Theme.Field; $line.Location = New-Object System.Drawing.Point($pad, $y); $line.Size = New-Object System.Drawing.Size($w, 1)
            $list.Controls.Add($line)
            $y += & $px 12
        }
        $list.ResumeLayout()
        $list.AutoScrollPosition = New-Object System.Drawing.Point(0, $scroll)
    }
    $d.Add_Shown({ & $frame; & $fill })
    $d.Add_ResizeEnd({ & $frame; & $fill })
    $script:dbgWinState = 'Normal'
    $d.Add_SizeChanged({ if ($d.WindowState -ne $script:dbgWinState -and $d.WindowState -ne 'Minimized') { $script:dbgWinState = $d.WindowState; & $frame; & $fill } })
    $all.Add_CheckedChanged({ & $fill })
    $reset.Add_Click({ foreach ($b in $boxes.Values) { $b.SelectedIndex = 0 } })
    $d.AcceptButton = $ok; $d.CancelButton = $cancel
    if ($d.ShowDialog($form) -ne 'OK') { return }
    # env.ini: these variables' lines taken out, the chosen ones written under the launcher's heading.
    $names = @($debugOptions | ForEach-Object { $_.Var })
    $keep = @()
    if (Test-Path -LiteralPath $envFile) {
        foreach ($line in [IO.File]::ReadAllLines($envFile)) {
            $t = ($line -split '#', 2)[0].Trim()
            if ($t -cmatch '^([A-Za-z_][A-Za-z0-9_]*)\s*=' -and $names -contains $Matches[1]) { continue }
            if ($line.Trim() -eq '# Debugging options (the launcher''s wizard)' -or $line.Trim() -eq $atlasHead) { continue }
            $keep += $line
        }
    }
    $chosen = @()
    foreach ($o in $debugOptions) {
        $b = $boxes[$o.Var]
        if ($b -and $b.SelectedIndex -gt 0) { $chosen += "$($o.Var) = $($o.Values[$b.SelectedIndex - 1][1])" }
        elseif (-not $b -and $now.ContainsKey($o.Var) -and $now[$o.Var]) { $chosen += "$($o.Var) = $($now[$o.Var])" }
    }
    while ($keep.Count -and -not $keep[-1].Trim()) { $keep = @($keep | Select-Object -SkipLast 1) }
    if ($chosen.Count) { $keep += @('', '# Debugging options (the launcher''s wizard)') + $chosen }
    $text = ($keep -join "`r`n").Trim()
    $envBox.Text = if ($text) { $text + "`r`n" } else { '' }
    Save-Env
}
function New-WizardStep([string]$id) {
    $p = New-Object System.Windows.Forms.Panel
    $p.Location = New-Object System.Drawing.Point(40, 156)
    $p.Size = New-Object System.Drawing.Size(1100, 470)
    $p.BackColor = $Theme.Back
    $p.Visible = $false
    $wizard.Controls.Add($p)
    $wzSteps[$id] = $p
    $p
}
# The answer chosen now: its button in the accent colour.
function Set-WizardPicked($buttons, $picked) {
    foreach ($b in $buttons) { $b.BackColor = if ($b -eq $picked) { $Theme.AccentDim } else { $Theme.Field } }
}
$wzBack = New-WizardButton $wizard 'Back' 40 590 120 { Move-WizardBack }
$wzNext = New-WizardButton $wizard 'Next' 170 590 160 { Move-WizardNext }
$wzAll = New-WizardButton $wizard 'All options (every setting)' 880 590 260 { Hide-Wizard }
# Each question's settings back to their defaults ('game:' a row of the game's settings, else options.ini).
$wzResetKeys = @{
    input = @('kbm_controls'); console = @('_console'); display = @('monitor', 'resolution', 'game:borderless')
    pacing = @('frame_pacing'); threads = @('compile_threads'); shaders = @('precompile', 'pipeline_hold')
    hdr = @('hdr'); hdrtone = @('hdr_tonemap', 'hdr_max_nits', 'hdr_paper_white', 'game:hdr_game_nits', 'game:hdr_exposure', 'game:hdr_contrast',
        'game:hdr_saturation', 'game:hdr_shadows', 'game:hdr_highlights', 'game:hdr_black_floor', 'game:hdr_dither', 'game:hdr_highlight_saturation', 'game:hdr_blowout',
        'game:hdr_hue_correction', 'game:hdr_grade_strength')
    graphics = @('game:upscaler', 'game:frame_generator', 'game:frame_generation', 'xess_fg')
    quality = @('game:quality_preset', 'game:rt_preset', 'view_distance', 'rt_experimental'); mods = @()
    atlas = @('env:VELO_MIDLAYER_BUDGET', 'env:VELO_TEX_LINKS', 'env:VELO_DRIVER_CACHE_QUIET', 'env:VELO_COMPUTE_CHAIN', 'env:VELO_COMPUTE_CHAIN_TEX',
        'env:VELO_BARRIER_COALESCE', 'env:VELO_SYNC_AFTER_COMPUTE', 'env:VELO_ROOT_SIG_DEDUP', 'env:VELO_UPLOAD_POOL')
}
function Reset-WizardStep([string]$id = $script:wzAt, [switch]$Quiet) {
    $keys = $wzResetKeys[$id]
    if (-not $keys) { return }
    # Upscaling and frame generation: the page's recommended choice (its first), not the game's default
    # (which left plain DLSS where the page showed Ray Reconstruction as recommended, 10 Dec).
    if ($id -eq 'graphics') {
        if ($gameChoices.Contains('upscaler')) { Set-WizardGraphicsValues 1 }
        if (-not $Quiet) { Request-Save; Update-WizardStep }
        return
    }
    # HDR: off (SDR) until the player chooses it (12 Dec, the user's: the launcher never turns HDR on by itself; it
    # turned it on here wherever Windows reported an HDR display).
    if ($id -eq 'hdr') {
        Set-ChoiceValue 'hdr' 'off'
        if (-not $Quiet) { Request-Save; Update-WizardStep }
        return
    }
    if ($id -eq 'console') {
        Set-ChoiceValue '_console' 'x'
        $script:wzAutoConsole = $true
        $script:userSupersededPreset = $false
        if (-not $Quiet) { Request-Save; Update-WizardStep }
        return
    }
    foreach ($k in $keys) {
        if ($k -like 'env:*') {
            Set-EnvLine $k.Substring(4) ''
        } elseif ($k -like 'game:*') {
            $g = $k.Substring(5)
            if ($gameChoices.Contains($g)) { Set-GameChoice $g 'default' }
        } elseif ($k -eq 'compile_threads') {
            # The wizard's own default: every thread less 2.
            $wzThreads.Value = [Math]::Max(1, $wzThreadsMax - 2); Set-ChoiceValue 'compile_threads' ([string]$wzThreads.Value)
        } elseif ($choices.Contains($k) -and $choiceDefaults.ContainsKey($k)) {
            Set-ChoiceValue $k $choiceDefaults[$k]
        }
    }
    if (-not $Quiet) { Request-Save; Update-WizardStep }
}
# Every page put back to the recommended settings. Not run by the Play screen's Setup wizard (12 Dec, the user's: it
# reset everything the wizard asks about, so every page, and a page jumped to, showed the defaults and not yours);
# each page's own Reset button is the way back to them.
function Reset-WizardAll {
    foreach ($id in $wzResetKeys.Keys) { try { Reset-WizardStep $id -Quiet } catch { } }
    Request-Save
}
$wzReset = New-WizardButton $wizard 'Reset this page to default' 340 590 260 { Reset-WizardStep }
$wzPresets = New-WizardButton $wizard 'Presets (load, save, share)' 610 590 260 { Show-PresetManager }

# --- the steps ---
# The order the questions come in (after "mode", and before "done"; "home" is the Play screen).
$wzOrder = @('folder', 'saves', 'input', 'controls', 'dualsense', 'console', 'display', 'pacing', 'threads', 'shaders', 'hdr', 'hdrtone', 'graphics', 'quality', 'done')
$wzText = @{
    mode = @('Welcome to velo', 'How would you like to set it up? The wizard asks a few questions, one at a time, and from then on opens on a simple Play screen. All options is the full launcher, with every setting on its tabs and a short tour of them. You can switch between the two at any time.')
    folder = @('Where is the game?', 'Choose the unpacked GDK title folder containing MicrosoftGame.config.')
    saves = @('Saves from other builds', 'Played on another velo installation? Its saves can come here. The saves here are kept first (save-backups), and your game settings stay as they are. Or press Next to start afresh.')
    input = @('How will you play?', 'Controller: the game''s own pad controls; a PlayStation pad also gets its adaptive triggers, haptics and light bar. Mouse and keyboard: velo''s native mouse and keyboard (keys can be customised in controls.ini). Either way both work: pick up the other at any time, or use them together (a pad to drive, the mouse to aim). Mixed input switches seamlessly between controller and keyboard/mouse live (configure anytime under Input > Mixed input).')
    controls = @('Your controls', '')
    dualsense = @('Your DualSense', 'The PlayStation controller''s own features: haptics, adaptive triggers, trigger rumble and the light bar (connect by USB cable for full audio haptics).')
    console = @('Which Xbox should the game think it runs on?', 'Series X has the full detail and textures and wants a graphics card with 12 GB of video memory or more. Series S is lighter, for cards with 8 GB.')
    display = @('Where should it show?', 'The game runs at the chosen monitor''s own size, and the frame cap stays just under its refresh so G-Sync and FreeSync keep working. Then choose how the window looks.')
    graphics = @('Upscaling and frame generation', '')
    dlssunlocked = @('DLSS frame generation on your RTX 20 or 30 card', 'NVIDIA only lets RTX 40 and 50 cards run DLSS frame generation. DLSS Unlocked (by ShyVortex, with DLSSG for SM86 by sdli1995) brings it, up to 6x, to RTX 20 and 30 cards, and speeds up DLSS and Ray Reconstruction on them. It isn''t included with velo: do you have it downloaded? Single-player use only.')
    pacing = @('Uncapped or smooth frame rate?', 'Uncapped (recommended): the game runs as fast as it can, up to the frame cap just under your monitor''s refresh, for the lowest input latency. Smooth: the frames are held to one even rate and can give excellent frame times, but its VRR interval algorithm is aggressive: it needs settings your PC holds steadily (reasonable expectations), or the average drops and each change of rate is a judder. You can change it later: Display tab > Frame pacing.')
    threads = @('How many threads should build the shaders?', "The first start and every update build the game's shaders on your processor (the precompile window, then at the game's menu). More threads build them sooner; fewer leave the PC free for other programs while it builds. This processor has $([Environment]::ProcessorCount) threads; the default leaves 2 free. Change it later: Performance tab > Shader build threads.")
    shaders = @('When should the shaders be built?', 'All before you play: after an update, the precompile window builds every shader earlier sessions made, then the game starts with nothing left to build: the fewest stutters, the longest wait. Only those drawn before: no precompile window; the game waits only for the shaders your earlier sessions drew with and builds the rest in the background while you play: in sooner, with some stutter the first time a new one is needed. (The first start builds them all either way.) Change it later: Setup tab > Precompile before start, Performance tab > First screen waits for.')
    hdr = @('HDR', 'HDR10 makes highlights brighter and colours richer on an HDR monitor. velo turns Windows'' HDR on for this monitor while the game runs and off again after (Display tab: Windows HDR for the game); left off there, turn it on yourself (Settings > System > Display > Use HDR) or the game stays in SDR. Tone mapping, menu brightness and peak brightness are on the Display tab.')
    hdrtone = @('HDR tone mapping and grading', 'RenoDX''s tone mapping, native: how bright highlights may go, how bright the scene and the HUD are, and the grading. RenoDRT is the reference. Peak brightness is best left at the monitor''s own, after Windows HDR Calibration. Every row is also on the Display tab and in F10, and changes there at once while playing.')
    quality = @('Graphics quality', 'Low (Performance): the game''s own Series S settings, for the most frames. Medium and High raise every option running below them and keep those already higher (ray tracing: all Low on Medium; at least Medium, with BVH quality High, on High). Ultra: every option at Ultra. Each option can be changed on its own later (In-game tab, or F10 while you play).')
    atlas = @('Experimental: Texture & Wait Tuning', 'Optional texture-budget and GPU-wait tuning switches. Each part is off unless ticked and takes effect at the next start.')
    mods = @('Mods', '')
    dlss5 = @('DLSS 5 (optional)', 'NVIDIA''s DLSS 5 neural rendering (DLSS-NR) re-lights and re-shades each frame after DLSS. It is optional and still buggy under velo. Use DLSS 5 puts in the model for your card: on an RTX 50 the standard build, which comes with velo; on RTX 20, 30 and 40 the FP16 build, which velo can''t include, from the GraphicsMods pack (GraphicsMods.7z, downloaded once from GitHub, or one you have): only its checked files are used.')
    dlss5tone = @('DLSS 5 calibration', 'How the DLSS 5 model''s picture is mixed into the game''s: drag a slider or type a number; the arrow puts the default back. These are taken at the next start (F10 shows them in the game).')
    done = @('All set', 'Press Play. The first start builds the game''s shaders once, which takes a few minutes; after that it starts straight away. Next time the launcher opens here; Setup wizard asks the questions again, and All options shows every setting.')
    home = @('velo', '')
}

# Any page of the wizard, from a list beside "Question n of m" (12 Dec, the user's): each question by its title.
$wzJump = New-Object System.Windows.Forms.ComboBox
$wzJump.DropDownStyle = 'DropDownList'
$wzJump.Location = New-Object System.Drawing.Point(350, 636); $wzJump.Size = New-Object System.Drawing.Size(380, 26)
$wzJump.FlatStyle = 'Flat'; $wzJump.BackColor = $Theme.Field; $wzJump.ForeColor = $Theme.Text
$wzJump.MaxDropDownItems = 20
$script:wzJumping = $false
foreach ($id in $wzOrder) { [void]$wzJump.Items.Add(('{0}. {1}' -f ([array]::IndexOf($wzOrder, $id) + 1), (T $wzText[$id][0]))) }
$wzJump.Add_SelectionChangeCommitted({
    if ($script:wzJumping -or $this.SelectedIndex -lt 0) { return }
    $to = $wzOrder[$this.SelectedIndex]
    # (Every page past the first needs the game's folder.)
    if ($to -ne 'folder' -and -not (Test-WizardFolder)) { Update-WizardStep; return }
    if ($to -ne $script:wzAt) { Show-WizardStep $to }
})
$tips.SetToolTip($wzJump, 'Go to any page of the wizard')
Add-FocusMark $wzJump
$wizard.Controls.Add($wzJump)
$p = New-WizardStep 'mode'
$wzModeWizard = New-WizardButton $p 'Set up with the wizard (recommended)' 0 0 520 {
    $script:mode = 'wizard'; try { Write-LauncherState } catch { }
    Show-WizardStep 'folder'
} $true
New-WizardButton $p 'All options: the full launcher, with a short tour' 0 72 520 {
    $script:mode = 'full'; try { Write-LauncherState } catch { }
    Hide-Wizard
    if (-not (Test-Path -LiteralPath $guideDone)) { Start-Guide }
} $true | Out-Null
# (The wizard's second question offers them too, once the game's folder is known.)
New-WizardButton $p 'Import saves from another build...' 0 144 520 { Show-SaveImporter } $true | Out-Null

$p = New-WizardStep 'folder'
$wzFolderState = New-Object System.Windows.Forms.Label
$wzFolderState.Location = New-Object System.Drawing.Point(2, 0)
$wzFolderState.Size = New-Object System.Drawing.Size(1000, 48)
$wzFolderState.ForeColor = $Theme.Text
$p.Controls.Add($wzFolderState)
$wzBrowse = New-WizardButton $p 'Choose the game''s folder...' 0 56 360 {
    $d = New-Object System.Windows.Forms.FolderBrowserDialog
    $d.Description = 'The GDK title folder: the one with MicrosoftGame.config'
    $have = Get-GameDir
    if (-not ($have -and (Test-Path -LiteralPath $have))) { $have = Find-GameDir }
    if ($have -and (Test-Path -LiteralPath $have)) { $d.SelectedPath = $have }
    if ($d.ShowDialog($form) -ne 'OK') { return }
    try { [void](Set-GameDir $d.SelectedPath 6>$null) } catch { }
    $gameBox.Text = [string](Get-GameDir)
    Update-Status
    Update-WizardStep
    if ((Get-GameDir) -and (Test-GameDir (Get-GameDir))) { [void]$wzNext.Focus() }
} $true

$p = New-WizardStep 'saves'
$wzSavesState = New-Object System.Windows.Forms.Label
$wzSavesState.Location = New-Object System.Drawing.Point(2, 0)
$wzSavesState.Size = New-Object System.Drawing.Size(1000, 48)
$wzSavesState.ForeColor = $Theme.Text
$p.Controls.Add($wzSavesState)
$wzSavesNewest = New-WizardButton $p 'Import the newest' 0 56 820 {
    $f = $script:wzFound | Select-Object -First 1
    if ($f) { Invoke-SaveImport $f.Path $f.Build }
    $script:wzFound = $null
    Update-WizardStep
} $true
$wzSavesPick = New-WizardButton $p 'Choose from every save found, or a folder or zip...' 0 128 820 {
    Show-SaveImporter
    $script:wzFound = $null
    Update-WizardStep
} $true
$script:wzFound = $null

$p = New-WizardStep 'input'
$wzPad = New-WizardButton $p 'Controller' 0 0 520 { Set-ChoiceValue 'kbm_controls' 'off'; Show-WizardStep (Get-WizardNext) } $true
$wzKbm = New-WizardButton $p 'Mouse and keyboard' 0 72 520 { Set-ChoiceValue 'kbm_controls' 'on'; Show-WizardStep (Get-WizardNext) } $true

# Controls (after "How will you play?"): what every key and button does, on a keyboard drawn here, and a
# click on a key to change it. Mouse and keyboard: the bindings of the Controls tab's grid ($grid, saved to
# bindings.ini as it changes) on a keyboard and a mouse, velo's own F-keys apart; a controller: the pad's
# buttons as the game uses them (its own; not changed here) and velo's chords. After native-truekeys' keycap
# idea (Night6767, MIT); the layout and wording are velo's.
# DualSense (after Controls, for a controller player): how the pad is connected (haptics need USB), and its
# options, each a list of the launcher's own (the Input tab's rows: one setting, two places).
$p = New-WizardStep 'dualsense'
$wzDs = New-DualSenseRows $p 0 0 2
function Update-WizardDualSense { Update-DualSenseRows }

$p = New-WizardStep 'controls'
$wzKeyPanel = New-Object System.Windows.Forms.Panel
# (258 high: the legend and its buttons below it at 262 were drawn over at 300.)
$wzKeyPanel.Location = New-Object System.Drawing.Point(0, 0); $wzKeyPanel.Size = New-Object System.Drawing.Size(1100, 258)
$wzKeyPanel.BackColor = $Theme.Back
$p.Controls.Add($wzKeyPanel)
$wzKeyInfo = New-Object System.Windows.Forms.Label
$wzKeyInfo.Location = New-Object System.Drawing.Point(0, 302); $wzKeyInfo.Size = New-Object System.Drawing.Size(1090, 52)
$wzKeyInfo.ForeColor = $Theme.Muted; $wzKeyInfo.Visible = $false
# (Its text is the page's description, above the keyboard: Update-WizardStep's 'controls'.)
$p.Controls.Add($wzKeyInfo)
$wzKeyLegend = New-Object System.Windows.Forms.Label
$wzKeyLegend.Location = New-Object System.Drawing.Point(0, 262); $wzKeyLegend.Size = New-Object System.Drawing.Size(700, 40)
$wzKeyLegend.ForeColor = $Theme.Muted
$wzKeyLegend.Text = 'Pink: the game''s keys (click one to change what it does). Gold: velo''s own keys. Red: one key on two controller buttons. Grey: free. Point at a key for everything it does.'
$p.Controls.Add($wzKeyLegend)
$wzKeyReset = New-WizardButton $p 'Default keys' 720 262 180 { $bPreset.PerformClick(); Update-WizardKeys }
$wzKeyAll = New-WizardButton $p 'Every binding (Controls tab)...' 910 262 190 { Hide-Wizard; $tabs.SelectedTab = $keysPage }
# (Hidden: the settings stay hidden until the wizard's last page; every binding is on the Controls tab from there.)
$wzKeyAll.Visible = $false
# The same warning as the Controls tab's (11 Dec).
$wzKeyWarn = New-Object System.Windows.Forms.Label
$wzKeyWarn.Location = New-Object System.Drawing.Point(0, 358); $wzKeyWarn.Size = New-Object System.Drawing.Size(1090, 22)
$wzKeyWarn.ForeColor = $Theme.Warn
$wzKeyWarn.Text = 'Keys follow the game''s Default control scheme. Turn aim assist, camera shake and the like off in the game''s own Controller settings: they are made for a pad and fight the mouse.'
$p.Controls.Add($wzKeyWarn)

# velo's own keys (not the game's; not changed here). F6 is the custom radio's.
$veloKeys = [ordered]@{
    'F4' = 'velo: optional plugin menu'
    'F6' = 'Custom radio: play / pause'
    'F7' = 'velo: first person on / off'
    'F9' = 'velo: performance panel'
    'F10' = 'velo: settings menu (F10)'
    'F11' = 'velo: HDR screenshot'
    'Ins' = 'velo: optional plugin menu'
}
# The keyboard, in key widths (u): rows of (label, bindings name, width); an empty name is a gap.
$kbRows = @(
    @(@('Esc', 'Esc', 1), @('', '', 1), @('F1', 'F1', 1), @('F2', 'F2', 1), @('F3', 'F3', 1), @('F4', 'F4', 1), @('', '', 0.5), @('F5', 'F5', 1), @('F6', 'F6', 1), @('F7', 'F7', 1), @('F8', 'F8', 1), @('', '', 0.5), @('F9', 'F9', 1), @('F10', 'F10', 1), @('F11', 'F11', 1), @('F12', 'F12', 1)),
    @(@('`', '0xC0', 1), @('1', '1', 1), @('2', '2', 1), @('3', '3', 1), @('4', '4', 1), @('5', '5', 1), @('6', '6', 1), @('7', '7', 1), @('8', '8', 1), @('9', '9', 1), @('0', '0', 1), @('-', '0xBD', 1), @('=', '0xBB', 1), @('Back', 'Backspace', 2), @('', '', 0.5), @('Ins', 'Ins', 1), @('Home', 'Home', 1), @('PgUp', 'PgUp', 1), @('', '', 0.5), @('N7', 'Num7', 1), @('N8', 'Num8', 1), @('N9', 'Num9', 1)),
    @(@('Tab', 'Tab', 1.5), @('Q', 'Q', 1), @('W', 'W', 1), @('E', 'E', 1), @('R', 'R', 1), @('T', 'T', 1), @('Y', 'Y', 1), @('U', 'U', 1), @('I', 'I', 1), @('O', 'O', 1), @('P', 'P', 1), @('[', '0xDB', 1), @(']', '0xDD', 1), @('\', '0xDC', 1.5), @('', '', 0.5), @('Del', 'Del', 1), @('End', 'End', 1), @('PgDn', 'PgDn', 1), @('', '', 0.5), @('N4', 'Num4', 1), @('N5', 'Num5', 1), @('N6', 'Num6', 1)),
    @(@('Caps', 'Caps', 1.75), @('A', 'A', 1), @('S', 'S', 1), @('D', 'D', 1), @('F', 'F', 1), @('G', 'G', 1), @('H', 'H', 1), @('J', 'J', 1), @('K', 'K', 1), @('L', 'L', 1), @(';', '0xBA', 1), @("'", '0xDE', 1), @('Enter', 'Enter', 2.25), @('', '', 4), @('N1', 'Num1', 1), @('N2', 'Num2', 1), @('N3', 'Num3', 1)),
    @(@('Shift', 'Shift', 2.25), @('Z', 'Z', 1), @('X', 'X', 1), @('C', 'C', 1), @('V', 'V', 1), @('B', 'B', 1), @('N', 'N', 1), @('M', 'M', 1), @(',', '0xBC', 1), @('.', '0xBE', 1), @('/', '0xBF', 1), @('Shift', 'Shift', 2.75), @('', '', 1.5), @('Up', 'Up', 1), @('', '', 1.5), @('N0', 'Num0', 2)),
    @(@('Ctrl', 'Ctrl', 1.5), @('Win', '', 1.25), @('Alt', 'Alt', 1.25), @('Space', 'Space', 7), @('Alt', 'Alt', 1.25), @('', '', 1.25), @('Ctrl', 'Ctrl', 1.5), @('', '', 0.5), @('Left', 'Left', 1), @('Down', 'Down', 1), @('Right', 'Right', 1))
)
$kbUnit = 40
$wzKeyCaps = [System.Collections.Generic.List[object]]::new()
$capFont = New-Object System.Drawing.Font('Segoe UI Semibold', 8)
$doFont = New-Object System.Drawing.Font('Segoe UI', 6.5)
function New-KeyCap([string]$label, [string]$name, [int]$x, [int]$y, [int]$w, [int]$h) {
    $b = New-Object System.Windows.Forms.Label
    $b.Location = New-Object System.Drawing.Point($x, $y); $b.Size = New-Object System.Drawing.Size($w, $h)
    $b.BorderStyle = 'FixedSingle'; $b.TextAlign = 'TopLeft'; $b.Padding = New-Object System.Windows.Forms.Padding(1)
    $b.Font = $doFont; $b.ForeColor = $Theme.Text; $b.BackColor = $Theme.Field
    $b.Tag = @($label, $name)
    $b.Cursor = [System.Windows.Forms.Cursors]::Hand
    $b.Add_Click({ Show-KeyMenu $this })
    $wzKeyPanel.Controls.Add($b)
    $wzKeyCaps.Add($b)
}
$ky = 0
foreach ($row in $kbRows) {
    $kx = 0.0
    foreach ($k in $row) {
        $w = [int]([double]$k[2] * $kbUnit) - 3
        if ($k[1] -or $k[0]) { New-KeyCap $k[0] $k[1] ([int]($kx * $kbUnit)) $ky $w ($kbUnit - 3) }
        $kx += [double]$k[2]
    }
    $ky += $kbUnit + $(if ($ky -eq 0) { 8 } else { 0 })
}
# The mouse, beside the keyboard: its buttons and wheel.
$mx = 916
foreach ($m in @(@('Left', 'Mouse1', 0, 0, 82, 70), @('Right', 'Mouse2', 86, 0, 82, 70), @('Middle', 'Mouse3', 58, 74, 52, 30), @('Wheel up', 'WheelUp', 0, 74, 54, 30), @('Wheel down', 'WheelDown', 114, 74, 54, 30), @('Side back', 'Mouse4', 0, 108, 82, 36), @('Side fwd', 'Mouse5', 86, 108, 82, 36))) {
    New-KeyCap $m[0] $m[1] ($mx + $m[2]) (48 + $m[3]) $m[4] $m[5]
}
$mouseHead = New-Object System.Windows.Forms.Label
$mouseHead.Text = 'Mouse (moves the camera)'; $mouseHead.Location = New-Object System.Drawing.Point($mx, 26); $mouseHead.AutoSize = $true; $mouseHead.ForeColor = $Theme.Muted
$wzKeyPanel.Controls.Add($mouseHead)

# What a key cap shows under its name: a few short words (a cap is about 7 letters wide, and a longer word
# broke in the middle: "Weapo / n slot 1"); the whole of it is in the key's tip.
$veloCapText = @{ 'F6' = 'Radio'; 'F7' = '1st person'; 'F9' = 'Perf panel'; 'F10' = 'Menu'; 'F11' = 'HDR shot' }
function Get-CapText([string]$what, [int]$width = 37) {
    $s = ($what -split ' / |; | \(| \[')[0].Trim()
    foreach ($r in @(@('^Weapon slot ', 'Weapon '), @('Weapon', 'Wpn'), @('vehicle', 'veh'), @('Vehicle', 'Veh'), @('previous', 'prev'), @('Previous', 'Prev'),
                     @('Objective', 'Obj'), @('objective', 'obj'), @('Headlights', 'Lights'), @('Camera', 'Cam'), @('camera', 'cam'), @('Interact', 'Use'),
                     @('Switch shoulder', 'Side'), @('Defence', 'Defend'), @('Quick throw', 'Throw'), @('Look behind', 'Look back'), @('Melee', 'Melee'), @('Holster', 'Holster'))) {
        $s = $s -replace $r[0], $r[1]
    }
    # About 5 pixels a letter in the caps' font: a longer word is cut with a stop.
    $fit = [Math]::Max(4, [int][Math]::Floor(($width - 4) / 5.2))
    $words = foreach ($w in ($s -split '\s+')) { if ($w.Length -gt $fit) { $w.Substring(0, $fit - 1) + '.' } else { $w } }
    ($words -join ' ')
}
# A binding token (Q, 0xBC, Num5, LCtrl...) and a drawn key's name: the same key?
function Test-SameKey([string]$token, [string]$name) {
    if (-not $name) { return $false }
    $t = $token.Trim() -replace '^Numpad', 'Num' -replace '^[LR](Shift|Ctrl|Alt)$', '$1'
    if ($t -eq $name) { return $true }
    # Hex and names for the same key: compare by the virtual key where one side is hex.
    $vk = { param($s) if ($s -match '^0x([0-9A-Fa-f]{1,2})$') { [Convert]::ToInt32($Matches[1], 16) } else { -1 } }
    $a = & $vk $t; $b = & $vk $name
    if ($a -ge 0 -and $b -lt 0) { return (Get-KeyName $a) -eq $name }
    if ($b -ge 0 -and $a -lt 0) { return (Get-KeyName $b) -eq $t }
    $false
}
# What a key does now: (row index, what) for each grid row with it among its keys, and the extra lines'
# (weapon slots, minigames) read from bindings.ini for show.
function Get-KeyUses([string]$name) {
    $uses = [System.Collections.Generic.List[object]]::new()
    $scheme = if ($cScheme.SelectedIndex -eq 1) { 'classic' } else { 'default' }
    for ($i = 0; $i -lt $rows.Count; $i++) {
        $keys = [string]$grid.Rows[$i].Cells['Keys'].Value
        if (-not $keys) { continue }
        if (-not (@($keys -split ',') | Where-Object { Test-SameKey $_ $name })) { continue }
        $r = $rows[$i]
        $what = if ($r[2] -eq 'act') { "$($r[1]) ($($r[4]))" } else {
            $a = $actions[$scheme][$r[2]]
            if ($a) { "$($a[0])$(if ($a[1] -and $a[1] -ne '-' -and $a[1] -ne $a[0]) { "; vehicle: $($a[1])" }) [$($r[1])]" } else { $r[1] }
        }
        $uses.Add(@($i, $what, $r[2] -ne 'act'))
    }
    if ($name -match '^[1-9]$') { $uses.Add(@(-1, "Weapon slot $name", $false)) }
    return , $uses
}
function Update-WizardKeys {
    $kbm = (Get-Choice 'kbm_controls') -eq 'on'
    $wzKeyPanel.Visible = $kbm; $wzKeyLegend.Visible = $kbm; $wzKeyReset.Visible = $kbm; $wzKeyAll.Visible = $false
    if (-not $kbm) { Update-WizardPad; return }
    $wzPadPs.Visible = $false; $wzPadXbox.Visible = $false
    $wzPadPanel.Visible = $false
    foreach ($b in $wzKeyCaps) {
        $label, $name = $b.Tag
        $uses = Get-KeyUses $name
        $velo = $veloKeys[$name]
        $pads = @($uses | Where-Object { $_[2] }).Count
        $b.BackColor = if ($velo) { [System.Drawing.Color]::FromArgb(120, 96, 30) } elseif ($pads -gt 1) { [System.Drawing.Color]::FromArgb(140, 45, 45) } elseif ($uses.Count) { $Theme.AccentDim } else { $Theme.Field }
        $first = if ($velo) { $veloCapText[$name] } elseif ($uses.Count) { Get-CapText $uses[0][1] ([int]($b.Width / [Math]::Max(0.5, [double]$script:uiScale))) } else { '' }
        $b.Text = "$label`n$first"
        $tip = @()
        if ($velo) { $tip += $velo }
        foreach ($u in $uses) { $tip += $u[1] }
        if ($pads -gt 1) { $tip += '(on two controller buttons: the game reads it for both)' }
        $tips.SetToolTip($b, $(if ($tip.Count) { "$label`r`n" + ($tip -join "`r`n") } else { "$label`r`nFree. Click to give it something to do." }))
    }
    $wzKeyInfo.Text = 'Every key as velo gives it to the game now (bindings.ini, the game''s Default control scheme). Click a key to change what it does: the change is saved at once, and the game takes it at its next start.'
}
# A key clicked: a menu of what it can do.
$wzKeyMenu = New-Object System.Windows.Forms.ContextMenuStrip
function Show-KeyMenu($cap) {
    $label, $name = $cap.Tag
    if (-not $name) { return }
    if ($veloKeys[$name]) { [void][System.Windows.Forms.MessageBox]::Show("$label is velo's own key: $($veloKeys[$name]).", 'velo'); return }
    $wzKeyMenu.Items.Clear()
    $head = $wzKeyMenu.Items.Add("$label does:"); $head.Enabled = $false
    $uses = Get-KeyUses $name
    foreach ($u in $uses) { $it = $wzKeyMenu.Items.Add("   $($u[1])"); $it.Enabled = $false }
    if (-not $uses.Count) { $it = $wzKeyMenu.Items.Add('   nothing yet'); $it.Enabled = $false }
    [void]$wzKeyMenu.Items.Add('-')
    $set = New-Object System.Windows.Forms.ToolStripMenuItem("Make $label do...")
    $scheme = if ($cScheme.SelectedIndex -eq 1) { 'classic' } else { 'default' }
    $groups = [ordered]@{ 'Moving and the camera' = @(); 'Controller buttons' = @() }
    for ($i = 0; $i -lt $rows.Count; $i++) {
        $r = $rows[$i]
        $g = if ($r[2] -in 'Move', 'Look') { 'Moving and the camera' } elseif ($r[2] -eq 'act') { $r[4] } else { 'Controller buttons' }
        if (-not $groups.Contains($g)) { $groups[$g] = @() }
        $a = $actions[$scheme][$r[2]]
        $text = if ($r[2] -eq 'act' -or $r[2] -in 'Move', 'Look') { $r[1] } elseif ($a) { "$($a[0]) [$($r[1])]" } else { $r[1] }
        $groups[$g] += , @($i, $text)
    }
    foreach ($g in $groups.Keys) {
        $sub = New-Object System.Windows.Forms.ToolStripMenuItem($g)
        foreach ($e in $groups[$g]) {
            $it = New-Object System.Windows.Forms.ToolStripMenuItem($e[1])
            $it.Tag = @($e[0], $name)
            $it.Add_Click({ Set-KeyToRow $this.Tag[1] $this.Tag[0] })
            [void]$sub.DropDownItems.Add($it)
        }
        [void]$set.DropDownItems.Add($sub)
    }
    [void]$wzKeyMenu.Items.Add($set)
    if ($uses.Count) {
        $clr = $wzKeyMenu.Items.Add("Take $label off everything")
        $clr.Tag = $name
        $clr.Add_Click({ Clear-KeyEverywhere $this.Tag })
    }
    $wzKeyMenu.Show($cap, (New-Object System.Drawing.Point(0, $cap.Height)))
}
# The key becomes the row's first key (its other keys kept, this one not twice), and leaves the other
# controller buttons (one key, one button); written to bindings.ini by the grid's save.
function Set-KeyToRow([string]$name, [int]$row) {
    $isPad = $rows[$row][2] -ne 'act'
    for ($i = 0; $i -lt $rows.Count; $i++) {
        if ($i -eq $row -or -not $isPad -or $rows[$i][2] -eq 'act') { continue }
        $keys = @(([string]$grid.Rows[$i].Cells['Keys'].Value -split ',') | ForEach-Object { $_.Trim() } | Where-Object { $_ })
        $left = @($keys | Where-Object { -not (Test-SameKey $_ $name) })
        if ($left.Count -ne $keys.Count) { $grid.Rows[$i].Cells['Keys'].Value = $left -join ', ' }
    }
    $keys = @(([string]$grid.Rows[$row].Cells['Keys'].Value -split ',') | ForEach-Object { $_.Trim() } | Where-Object { $_ -and -not (Test-SameKey $_ $name) })
    $grid.Rows[$row].Cells['Keys'].Value = (@($name) + $keys) -join ', '
    $grid.EndEdit() | Out-Null
    Request-Save
    Update-WizardKeys
}
function Clear-KeyEverywhere([string]$name) {
    for ($i = 0; $i -lt $rows.Count; $i++) {
        $keys = @(([string]$grid.Rows[$i].Cells['Keys'].Value -split ',') | ForEach-Object { $_.Trim() } | Where-Object { $_ })
        $left = @($keys | Where-Object { -not (Test-SameKey $_ $name) })
        if ($left.Count -ne $keys.Count) { $grid.Rows[$i].Cells['Keys'].Value = $left -join ', ' }
    }
    $grid.EndEdit() | Out-Null
    Request-Save
    Update-WizardKeys
}

# A controller: the pad's buttons as the game uses them (on foot; in a vehicle), and velo's own chords.
$wzPadPanel = New-Object System.Windows.Forms.Panel
$wzPadPanel.Location = New-Object System.Drawing.Point(0, 44); $wzPadPanel.Size = New-Object System.Drawing.Size(1100, 280)
$wzPadPanel.BackColor = $Theme.Back; $wzPadPanel.Visible = $false
$p.Controls.Add($wzPadPanel)
# Which controller the page names its buttons for: a DualSense (PlayStation) or an Xbox (XInput) pad. It
# decides only the names here and whether the DualSense page follows; the game's mapping is the same for both
# (the buttons are not changed by velo). First: what the button prompts say, else a PlayStation pad if one is
# connected, else Xbox.
$script:wzPadType = $null
$wzPadPs = New-WizardButton $p 'DualSense (PlayStation)' 0 0 300 { $script:wzPadType = 'ps'; Update-WizardPad }
$wzPadXbox = New-WizardButton $p 'Xbox (XInput)' 310 0 300 { $script:wzPadType = 'xbox'; Update-WizardPad }
$wzPadPs.Visible = $false; $wzPadXbox.Visible = $false
function Get-WizardPadType {
    if ($script:wzPadType) { return $script:wzPadType }
    $pr = Get-Choice 'prompts'
    if ($pr -eq 'playstation') { $script:wzPadType = 'ps' }
    elseif ($pr -eq 'xbox') { $script:wzPadType = 'xbox' }
    else {
        $s = $null; try { $s = Get-DualSenseLink } catch { }
        $script:wzPadType = if ($s -and ($s.Usb -or $s.Bluetooth)) { 'ps' } else { 'xbox' }
    }
    $script:wzPadType
}
function Update-WizardPad {
    $wzPadPanel.Visible = $true
    $wzPadPanel.Controls.Clear()
    $wzPadPs.Visible = $true; $wzPadXbox.Visible = $true
    $ps = (Get-WizardPadType) -eq 'ps'
    Set-WizardPicked @($wzPadPs, $wzPadXbox) $(if ($ps) { $wzPadPs } else { $wzPadXbox })
    $scheme = if ($cScheme.SelectedIndex -eq 1) { 'classic' } else { 'default' }
    $list = if ($ps) {
        @(@('LT', 'L2'), @('RT', 'R2'), @('LB', 'L1'), @('RB', 'R1'), @('A', 'Cross'), @('B', 'Circle'), @('X', 'Square'), @('Y', 'Triangle'),
            @('LS', 'L3 (left stick click)'), @('RS', 'R3 (right stick click)'), @('View', 'Create / touchpad click'), @('Menu', 'Options'),
            @('DpadUp', 'D-pad up'), @('DpadDown', 'D-pad down'), @('DpadLeft', 'D-pad left'), @('DpadRight', 'D-pad right'), @('Move', 'Left stick'), @('Look', 'Right stick'))
    } else {
        @(@('LT', 'LT'), @('RT', 'RT'), @('LB', 'LB'), @('RB', 'RB'), @('A', 'A'), @('B', 'B'), @('X', 'X'), @('Y', 'Y'),
            @('LS', 'LS (left stick click)'), @('RS', 'RS (right stick click)'), @('View', 'View'), @('Menu', 'Menu'),
            @('DpadUp', 'D-pad up'), @('DpadDown', 'D-pad down'), @('DpadLeft', 'D-pad left'), @('DpadRight', 'D-pad right'), @('Move', 'Left stick'), @('Look', 'Right stick'))
    }
    $i = 0
    foreach ($e in $list) {
        $a = $actions[$scheme][$e[0]]
        $col = [int][Math]::Floor($i / 9); $rowN = $i % 9
        $l = New-Object System.Windows.Forms.Label
        $l.Location = New-Object System.Drawing.Point((10 + $col * 545), (4 + $rowN * 30)); $l.Size = New-Object System.Drawing.Size(535, 26)
        $l.BackColor = $Theme.Field; $l.ForeColor = $Theme.Text; $l.TextAlign = 'MiddleLeft'
        $foot = if ($a) { $a[0] } else { '' }; $veh = if ($a -and $a[1] -and $a[1] -ne '-') { $a[1] } else { '' }
        $l.Text = "  $($e[1]):   $foot$(if ($veh -and $veh -ne $foot) { "     (vehicle: $veh)" })"
        $wzPadPanel.Controls.Add($l)
        $i++
    }
    $wzKeyInfo.Text = "The controller as the game uses it ($(if ($scheme -eq 'classic') { 'Classic' } else { 'Default' }) control scheme; change the scheme in the game's Settings > Controls). velo's own: View + Menu (or LB + RB + View) opens velo's settings menu (F10); PlayStation pads get their adaptive triggers, haptics and light bar."
}

function Set-WizardConsole([string]$mode) {
    if ($mode -eq 'auto') {
        Set-ChoiceValue '_console' 'x'
        if ($script:wzDisplaySetResolution) {
            Set-ChoiceValue 'resolution' 'default'
            $script:wzDisplaySetResolution = $false
        }
        $script:wzAutoConsole = $true
        $script:userSupersededPreset = $false
    } else {
        Set-ChoiceValue '_console' $mode
        $script:wzAutoConsole = $false
        $script:userSupersededPreset = $true
    }
    Show-WizardStep (Get-WizardNext)
}
$p = New-WizardStep 'console'
$wzAuto = New-WizardButton $p 'Auto (recommended: picks Low-End 6 GB / Series S / Series X from your GPU VRAM)' 0 0 620 { Set-WizardConsole 'auto' } $true
$wzX = New-WizardButton $p 'Xbox Series X: graphics cards with 12 GB or more' 0 72 620 { Set-WizardConsole 'x' } $true
$wzS = New-WizardButton $p 'Xbox Series S: graphics cards with 8 GB' 0 144 620 { Set-WizardConsole 's' } $true

$p = New-WizardStep 'display'
$l = New-Object System.Windows.Forms.Label
$l.Text = 'Monitor'; $l.Location = New-Object System.Drawing.Point(2, 6); $l.Size = New-Object System.Drawing.Size(120, 24); $l.ForeColor = $Theme.Text
$p.Controls.Add($l)
$wzMonitor = New-Object System.Windows.Forms.ComboBox
$wzMonitor.DropDownStyle = 'DropDownList'
$wzMonitor.Location = New-Object System.Drawing.Point(130, 2)
$wzMonitor.Size = New-Object System.Drawing.Size(520, 26)
$wzMonitor.FlatStyle = 'Flat'; $wzMonitor.BackColor = $Theme.Field; $wzMonitor.ForeColor = $Theme.Text
foreach ($i in $choices['monitor'].Tag) { [void]$wzMonitor.Items.Add($i[0]) }
$wzMonitor.Add_SelectedIndexChanged({ if ($wzMonitor.SelectedIndex -ge 0) { Set-ChoiceValue 'monitor' $choices['monitor'].Tag[$wzMonitor.SelectedIndex][1] } })
Add-FocusMark $wzMonitor
$p.Controls.Add($wzMonitor)
$wzBorderless = New-WizardButton $p 'Borderless fullscreen (recommended: quick to Alt+Tab)' 0 48 620 { Set-WizardDisplay 'on' } $true
$wzWindow = New-WizardButton $p 'In a window' 0 120 620 { Set-WizardDisplay 'off' } $true
function Set-WizardDisplay([string]$borderless) {
    # Keep display mode independent of overriding resolution=monitor when Auto console mode is selected,
    # so resolution stays 'default', $userSupersededPreset stays $false, and Test-ProfileOptionsPristine passes.
    if (-not $script:wzAutoConsole) {
        Set-ChoiceValue 'resolution' 'monitor'
        $script:wzDisplaySetResolution = $true
    }
    if ($gameChoices.Contains('borderless')) { Set-GameChoice 'borderless' $borderless }
    Show-WizardStep (Get-WizardNext)
}

$p = New-WizardStep 'pacing'
$wzSmooth = New-WizardButton $p 'Smooth: excellent frame times with settings your PC holds steadily' 0 72 720 { Set-ChoiceValue 'frame_pacing' 'smooth'; Show-WizardStep (Get-WizardNext) } $true
$wzUncapped = New-WizardButton $p 'Uncapped (recommended): lowest latency, as fast as the PC runs' 0 0 720 { Set-ChoiceValue 'frame_pacing' 'cap'; Show-WizardStep (Get-WizardNext) } $true
# RTX 20, 30 and 40: MFG Unlocker offered here (the graphics page has the same box).
$wzPaceMfg = New-WizardButton $p 'Enable DLSS multi frame generation (3x, 4x and more from the next start)' 0 210 720 {
    if (Test-MfgUnlockerAvailable $gpu $Bin) {
        Enable-WizardMfgUnlocker
        $wzPaceMfg.Text = 'DLSS MFG unlock: on (from the next start)'
    }
} $false
$wzPaceMfg.Visible = Test-MfgUnlockerAvailable $gpu $Bin
$wzPacingNote = New-Object System.Windows.Forms.Label
$wzPacingNote.Location = New-Object System.Drawing.Point(2, 150)
$wzPacingNote.Size = New-Object System.Drawing.Size(1000, 48)
$wzPacingNote.ForeColor = $Theme.Text
$p.Controls.Add($wzPacingNote)

$p = New-WizardStep 'threads'
$wzThreadsMax = [Math]::Max(1, [Environment]::ProcessorCount)
$wzThreads = New-Object System.Windows.Forms.TrackBar
$wzThreads.Location = New-Object System.Drawing.Point(0, 0)
$wzThreads.Size = New-Object System.Drawing.Size(720, 45)
$wzThreads.Minimum = 1
$wzThreads.Maximum = $wzThreadsMax
$wzThreads.TickFrequency = 1
$wzThreads.LargeChange = 2
$wzThreads.BackColor = $Theme.Back
$wzThreads.Value = [Math]::Max(1, $wzThreadsMax - 2)
$p.Controls.Add($wzThreads)
Add-FocusMark $wzThreads
$wzThreadsLabel = New-Object System.Windows.Forms.Label
$wzThreadsLabel.Location = New-Object System.Drawing.Point(2, 52)
$wzThreadsLabel.Size = New-Object System.Drawing.Size(1000, 26)
$wzThreadsLabel.ForeColor = $Theme.Text
$wzThreadsLabel.Font = New-Object System.Drawing.Font('Segoe UI', 11, [System.Drawing.FontStyle]::Bold)
$p.Controls.Add($wzThreadsLabel)
$wzThreadsWarn = New-Object System.Windows.Forms.Label
$wzThreadsWarn.Location = New-Object System.Drawing.Point(2, 84)
$wzThreadsWarn.Size = New-Object System.Drawing.Size(1000, 48)
$wzThreadsWarn.ForeColor = [System.Drawing.Color]::FromArgb(255, 80, 80)
$wzThreadsWarn.Font = New-Object System.Drawing.Font('Segoe UI', 10, [System.Drawing.FontStyle]::Bold)
$p.Controls.Add($wzThreadsWarn)
# The slider's number as Shader build threads (`compile_threads`); every thread in red, with the warning.
function Update-WizardThreads {
    $n = $wzThreads.Value
    $all = $n -ge $wzThreadsMax
    $wzThreadsLabel.Text = "$n of $wzThreadsMax threads$(if ($n -eq [Math]::Max(1, $wzThreadsMax - 2)) { ' (default)' })"
    $wzThreadsLabel.ForeColor = if ($all) { [System.Drawing.Color]::FromArgb(255, 80, 80) } else { $Theme.Text }
    $wzThreadsWarn.Text = if ($all) { 'May affect system responsiveness, or crash if CPU cooling is not sufficient. Use at your own risk.' } else { '' }
    if ($script:wzAt -eq 'threads') { Set-ChoiceValue 'compile_threads' ([string]$n) }
}
$wzThreads.Add_ValueChanged({ Update-WizardThreads })
Update-WizardThreads
# Older or low-end CPUs (8 threads or fewer, Intel Core before the 10th generation, Ryzen 1000 and 2000, or a laptop's
# CPU): the three audio switches suggested, one click.
function Get-CpuLowEnd {
    try {
        $c = @(Get-CimInstance Win32_Processor -ErrorAction Stop)[0]
        $name = [string]$c.Name
        $why = @()
        if ([int]$c.NumberOfLogicalProcessors -le 8) { $why += "$($c.NumberOfLogicalProcessors) threads" }
        if ($name -match 'Core\(TM\)\s+i[3579]-([2-9])\d{3}' -or $name -match 'Core\(TM\)\s+i[3579]-[2-9]\d{3}[A-Z]*\b') { $why += 'an Intel Core before the 10th generation' }
        if ($name -match 'Ryzen\s+[3579]\s+[12]\d{3}') { $why += 'a first or second generation Ryzen' }
        if ($name -match '\d{4,5}(U|H|HS|HX|HK|P|M|G\d)\b' -or $name -match 'Mobile|Laptop') { $why += 'a laptop CPU' }
        elseif (@(Get-CimInstance Win32_Battery -ErrorAction SilentlyContinue).Count -gt 0) { $why += 'a laptop (battery)' }
        if ($why.Count) { return ,@($name.Trim(), ($why -join ', ')) }
    } catch { }
    $null
}
$script:wzCpuLow = Get-CpuLowEnd
$wzCpuNote = New-Object System.Windows.Forms.Label
$wzCpuNote.Location = New-Object System.Drawing.Point(2, 140)
$wzCpuNote.Size = New-Object System.Drawing.Size(1000, 44)
$wzCpuNote.ForeColor = $Theme.Warn
$p.Controls.Add($wzCpuNote)
$wzCpuOn = New-WizardButton $p 'Turn on the audio switches for CPU-bound PCs (recommended for this CPU)' 0 188 720 {
    foreach ($k in 'apu_workers', 'dsp_thread', 'xma_pool') { Set-ChoiceValue $k 'on' }
    Update-WizardCpu
} $false
function Update-WizardCpu {
    $show = [bool]$script:wzCpuLow
    $wzCpuNote.Visible = $show; $wzCpuOn.Visible = $show
    if (-not $show) { return }
    $on = @('apu_workers', 'dsp_thread', 'xma_pool' | Where-Object { (Get-Choice $_) -eq 'on' }).Count -eq 3
    $wzCpuNote.Text = "This CPU ($($script:wzCpuLow[0])) looks older or low end: $($script:wzCpuLow[1]). Moving the game's audio work off its own thread helps such CPUs keep up (less crackle and fewer late frames)." + $(if ($on) { ' On.' } else { '' })
    $wzCpuOn.Enabled = -not $on
}
Update-WizardCpu

$p = New-WizardStep 'shaders'
$wzShAll = New-WizardButton $p 'All before you play: fewest stutters, longest wait (recommended)' 0 0 820 { Set-ChoiceValue 'precompile' 'on'; Set-ChoiceValue 'pipeline_hold' 'all'; Show-WizardStep (Get-WizardNext) } $true
$wzShDrawn = New-WizardButton $p 'Only those drawn before: in sooner, the rest built while you play (some stutter)' 0 72 820 { Set-ChoiceValue 'precompile' 'off'; Set-ChoiceValue 'pipeline_hold' 'drawn'; Show-WizardStep (Get-WizardNext) } $true
# Video memory priorities, with the shaders' question (both trade video memory and waits for smoother play).
$wzVram = New-Object System.Windows.Forms.CheckBox
$wzVram.Text = 'Keep screen surfaces in video memory first (uses more video memory)'
$wzVram.Location = New-Object System.Drawing.Point(2, 156)
$wzVram.Size = New-Object System.Drawing.Size(820, 26)
$wzVram.ForeColor = $Theme.Text
$wzVram.Add_Click({ Set-ChoiceValue 'vram_priority' $(if ($wzVram.Checked) { 'on' } else { 'off' }) })
Add-FocusMark $wzVram
$p.Controls.Add($wzVram)
$wzVramNote = New-Object System.Windows.Forms.Label
$wzVramNote.Text = 'Best with 16 GB of video memory or more; on by default above 12 GB. On smaller cards it can take memory the game needs and lower the frame rate.'
$wzVramNote.Location = New-Object System.Drawing.Point(2, 184); $wzVramNote.Size = New-Object System.Drawing.Size(820, 40)
$wzVramNote.ForeColor = $Theme.Muted
$p.Controls.Add($wzVramNote)

$p = New-WizardStep 'graphics'
$wzG1 = New-WizardButton $p '' 0 0 720 { Set-WizardGraphics 1 } $true
$wzG2 = New-WizardButton $p '' 0 72 720 { Set-WizardGraphics 2 } $true
$wzG3 = New-WizardButton $p '' 0 144 720 { Set-WizardGraphics 3 } $true
$wzG4 = New-WizardButton $p '' 0 216 720 { Set-WizardGraphics 4 } $true
# The NVIDIA shader heap: set by the wizard itself the first time it shows this page on an NVIDIA card that
# needs it (one administrator prompt); the button stays for a second try if that prompt was declined.
function Invoke-WizardHeap {
    $form.Cursor = [System.Windows.Forms.Cursors]::WaitCursor
    try { [void](Set-ShaderHeap -Yes -ExePath (Get-ActiveVeloExe -BinDir $Bin -RootDir $Root) 6>$null) } catch { } finally { $form.Cursor = [System.Windows.Forms.Cursors]::Default }
    Update-Status
    Update-WizardStep
}
$script:wzHeapAsked = $false
$wzHeap = New-WizardButton $p 'REQUIRED: Apply 2048 MiB NVIDIA Shader Heap (Admin) -- build will crash without it' 0 308 720 { Invoke-WizardHeap } $false
$wzMfgCard = Test-MfgUnlockerAvailable $gpu $Bin
$wzMfg = New-Object System.Windows.Forms.CheckBox
$wzMfg.Text = 'DLSS multi frame generation (3x, 4x and more from the next start)'
$wzMfg.Location = New-Object System.Drawing.Point(2, 372)
$wzMfg.Size = New-Object System.Drawing.Size(900, 26)
$wzMfg.ForeColor = $Theme.Text
$wzMfg.Visible = $wzMfgCard
$wzMfg.Add_Click({
    if ($wzMfg.Checked -and (Test-MfgUnlockerAvailable $gpu $Bin)) { Enable-WizardMfgUnlocker }
    else { $wzMfg.Checked = $false; Set-ChoiceValue 'mfg_unlocker' 'off' }
})
Add-FocusMark $wzMfg
$p.Controls.Add($wzMfg)
# This card's maker's choices: what each of the three buttons sets (upscaler, frame generator, XeSS).
# Intel's first also turns the game's frame generation on, with FSR's: XeSS's takes its place where it
# runs, and where XeSS could not be fetched FSR still generates (before, frame generation was left off).
$wzMaker = if ($mine) { $mine } else { 'amd' }
$wzGraphics = @{
    nvidia = @(@('DLSS Ray Reconstruction and frame generation (recommended on RTX 40 and 50)', 'dlss-rr', 'default', ''), @('DLSS and frame generation (RTX 40 and 50)', 'dlss', 'default', ''), @('DLSS, no frame generation (RTX 20 and 30)', 'dlss', '', ''), @('The game''s own upscaling', 'default', '', ''))
    amd = @(@('FSR and frame generation (recommended)', 'fsr', 'fsr', ''), @('FSR, no frame generation', 'fsr', '', ''), @('The game''s own upscaling', 'default', '', ''))
    intel = @(@('FSR upscaling and XeSS frame generation (recommended)', 'fsr', 'fsr', '2'), @('FSR, no frame generation', 'fsr', '', 'off'), @('The game''s own upscaling', 'default', '', 'off'))
}
function Enable-WizardMfgUnlocker {
    Set-ChoiceValue 'mfg_unlocker' 'on'
    if ($choices.Contains('streamline')) { Set-ChoiceValue 'streamline' 'on' }
    if ($gameChoices.Contains('frame_generator') -and (Get-GameValue 'frame_generator') -in '', 'default') {
        Set-GameChoice 'frame_generator' 'dlss'
    }
    if (-not (Test-FrameGenerationEnabled (Get-GameValue 'frame_generation'))) {
        $v = Get-FgValue $true
        if ($v) { Set-GameChoice 'frame_generation' $v }
    }
}
# frame_generation's value for on (the first that generates) or off, as the game's settings file lists them.
function Get-FgValue([bool]$on) {
    if (-not $gameChoices.Contains('frame_generation')) { return $null }
    $vals = @($gameChoices['frame_generation'].Tag | ForEach-Object { [string]$_[1] })
    if ($on) { $vals | Where-Object { $_ -notin 'off', 'default', '0', 'none', '1x', '1' } | Select-Object -First 1 }
    else { $vals | Where-Object { $_ -in 'off', '0', 'none', '1x' } | Select-Object -First 1 }
}
function Set-WizardGraphics([int]$n) {
    Set-WizardGraphicsValues $n
    Show-WizardStep (Get-WizardNext)
}
# Choice $n of the page (1: the recommended) set, without moving on.
function Set-WizardGraphicsValues([int]$n) {
    $g = $wzGraphics[$wzMaker][$n - 1]
    if ($gameChoices.Contains('upscaler')) { Set-GameChoice 'upscaler' $g[1] }
    $fgOn = [bool]$g[2]
    if ($fgOn -and $gameChoices.Contains('frame_generator')) { Set-GameChoice 'frame_generator' $g[2] }
    $v = Get-FgValue $fgOn
    if ($v) { Set-GameChoice 'frame_generation' $v }
    if ($g[3] -and $choices.Contains('xess_fg')) { Set-ChoiceValue 'xess_fg' $g[3] }
    if (Get-Command Sync-MakerPicks -ErrorAction SilentlyContinue) { Sync-MakerPicks }
}

$p = New-WizardStep 'hdr'
$wzSdr = New-WizardButton $p 'Off: SDR (any monitor)' 0 0 620 { Set-ChoiceValue 'hdr' 'off'; Show-WizardStep (Get-WizardNext) } $true
$wzHdr = New-WizardButton $p 'On: HDR10 (an HDR monitor, with Windows'' HDR on)' 0 72 620 { Set-ChoiceValue 'hdr' 'on'; Show-WizardStep (Get-WizardNext) } $true

# HDR on: RenoDX's tone mapping and grading, each row the same option as the Display tab's (the launcher's
# own in options.ini, the game's in its settings file), beside a reference picture from the game
# (bin\wizard\hdr-reference.png, when there is one).
$p = New-WizardStep 'hdrtone'
$wzHdrRows = @()
$wzHdrSliders = @()
$wy = 0
$inv = [Globalization.CultureInfo]::InvariantCulture
# The tone mapper: a list (a method, not an amount). Every other row a slider dragged left to right, its value
# beside it, ↺ for its default; the picture follows as it moves. Each: source, key, name, lowest, highest,
# step, decimals, the default's value, the default's slider place, the word at the slider's left end (where
# that end is a setting of its own: the monitor's own peak).
$hdrSliderSpecs = @(
    @('opt', 'hdr_max_nits', 'Peak brightness', 200, 4000, 10, 0, 'display', 1000, 'nits'),
    @('game', 'hdr_game_nits', 'Scene brightness (paper white)', 80, 500, 5, 0, 'default', 203, 'nits'),
    @('opt', 'hdr_paper_white', 'Menu and HUD brightness', 80, 500, 5, 0, '150', 150, 'nits'),
    @('game', 'hdr_exposure', 'Exposure', 0.1, 3, 0.1, 1, 'default', 1, ''),
    @('game', 'hdr_contrast', 'Contrast', 0.5, 1.5, 0.1, 1, 'default', 1, ''),
    @('game', 'hdr_saturation', 'Saturation', 0, 2, 0.1, 1, 'default', 1, ''),
    @('game', 'hdr_shadows', 'Shadows', 0.1, 2, 0.1, 1, 'default', 1, ''),
    @('game', 'hdr_highlights', 'Highlights', 0.1, 2, 0.1, 1, 'default', 1, ''),
    @('game', 'hdr_black_floor', 'Black floor', 0, 0.5, 0.01, 2, 'default', 0, ''),
    @('game', 'hdr_dither', 'Dither (against banding)', 0, 4, 0.01, 2, 'default', 1, 'steps')
)
# The preview drawn once the slider rests a moment (each step drew it: the drag stuttered).
$wzHdrRedraw = New-Object System.Windows.Forms.Timer
$wzHdrRedraw.Interval = 120
$wzHdrRedraw.Add_Tick({ $this.Stop(); Update-HdrPreview })
# The number a default stands for: the monitor's own peak (as Windows reports it), else the row's.
function Get-HdrDefaultNumber($s) {
    if ($s.Key -eq 'hdr_max_nits') { [void](Test-HdrDisplay); if ($script:monitorPeak) { return [double]$script:monitorPeak } }
    $s.DefaultAt
}
function Format-HdrNumber($s, [double]$v) { $v.ToString("F$($s.Dec)", $inv) }
# The row as the setting is: the number in the box (always a number), "(default)" beside it when it is.
function Sync-HdrSlider($s) {
    $raw = [string]$(if ($s.Src -eq 'opt') { Get-Choice $s.Key } else { Get-GameValue $s.Key })
    $n = 0.0
    $isDefault = -not $raw -or $raw -eq $s.Default -or $raw -eq 'default'
    $v = if (-not $isDefault -and [double]::TryParse($raw, [Globalization.NumberStyles]::Float, $inv, [ref]$n)) { $n } else { Get-HdrDefaultNumber $s }
    $script:hdrSyncing = $true
    try {
        $s.Bar.Value = [Math]::Max($s.Bar.Minimum, [Math]::Min($s.Bar.Maximum, [int][Math]::Round($v / $s.Step)))
        $s.Box.Text = Format-HdrNumber $s $v; $s.Shown = $s.Box.Text
    } finally { $script:hdrSyncing = $false }
    # (Room for one word: "(default)" where it is, else the unit.)
    $s.Note.Text = if ($isDefault) { '(default)' } else { $s.Unit }
}
# A number for the row: kept within its range, written, the row and the picture after it.
function Set-HdrSliderNumber($s, [double]$v, [switch]$Later) {
    $v = [Math]::Max($s.Min, [Math]::Min($s.Max, $v))
    $text = Format-HdrNumber $s $v
    if ($s.Src -eq 'opt') { Set-ChoiceValue $s.Key $text } else { Set-GameChoice $s.Key $text }
    Sync-HdrSlider $s
    if ($Later) { $wzHdrRedraw.Stop(); $wzHdrRedraw.Start() } else { Update-HdrPreview }
}
foreach ($sp in @(, @('opt', 'hdr_tonemap', 'Tone mapping')) + $hdrSliderSpecs) {
    $src = if ($sp[0] -eq 'opt') { $choices[$sp[1]] } else { $gameChoices[$sp[1]] }
    if (-not $src) { continue }
    $l = New-Object System.Windows.Forms.Label
    $l.Text = $sp[2]; $l.Location = New-Object System.Drawing.Point(2, ($wy + 6)); $l.Size = New-Object System.Drawing.Size(230, 24); $l.ForeColor = $Theme.Text
    $p.Controls.Add($l)
    if ($sp[1] -eq 'hdr_tonemap') {
        $c = New-Object System.Windows.Forms.ComboBox
        $c.DropDownStyle = 'DropDownList'
        $c.Location = New-Object System.Drawing.Point(240, ($wy + 2)); $c.Size = New-Object System.Drawing.Size(360, 26)
        $c.FlatStyle = 'Flat'; $c.BackColor = $Theme.Field; $c.ForeColor = $Theme.Text
        foreach ($i in $src.Tag) { [void]$c.Items.Add($i[0]) }
        $c.Tag = @($sp[0], $sp[1])
        $c.Add_SelectionChangeCommitted({
            $from = $choices[$this.Tag[1]]
            Set-ChoiceValue $this.Tag[1] $from.Tag[$this.SelectedIndex][1]
            Update-HdrPreview
        })
        Add-FocusMark $c
        $p.Controls.Add($c)
        $wzHdrRows += , @($sp[0], $sp[1], $c)
        $wy += 36
        continue
    }
    $bar = New-Object System.Windows.Forms.TrackBar
    $bar.AutoSize = $false
    $bar.Location = New-Object System.Drawing.Point(234, $wy); $bar.Size = New-Object System.Drawing.Size(214, 34)
    $bar.Minimum = [int][Math]::Round($sp[3] / $sp[5]); $bar.Maximum = [int][Math]::Round($sp[4] / $sp[5])
    $bar.TickStyle = 'None'; $bar.SmallChange = 1; $bar.LargeChange = 1
    $bar.BackColor = $Theme.Back
    # The number, to read and to type (Enter, or leaving the box, takes it).
    $box = New-Object System.Windows.Forms.TextBox
    $box.Location = New-Object System.Drawing.Point(452, ($wy + 4)); $box.Size = New-Object System.Drawing.Size(58, 24)
    $box.BackColor = $Theme.Field; $box.ForeColor = $Theme.Heading; $box.BorderStyle = 'FixedSingle'; $box.TextAlign = 'Right'
    $note = New-Object System.Windows.Forms.Label
    $note.Location = New-Object System.Drawing.Point(512, ($wy + 7)); $note.Size = New-Object System.Drawing.Size(56, 22); $note.ForeColor = $Theme.Muted
    $reset = New-Object System.Windows.Forms.Button
    $reset.Text = [string][char]0x21BA; $reset.Location = New-Object System.Drawing.Point(568, ($wy + 3)); $reset.Size = New-Object System.Drawing.Size(32, 26)
    $reset.FlatStyle = 'Flat'; $reset.BackColor = $Theme.Field; $reset.ForeColor = $Theme.Text; $reset.FlatAppearance.BorderColor = $Theme.Border
    $s = [pscustomobject]@{ Src = $sp[0]; Key = $sp[1]; Min = [double]$sp[3]; Max = [double]$sp[4]; Step = [double]$sp[5]; Dec = [int]$sp[6]; Default = [string]$sp[7]; DefaultAt = [double]$sp[8]; Unit = [string]$sp[9]; Bar = $bar; Box = $box; Note = $note; Shown = '' }
    $bar.Tag = $s; $reset.Tag = $s; $box.Tag = $s
    $tips.SetToolTip($reset, "$($sp[2]): back to the default")
    $tips.SetToolTip($box, "Type a number from $($sp[3]) to $($sp[4]), then Enter")
    $bar.Add_Scroll({ if (-not $script:hdrSyncing) { Set-HdrSliderNumber $this.Tag ($this.Value * $this.Tag.Step) -Later } })
    $box.Add_KeyDown({
        param($o, $e)
        if ($e.KeyCode -eq 'Enter') { $e.SuppressKeyPress = $true; $n = 0.0; if ([double]::TryParse($o.Text.Replace(',', '.'), [Globalization.NumberStyles]::Float, $inv, [ref]$n)) { Set-HdrSliderNumber $o.Tag $n } else { Sync-HdrSlider $o.Tag } }
    })
    # Leaving the box writes only a number that was changed (passing through a default row keeps it default).
    $box.Add_Leave({
        $n = 0.0
        if ($this.Text -eq $this.Tag.Shown) { return }
        if ([double]::TryParse($this.Text.Replace(',', '.'), [Globalization.NumberStyles]::Float, $inv, [ref]$n)) { Set-HdrSliderNumber $this.Tag $n } else { Sync-HdrSlider $this.Tag }
    })
    $reset.Add_Click({
        $s = $this.Tag
        if ($s.Src -eq 'opt') { Set-ChoiceValue $s.Key $s.Default } else { Set-GameChoice $s.Key $s.Default }
        Sync-HdrSlider $s
        Update-HdrPreview
    })
    Add-FocusMark $reset
    $p.Controls.Add($bar); $p.Controls.Add($box); $p.Controls.Add($note); $p.Controls.Add($reset)
    $wzHdrSliders += $s
    $wy += 36  # (36: the dither row made eleven, 12 Dec; at 40 the last ran into the buttons)
}
# The picture: an HDR screenshot of the player's own (F11 in play, hdrcalibration\), tone mapped here with
# the settings on the left as they change (hdrshots.ps1), or the reference picture.
$wzHdrShot = New-Object System.Windows.Forms.ComboBox
$wzHdrShot.DropDownStyle = 'DropDownList'
$wzHdrShot.Location = New-Object System.Drawing.Point(640, 0); $wzHdrShot.Size = New-Object System.Drawing.Size(250, 26)
$wzHdrShot.FlatStyle = 'Flat'; $wzHdrShot.BackColor = $Theme.Field; $wzHdrShot.ForeColor = $Theme.Text
$p.Controls.Add($wzHdrShot)
$wzHdrRefreshBtn = New-WizardButton $p 'Refresh' 896 0 76 { Update-HdrShotList; Update-HdrPreview }
$wzHdrRefreshBtn.Height = 26
$tips.SetToolTip($wzHdrRefreshBtn, 'Rescan hdrcalibration\ for new F11 HDR calibration screenshots (.lhdr).')
$wzHdrFullBtn = New-WizardButton $p 'Full screen' 978 0 102 { Enter-HdrFull }
$wzHdrFullBtn.Height = 26
$tips.SetToolTip($wzHdrFullBtn, 'The picture across the whole screen, with these settings over it (Esc to come back, H to hide them).')
$wzHdrPic = New-Object System.Windows.Forms.PictureBox
$wzHdrPic.Location = New-Object System.Drawing.Point(640, 34)
$wzHdrPic.Size = New-Object System.Drawing.Size(440, 248)
$wzHdrPic.SizeMode = 'Zoom'
$wzHdrPic.BackColor = $Theme.Field
$hdrRef = Join-Path $PSScriptRoot 'wizard\hdr-reference.png'
$script:hdrRefImage = $null
if (Test-Path -LiteralPath $hdrRef) { try { $script:hdrRefImage = [System.Drawing.Image]::FromFile($hdrRef) } catch { } }
$p.Controls.Add($wzHdrPic)
$wzHdrPicNote = New-Object System.Windows.Forms.Label
$wzHdrPicNote.Location = New-Object System.Drawing.Point(640, 288); $wzHdrPicNote.Size = New-Object System.Drawing.Size(440, 120)
$wzHdrPicNote.ForeColor = $Theme.Muted
$p.Controls.Add($wzHdrPicNote)
$script:hdrShots = @()
$script:hdrShotCache = @{}
# The list: the screenshots in hdrcalibration\ (newest first), then the reference picture.
function Update-HdrShotList {
    $prevPath = if ($wzHdrShot.SelectedIndex -ge 0 -and $wzHdrShot.SelectedIndex -lt $script:hdrShots.Count) { $script:hdrShots[$wzHdrShot.SelectedIndex].FullName } else { '' }
    $script:hdrShots = @(Get-HdrShots $Root)
    $live = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($f in $script:hdrShots) { [void]$live.Add($f.FullName) }
    foreach ($k in @($script:hdrShotCache.Keys)) { if (-not $live.Contains($k)) { $script:hdrShotCache.Remove($k) } }
    $wzHdrShot.Items.Clear()
    $pick = 0
    for ($idx = 0; $idx -lt $script:hdrShots.Count; $idx++) {
        $f = $script:hdrShots[$idx]
        [void]$wzHdrShot.Items.Add("Your screenshot, $($f.LastWriteTime.ToString('d MMM yyyy HH:mm'))")
        if ($prevPath -and $f.FullName -ieq $prevPath) { $pick = $idx }
    }
    [void]$wzHdrShot.Items.Add('The reference picture')
    $wzHdrShot.SelectedIndex = $pick
}
# A setting's number as the calibration rows hold it ('default' or none: `fallback`).
function Get-HdrNumber([string]$from, [string]$key, [double]$fallback) {
    $v = if ($from -eq 'opt') { if ($choices.Contains($key)) { Get-Choice $key } } else { if ($gameChoices.Contains($key)) { Get-GameChoice $key } }
    $n = 0.0
    if ($v -and [double]::TryParse([string]$v, [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$n)) { return $n }
    $fallback
}
# The picture again with the settings as they are now.
$script:hdrPreviewFile = Join-Path ([IO.Path]::GetTempPath()) "velo-hdr-preview-$PID.lsrg"
$script:hdrPreviewWatch = Join-Path ([IO.Path]::GetTempPath()) "velo-hdr-view-preview-$PID.txt"
$script:hdrPreviewView = $null
$form.Add_FormClosed({ Stop-HdrView $script:hdrPreviewView; Remove-Item -LiteralPath $script:hdrPreviewFile, $script:hdrPreviewWatch -Force -ErrorAction SilentlyContinue })
function Update-HdrPreview {
    $i = $wzHdrShot.SelectedIndex
    if ($i -lt 0 -or $i -ge $script:hdrShots.Count) {
        Set-HdrWatch $script:hdrPreviewWatch ''
        $wzHdrPic.Image = $script:hdrRefImage
        if ($script:hdrFull) { $script:hdrFull.Box.BackgroundImage = $script:hdrRefImage }
        $shotsDir = Join-Path $Root 'screenshots'
        $hasJxr = (Test-Path -LiteralPath $shotsDir) -and (@(Get-ChildItem -LiteralPath $shotsDir -Filter '*.jxr' -File -ErrorAction SilentlyContinue).Count -gt 0)
        $wzHdrPicNote.Text = if ($hasJxr) {
            'HDR screenshots (.jxr) were found in screenshots\, but hdrcalibration\ has no .lhdr calibration captures yet. Make sure HDR and an HDR tone mapper (not Off) are enabled when pressing F11 in play, then click Refresh.'
        } elseif ($script:hdrRefImage) {
            'The game with RenoDRT at the reference settings (an SDR picture of it: your monitor shows the real thing in play). Press F11 in play (HDR on) to take your own: they show here, tone mapped live as you change the settings.'
        } else {
            'Press F11 in play (HDR on) to save an HDR screenshot: it shows here, tone mapped live with the settings on the left. (They are kept in the hdrcalibration folder.)'
        }
        return
    }
    $f = $script:hdrShots[$i]
    $shot = $script:hdrShotCache[$f.FullName]
    if (-not $shot) {
        try { $shot = [VeloHdrShot]::Load($f.FullName) } catch { $shot = $null }
        if (-not $shot) { $wzHdrPic.Image = $null; $wzHdrPicNote.Text = "This screenshot could not be read: $($f.Name)"; return }
        $script:hdrShotCache[$f.FullName] = $shot
    }
    $tm = switch (Get-Choice 'hdr_tonemap') { 'aces' { 2 } 'dice' { 3 } 'reinhard' { 4 } 'game' { 0 } 'off' { 0 } default { 1 } }
    $shot.ToneMapper = $tm
    # The peak: the setting's, or the monitor's as the game had it at the shot.
    $shot.Peak = [float](Get-HdrNumber 'opt' 'hdr_max_nits' $shot.PeakNits)
    $shot.Game = [float](Get-HdrNumber 'game' 'hdr_game_nits' 203)
    $shot.Exposure = [float](Get-HdrNumber 'game' 'hdr_exposure' 1)
    $shot.Highlights = [float](Get-HdrNumber 'game' 'hdr_highlights' 1)
    $shot.Shadows = [float](Get-HdrNumber 'game' 'hdr_shadows' 1)
    $shot.Contrast = [float](Get-HdrNumber 'game' 'hdr_contrast' 1)
    $shot.Saturation = [float](Get-HdrNumber 'game' 'hdr_saturation' 1)
    $shot.HighlightSaturation = [float](Get-HdrNumber 'game' 'hdr_highlight_saturation' 1)
    $shot.Blowout = [float](Get-HdrNumber 'game' 'hdr_blowout' 0)
    $shot.Flare = [float](Get-HdrNumber 'game' 'hdr_black_floor' 0)
    $shot.HueCorrection = [float](Get-HdrNumber 'game' 'hdr_hue_correction' 1)
    $shot.GradeStrength = [float](Get-HdrNumber 'game' 'hdr_grade_strength' 1)
    $old = $wzHdrPic.Image
    try { $wzHdrPic.Image = $shot.Render($script:hdrRenderW) } catch { $wzHdrPicNote.Text = "Not drawn: $($_.Exception.Message)"; return }
    if ($script:hdrFull) { $script:hdrFull.Box.BackgroundImage = $wzHdrPic.Image }
    if ($old -and $old -ne $script:hdrRefImage) { $old.Dispose() }
    # With Windows HDR on, the same picture in HDR over it (velo.exe hdr-view), written again as settings change.
    # (Only while the page is on screen: the viewer is a velo.exe process, which holds bin\velo.exe open.)
    if ($wzHdrPic.Visible -and (Test-HdrDisplay)) {
        try {
            $shot.WriteScRgb($script:hdrRenderW, $script:hdrPreviewFile)
            Set-HdrWatch $script:hdrPreviewWatch $script:hdrPreviewFile
            if (-not $script:hdrPreviewView -or $script:hdrPreviewView.HasExited) { $script:hdrPreviewView = Start-HdrView $wzHdrPic $script:hdrPreviewWatch }
            $wzHdrPicNote.Text = "Your screenshot in HDR (Windows HDR is on), tone mapped with the settings on the left as they change, to $([int]$shot.Peak) nits (paper white $([int]$shot.Game)): as your monitor shows the game. The vignette and the HUD are not in it."
            return
        } catch { }
    }
    $wzHdrPicNote.Text = "Your screenshot, tone mapped with the settings on the left as they change, to $([int]$shot.Peak) nits (paper white $([int]$shot.Game)). An SDR view of the HDR picture: the peak shows as white, so it looks flatter than on your HDR monitor; compare highlights, shadows and colour. The vignette and the HUD are not in it."
}
$wzHdrShot.Add_SelectedIndexChanged({ Update-HdrPreview })
# The width the preview is drawn at: the page's, or the screen's in full screen.
$script:hdrRenderW = 880
# ---- Full screen: the picture across the whole launcher window (borderless over the screen; still this
# window, never one of its own), the settings over it in a see-through panel at the bottom left. The rows
# are the page's own controls, moved there and back. Esc comes back, H hides the panel. Over the HDR viewer
# (a child window of the picture: Windows lays no see-through control over another window's picture) the
# panel is drawn over the SDR copy of the picture, so in HDR it reads as a darker band.
$script:hdrFull = $null
function Enter-HdrFull {
    if ($script:hdrFull) { return }
    $page = $wzSteps['hdrtone']
    # The rows: everything left of the picture (the page is scaled for the screen: no fixed numbers).
    $rows = @($page.Controls | Where-Object { $_.Right -le $wzHdrPic.Left -and $_.Visible })
    $st = @{
        Border = $form.FormBorderStyle; WinState = $form.WindowState; Bounds = $form.Bounds
        PicBounds = $wzHdrPic.Bounds; PicDock = $wzHdrPic.Dock
        Rows = @($rows | ForEach-Object { , @($_, $_.Location) })
        Shown = @(@($header, $wizard, $sidebar, $content, $footer) | Where-Object { $_.Visible })
    }
    $box = New-Object System.Windows.Forms.Panel
    $box.Dock = 'Fill'; $box.BackColor = [System.Drawing.Color]::Black
    $box.BackgroundImageLayout = 'Zoom'
    $box.GetType().GetProperty('DoubleBuffered', [System.Reflection.BindingFlags]'Instance,NonPublic').SetValue($box, $true)
    $over = New-Object System.Windows.Forms.Panel
    $over.BackColor = [System.Drawing.Color]::FromArgb(165, 16, 10, 24)
    # As large as the rows (already scaled with the window for the screen: fixed numbers cut it off).
    $bottom = 0; $right = 0
    foreach ($r in $rows) { $bottom = [Math]::Max($bottom, $r.Bottom); $right = [Math]::Max($right, $r.Right) }
    $over.Size = New-Object System.Drawing.Size(($right + 24), ($bottom + 24 + [int]($hintH = 2.2 * $form.Font.Height)))
    $hint = New-Object System.Windows.Forms.Label
    $hint.Text = 'Esc: back to the page    H: hide these    (the picture follows as you drag)'
    $hint.ForeColor = $Theme.Muted; $hint.BackColor = [System.Drawing.Color]::Transparent
    $hint.Location = New-Object System.Drawing.Point(12, ($bottom + 18)); $hint.AutoSize = $true
    $over.Controls.Add($hint)
    foreach ($r in $rows) { $r.Parent = $over; $r.Location = New-Object System.Drawing.Point(($r.Left + 10), ($r.Top + 12)) }
    $st.Box = $box; $st.Over = $over
    $script:hdrFull = $st
    $form.SuspendLayout()
    foreach ($c in $st.Shown) { $c.Visible = $false }
    $form.Controls.Add($box); $box.BringToFront()
    $wzHdrPic.Parent = $box; $wzHdrPic.Dock = 'Fill'
    $box.Controls.Add($over); $over.BringToFront()
    $form.FormBorderStyle = 'None'; $st.Top = $form.TopMost; $form.TopMost = $true
    $form.WindowState = 'Normal'; $form.Bounds = [System.Windows.Forms.Screen]::FromControl($form).Bounds
    $form.ResumeLayout()
    $over.Location = New-Object System.Drawing.Point(24, ($box.ClientSize.Height - $over.Height - 24))
    $script:hdrRenderW = [Math]::Max(880, $box.ClientSize.Width)
    Update-HdrPreview
    $box.Focus() | Out-Null
}
function Exit-HdrFull {
    $st = $script:hdrFull
    if (-not $st) { return }
    $script:hdrFull = $null
    $page = $wzSteps['hdrtone']
    $form.SuspendLayout()
    foreach ($r in $st.Rows) { $r[0].Parent = $page; $r[0].Location = $r[1] }
    $wzHdrPic.Parent = $page; $wzHdrPic.Dock = $st.PicDock; $wzHdrPic.Bounds = $st.PicBounds
    $form.Controls.Remove($st.Box); $st.Box.Dispose()
    $form.FormBorderStyle = $st.Border; $form.TopMost = $st.Top
    $form.Bounds = $st.Bounds; $form.WindowState = $st.WinState
    foreach ($c in $st.Shown) { $c.Visible = $true }
    $form.ResumeLayout()
    $script:hdrRenderW = 880
    Update-HdrPreview
}
Update-HdrShotList

$p = New-WizardStep 'quality'
# View distance, first on the page: a slider from 0.75 to 2.00 (1.00 the game's); options.ini's view_distance.
$wzViewLabel = New-Object System.Windows.Forms.Label
$wzViewLabel.Location = New-Object System.Drawing.Point(2, 0)
$wzViewLabel.Size = New-Object System.Drawing.Size(520, 40)
$wzViewLabel.ForeColor = $Theme.Text
$p.Controls.Add($wzViewLabel)
$wzView = New-Object System.Windows.Forms.TrackBar
$wzView.Location = New-Object System.Drawing.Point(0, 42)
$wzView.Size = New-Object System.Drawing.Size(520, 40)
$wzView.Minimum = 75; $wzView.Maximum = 200; $wzView.SmallChange = 5; $wzView.LargeChange = 25; $wzView.TickFrequency = 25
# The theme's colour, as the HDR page's sliders (11 Dec: it was the system's light grey on the dark page).
$wzView.BackColor = $Theme.Back
function Update-ViewLabel {
    $v = $wzView.Value / 100.0
    $what = if ($v -lt 0.99) { 'shorter than the game''s: more frames' } elseif ($v -le 1.01) { 'the game''s own' } elseif ($v -le 1.3) { 'a little further: a small cost' } elseif ($v -le 1.6) { 'further: more processor and video memory' } else { 'much further: for fast PCs with 16 GB+ of video memory' }
    $wzViewLabel.Text = 'View distance: {0:N2}x ({1}). Also in F10: Display > Graphics.' -f $v, $what
}
$wzView.Add_ValueChanged({ Update-ViewLabel; Set-ChoiceValue 'view_distance' (($wzView.Value / 100.0).ToString('0.00', [Globalization.CultureInfo]::InvariantCulture)) })
$p.Controls.Add($wzView)
# Texture distance beside it (11 Dec, the user's): the game's texture detail distance for all textures
# (settings.ini tex_lod_scale_global, F10's untested page; 1 the game's), a notch for each value the game takes.
# 0.25x to 4.00x a hundredth at a time (12 Dec, the user's: every scale fine-grained); the value written is the
# game's row's own item nearest to it (its list is every hundredth once the game has written it so).
$wzTexLabel = New-Object System.Windows.Forms.Label
$wzTexLabel.Location = New-Object System.Drawing.Point(560, 0)
$wzTexLabel.Size = New-Object System.Drawing.Size(520, 40)
$wzTexLabel.ForeColor = $Theme.Text
$p.Controls.Add($wzTexLabel)
$wzTex = New-Object System.Windows.Forms.TrackBar
$wzTex.Location = New-Object System.Drawing.Point(558, 42)
$wzTex.Size = New-Object System.Drawing.Size(520, 40)
$wzTex.Minimum = 25; $wzTex.Maximum = 400; $wzTex.SmallChange = 1; $wzTex.LargeChange = 25; $wzTex.TickFrequency = 25
$wzTex.BackColor = $Theme.Back
$wzTex.Value = 100
function Update-TexLabel {
    $v = $wzTex.Value / 100.0
    $what = if ($v -lt 0.99) { 'sharp textures nearer: less video memory' } elseif ($v -le 1.01) { 'the game''s own' } elseif ($v -le 2.01) { 'sharp textures further out: more video memory' } else { 'furthest: much more video memory' }
    $wzTexLabel.Text = 'Texture distance: {0:N2}x ({1}). Also in F10: Display > Graphics.' -f $v, $what
}
$script:wzTexSyncing = $false
# The game row's item nearest to `v` (its own text: "1" where the list has it so).
function Get-NearestGameItem([string]$key, [double]$v) {
    $best = $null; $gap = [double]::MaxValue
    foreach ($i in $gameChoices[$key].Tag) {
        $n = 0.0
        if ([double]::TryParse([string]$i[1], [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$n) -and [Math]::Abs($n - $v) -lt $gap) { $gap = [Math]::Abs($n - $v); $best = [string]$i[1] }
    }
    $best
}
$wzTex.Add_ValueChanged({ Update-TexLabel; if (-not $script:wzTexSyncing -and $gameChoices.Contains('tex_lod_scale_global')) { $to = Get-NearestGameItem 'tex_lod_scale_global' ($wzTex.Value / 100.0); if ($to) { Set-GameChoice 'tex_lod_scale_global' $to } } })
function Sync-WizardTexture {
    $script:wzTexSyncing = $true
    try {
        $have = $gameChoices.Contains('tex_lod_scale_global')
        $wzTex.Visible = $have; $wzTexLabel.Visible = $have
        if ($have) {
            # No number yet (a first start: the game's settings file not written, 'default'): the game's own 1.00x (TryParse
            # leaves 0 when it fails, which showed 0.25x).
            $v = 0.0; if (-not [double]::TryParse([string](Get-GameValue 'tex_lod_scale_global'), [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$v) -or $v -le 0) { $v = 1.0 }
            $wzTex.Value = [int][Math]::Max(25, [Math]::Min(400, [Math]::Round($v * 100)))
            $wzTex.Enabled = -not (Get-HeldGame 'tex_lod_scale_global')
        }
        Update-TexLabel
    } finally { $script:wzTexSyncing = $false }
}
$p.Controls.Add($wzTex)
$wzQuality = @()
$wy = 90
# Low uses the Series S profile baseline settings
# for it, below the Series X's), without forcing the Series S profile (the user's word, 11 Dec): the game's own
# Series S value of each quality and ray-tracing row, written as ours. velo.exe logs them at a Series S run's first
# settings apply ("the title's own values (Xbox Series S): key=value ..."); bin\presets\series-s-own.txt keeps
# them (shipped: the game's own values of a Series S run of 11 Dec, b99f876b; or taken from this PC's logs). Without them: the game's Low tier. No full-resolution upscaling
# (DLAA / Native AA, which the Series S lacks): that is made Quality.
function Get-SeriesSValues {
    $file = Join-Path $Bin 'presets\series-s-own.txt'
    $line = ''
    try {
        foreach ($f in @(Get-ChildItem -LiteralPath (Join-Path $Root 'logs') -Filter 'play*.log' -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending)) {
            $m = Select-String -LiteralPath $f.FullName -Pattern "the title's own values \(Xbox Series S\): (.*)$" -ErrorAction SilentlyContinue | Select-Object -Last 1
            if ($m) { $line = $m.Matches[0].Groups[1].Value.Trim(); break }
        }
        if ($line) { Set-Content -LiteralPath $file -Value $line -Encoding ascii }
        elseif (Test-Path -LiteralPath $file) { $line = ([string](Get-Content -LiteralPath $file -TotalCount 1)).Trim() }
    } catch { }
    $v = [ordered]@{}
    foreach ($kv in ($line -split '\s+')) { if ($kv -cmatch '^([A-Za-z0-9_]+)=(.+)$') { $v[$Matches[1]] = $Matches[2] } }
    $v
}
function Set-WizardPerfLow {
    $script:inLowPreset = $true
    try { Set-WizardPerfLowRows } finally { $script:inLowPreset = $false }
    $script:wzQualityPick = 'low'
}
function Set-WizardPerfLowRows {
    $s = Get-SeriesSValues
    if ($s.Count) {
        Set-GameChoice 'quality_preset' 'default'
        # Every graphics row the game gave the Series S (detail, ray tracing, LOD, texture and water rows), not the
        # screen, frame rate, anti-aliasing, motion blur, gamma and sharpening: those stay as set. Held rows stay held.
        $notThese = @('quality_preset', 'rt_preset', 'graphics_quality_preset', 'resolution', 'frame_rate', 'desired_fps', 'scaling_mode', 'taa',
            'motion_blur', 'motion_blur_limit', 'motion_blur_scale', 'gamma', 'sync_interval', 'sharpen_intensity')
        foreach ($r in $gameRows) {
            if ($r.Key -in $notThese -or -not $gameChoices.Contains($r.Key) -or -not $s.Contains($r.Key)) { continue }
            $v = [string]$s[$r.Key]
            # A number the row's list of words does not have (volumetrics and water quality: 4 on both consoles, past
            # Ultra): the game's own, which it is; velo would not take the number (verified Series S values).
            $words = @($r.Items | Where-Object { $_ -in 'low', 'medium', 'high', 'ultra' })
            if ($v -match '^-?[0-9.]+$' -and $words.Count -gt 0 -and @($r.Items) -notcontains $v) { $v = 'default' }
            Set-GameChoice $r.Key $v
        }
    } else { Set-GameChoice 'quality_preset' 'low' }
    if ($gameChoices.Contains('upscaler_mode') -and (Get-GameChoice 'upscaler_mode') -eq 'native') { Set-GameChoice 'upscaler_mode' 'quality' }
}
# Medium and High raise what runs below them and keep what runs above (the game's own values, the console's,
# kept too: retail textures stay retail). Ray tracing: Medium all Low; High at least Medium, BVH quality High.
function Set-WizardQualityFloor([string]$level) {
    $order = @('low', 'medium', 'high', 'ultra')
    $want = [Array]::IndexOf($order, $level)
    $before = @{}
    foreach ($r in $gameRows) { if ($gameChoices.Contains($r.Key)) { $before[$r.Key] = Get-GameChoice $r.Key } }
    Set-GameChoice 'quality_preset' $level   # (its handler puts every quality row at the level: put back below)
    foreach ($r in $gameRows) {
        if ($r.Key -in 'quality_preset', 'rt_preset' -or -not $gameChoices.Contains($r.Key) -or (Get-HeldGame $r.Key)) { continue }
        $levels = @($r.Items | Where-Object { $_ -ne 'default' })
        $was = $before[$r.Key]
        if ($r.Section -eq 'ray_tracing') {
            if ($r.Key -eq 'bvh_quality' -and $level -eq 'high' -and $levels -contains 'high') { Set-GameChoice $r.Key 'high'; continue }
            if ($level -eq 'medium') {
                if ($levels -contains 'low') { Set-GameChoice $r.Key 'low' } elseif (($levels -join ',') -eq 'off,on') { Set-GameChoice $r.Key 'off' }
            } elseif ($levels -contains 'medium') {
                if ([Array]::IndexOf($order, $was) -lt 1) { Set-GameChoice $r.Key 'medium' } else { Set-GameChoice $r.Key $was }
            } elseif (($levels -join ',') -eq 'off,on') { Set-GameChoice $r.Key 'on' }
            continue
        }
        if (($levels -join ',') -ne 'low,medium,high,ultra') { continue }
        # The game's own (default) or a level above: kept; below: raised.
        if ($was -eq 'default' -or [Array]::IndexOf($order, $was) -ge $want) { Set-GameChoice $r.Key $was } else { Set-GameChoice $r.Key $level }
    }
}
foreach ($q in @(@('Low (Performance)', 'low'), @('Medium', 'medium'), @('High', 'high'), @('Ultra: the best picture', 'ultra'), @('The game''s own (the console''s)', 'default'))) {
    $b = New-WizardButton $p $q[0] 0 $wy 520 { if ($this.Tag -eq 'low') { Set-WizardPerfLow } elseif ($this.Tag -in 'medium', 'high') { Set-WizardQualityFloor $this.Tag } else { Set-GameChoice 'quality_preset' $this.Tag }; Update-WizardStep } $true
    $b.Height = 44
    $b.Tag = $q[1]
    $wzQuality += $b
    $wy += 50
}
# Ray tracing, on the right beside the levels (the Back and Next buttons sit under the left column's last
# rows): Experimental ray tracing, then "All ray tracing" and every ray-tracing option, each the same row as
# the In-game tab's. The quality level on the left does not touch them (it sets the quality options only),
# so the game's own quality and your own ray tracing are both kept; "All ray tracing" at Default leaves
# them as you set them here until it is changed.
$wzRtHead = New-Object System.Windows.Forms.Label
$wzRtHead.Text = 'Ray tracing: kept whatever the quality level'
# (Under the texture distance slider, 12 Dec: at the top they lay over it.)
$wzRtHead.Location = New-Object System.Drawing.Point(560, 92); $wzRtHead.AutoSize = $true
$wzRtHead.ForeColor = $Theme.Text; $wzRtHead.Font = New-Object System.Drawing.Font('Segoe UI Semibold', 10)
$p.Controls.Add($wzRtHead)
$wzRtUltra = New-Object System.Windows.Forms.CheckBox
$wzRtUltra.Text = 'Experimental ray tracing (Ultra''s clean upgrades on the High tier)'
$wzRtUltra.Location = New-Object System.Drawing.Point(2, 346)
$wzRtUltra.Size = New-Object System.Drawing.Size(520, 26)
$wzRtUltra.ForeColor = $Theme.Text
$wzRtUltra.Add_Click({ Set-ChoiceValue 'rt_experimental' $(if ($wzRtUltra.Checked) { 'on' } else { 'off' }); Update-WizardRtNote })
Add-FocusMark $wzRtUltra
$p.Controls.Add($wzRtUltra)
$wzRtNote = New-Object System.Windows.Forms.Label
$wzRtNote.Location = New-Object System.Drawing.Point(2, 374); $wzRtNote.Size = New-Object System.Drawing.Size(520, 54)
$wzRtNote.ForeColor = $Theme.Muted
$p.Controls.Add($wzRtNote)
function Update-WizardRtNote {
    $wzRtNote.Text = if ($wzRtUltra.Checked) {
        'Experimental RT is opt-in (global illumination Ultra runs as full-res Q3) and can over-brighten some interior mirrors. Point at an option for more.'
    } else {
        'Every ray-tracing option is safe, but global illumination Ultra runs as High. Local shadows: turn on before the game starts. Point at an option for more.'
    }
}
$wzRtList = New-Object System.Windows.Forms.Panel
# (296 high: the page starts at 156, so it ends at 574, above the wizard's buttons at 590; 340 ran under them.)
$wzRtList.Location = New-Object System.Drawing.Point(560, 122); $wzRtList.Size = New-Object System.Drawing.Size(530, 296)
$wzRtList.BackColor = $Theme.Back; $wzRtList.AutoScroll = $true; Set-DarkScroll $wzRtList
$p.Controls.Add($wzRtList)
$wzRtRows = @()
$ry = 0
foreach ($k in $rtKeys) {
    if (-not $gameChoices.Contains($k)) { continue }
    $row = Get-GameRow $k
    $l = New-Object System.Windows.Forms.Label
    $l.Text = if ($row -and $row.Label) { $row.Label } else { $k }
    $l.Location = New-Object System.Drawing.Point(0, ($ry + 3)); $l.Size = New-Object System.Drawing.Size(270, 22); $l.ForeColor = $Theme.Text
    if ($row) { $tips.SetToolTip($l, "$($row.Label). $($row.About)") }
    $wzRtList.Controls.Add($l)
    $c = New-Object System.Windows.Forms.ComboBox
    $c.DropDownStyle = 'DropDownList'
    # (224 wide: with the scrollbar the list is 530, and 244 made it scroll sideways and cut the lists off.)
    $c.Location = New-Object System.Drawing.Point(276, $ry); $c.Size = New-Object System.Drawing.Size(224, 26)
    $c.FlatStyle = 'Flat'; $c.BackColor = $Theme.Field; $c.ForeColor = $Theme.Text
    $c.Tag = $k
    $c.Add_SelectionChangeCommitted({
        $from = $gameChoices[$this.Tag]
        Set-GameChoice $this.Tag $from.Tag[$this.SelectedIndex][1]
        # "All ray tracing" sets the rows below it: shown again.
        Sync-WizardRt
    })
    Add-FocusMark $c
    $wzRtList.Controls.Add($c)
    $wzRtRows += , @($k, $c)
    $ry += 30
}
# Shadows that look wrong: ray-traced sun shadows above Low leave hair out of the sun's shadows, so hair glows in
# sunlight (found 2026-12-10; velo holds them at Low unless VELO_RT_SUN_ABOVE_LOW=1); soft shadows above Low
# leave square 16 x 16 tiles on lit floors, walls and people on NVIDIA. Said here with one
# button that sets both to Low (the game's own sun shadows are Low).
$wzShadowWarn = New-Object System.Windows.Forms.Label
$wzShadowWarn.Location = New-Object System.Drawing.Point(560, 350); $wzShadowWarn.Size = New-Object System.Drawing.Size(530, 40)
$wzShadowWarn.ForeColor = $Theme.Warn
$p.Controls.Add($wzShadowWarn)
$wzShadowFix = New-WizardButton $p 'Set RT sun shadows to Low here too (as they run)' 560 392 530 {
    if ((Get-GameChoice 'rt_directional_shadows') -in @('medium', 'high', 'ultra')) { Set-GameChoice 'rt_directional_shadows' 'low' }
    Sync-WizardRt
}
function Update-WizardShadowWarn {
    $why = @()
    if ($gameChoices.Contains('rt_directional_shadows') -and (Get-GameChoice 'rt_directional_shadows') -in @('medium', 'high', 'ultra')) { $why += 'ray-traced sun shadows run at Low (held: above it hair glows in sunlight)' }
    $show = $why.Count -gt 0
    $wzShadowWarn.Visible = $show; $wzShadowFix.Visible = $show
    if ($show) { $wzShadowWarn.Text = (($why -join '; ') + '.').Substring(0, 1).ToUpper() + (($why -join '; ') + '.').Substring(1) }
}

# The wizard's rows from the In-game tab's (their items, the game's own shown as such, and their values).
function Sync-WizardRt {
    Update-WizardShadowWarn
    foreach ($r in $wzRtRows) {
        $from = $gameChoices[$r[0]]; $c = $r[1]
        if ($c.Items.Count -ne $from.Tag.Count) {
            $c.Items.Clear()
            foreach ($i in $from.Tag) { [void]$c.Items.Add($(if ($i[1] -eq 'default') { 'Default (the game''s own)' } else { $i[0] })) }
        }
        if ($from.SelectedIndex -ge 0 -and $from.SelectedIndex -lt $c.Items.Count) { $c.SelectedIndex = $from.SelectedIndex }
        $c.Enabled = $from.Enabled   # a held setting greyed out here too
    }
}

# Experimental texture-budget and GPU-wait tuning switches (written to env.ini when ticked).
$atlasUrl = ''
$atlasHead = '# The Atlas package (the launcher''s wizard)'
# env.ini as the box holds it now: name -> value.
function Get-EnvMap {
    $m = @{}
    foreach ($line in ($envBox.Text -split "`r?`n")) {
        $t = ($line -split '#', 2)[0].Trim()
        if ($t -cmatch '^([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)$') { $m[$Matches[1]] = $Matches[2].Trim() }
    }
    $m
}
# One env.ini line set (an empty value takes it out), then saved.
function Set-EnvLine([string]$var, [string]$value) {
    $out = New-Object System.Collections.Generic.List[string]
    foreach ($line in ($envBox.Text -split "`r?`n")) {
        $t = ($line -split '#', 2)[0].Trim()
        if ($t -cmatch '^([A-Za-z_][A-Za-z0-9_]*)\s*=' -and $Matches[1] -eq $var) { continue }
        $out.Add($line)
    }
    while ($out.Count -and -not $out[$out.Count - 1].Trim()) { $out.RemoveAt($out.Count - 1) }
    if ($value) {
        if (-not $out.Contains($atlasHead)) { if ($out.Count) { $out.Add('') }; $out.Add($atlasHead) }
        $out.Add("$var = $value")
    }
    $text = ($out -join "`r`n").Trim()
    $envBox.Text = if ($text) { $text + "`r`n" } else { '' }
    Save-Env
}
$p = New-WizardStep 'atlas'
$wzAtlasIcon = New-Object System.Windows.Forms.PictureBox
$wzAtlasIcon.Location = New-Object System.Drawing.Point(0, 0); $wzAtlasIcon.Size = New-Object System.Drawing.Size(44, 44)
$wzAtlasIcon.SizeMode = 'Zoom'; $wzAtlasIcon.Cursor = [System.Windows.Forms.Cursors]::Hand
# Optional custom icon slot.
if (-not $wzAtlasIcon.Image) { $wzAtlasIcon.BackColor = $Theme.Field }

$p.Controls.Add($wzAtlasIcon)
$wzAtlasLink = New-Object System.Windows.Forms.LinkLabel
$wzAtlasLink.Text = 'Experimental Texture & GPU-Wait Switches'
$wzAtlasLink.Location = New-Object System.Drawing.Point(54, 2); $wzAtlasLink.AutoSize = $true
$wzAtlasLink.Font = New-Object System.Drawing.Font('Segoe UI Semibold', 10)
$wzAtlasLink.LinkColor = $Theme.Text; $wzAtlasLink.ActiveLinkColor = $Theme.Accent; $wzAtlasLink.VisitedLinkColor = $Theme.Text

$tips.SetToolTip($wzAtlasLink, $atlasUrl)
$p.Controls.Add($wzAtlasLink)
$wzAtlasState = New-Object System.Windows.Forms.Label
$wzAtlasState.Location = New-Object System.Drawing.Point(54, 24); $wzAtlasState.Size = New-Object System.Drawing.Size(1040, 20)
$wzAtlasState.ForeColor = $Theme.Muted
$p.Controls.Add($wzAtlasState)
# Its parts: variable, name, value when ticked, what it does. The Mid-Layer's budget has a choice of orders.
$atlasParts = @(
    @('VELO_MIDLAYER_BUDGET', 'Mid-Layer: keep the textures near you', 'atlas', 'When video memory runs short, far-away textures go first and those near you stay (fewer blurry textures on 8-12 GB cards).'),
    @('VELO_TEX_LINKS', 'Mid-Layer: learn which textures load together', '1', 'Notes textures handed out together and where, kept beside the shader cache, for the budget above.'),
    @('VELO_DRIVER_CACHE_QUIET', 'Trim the driver''s shader cache only at quiet times', '1', 'NVIDIA''s shader cache leaves memory at the menu or two minutes into the world, never while it loads: fewer hitches entering the world.'),
    @('VELO_COMPUTE_CHAIN', 'Loom: lighter waits inside compute chains', '1', 'A GPU barrier inside a run of compute jobs waits for compute work only. Flicker or broken lighting: untick it.'),
    @('VELO_COMPUTE_CHAIN_TEX', 'Loom: compute chains through texture barriers', '1', 'With the one above: texture barriers that compute can use keep the chain going.'),
    @('VELO_BARRIER_COALESCE', 'Loom: merge back-to-back GPU barriers', '1', 'Barriers with nothing between them go to the card as one call.'),
    @('VELO_SYNC_AFTER_COMPUTE', 'Loom: narrower waits before compute jobs', '1', 'Barriers right before a compute job wait for compute only; the graphics side waits once before the next draw.'),
    @('VELO_ROOT_SIG_DEDUP', 'Loom: share identical root signatures (new, untested)', '1', 'Pipelines with the same binding layout share one, so fewer switches per draw (processor time).'),
    @('VELO_UPLOAD_POOL', 'Loom: reuse upload buffers (new, untested)', '1', 'Upload buffers for copies are kept and reused instead of made each time. The first try (10 Dec) smeared textures; fixed since, not yet proven.')
)
$wzAtlasChecks = @()
$aboutFont = New-Object System.Drawing.Font('Segoe UI', 8.5)
# Where each sits: the Mid-Layer's three on the left (its order's list under the first), Loom's six on the right.
# Loom's are spaced by their text's lines (one or two), as an even step left uneven gaps (seen 10 Dec).
$atlasAt = @(@(0, 56), @(0, 152), @(0, 214), @(560, 56), @(560, 120), @(560, 170), @(560, 220), @(560, 284), @(560, 334))
$atlasLines = @(2, 2, 2, 2, 1, 1, 2, 1, 2)
$i = 0
foreach ($a in $atlasParts) {
    $x = $atlasAt[$i][0]; $y = $atlasAt[$i][1]
    $cb = New-Object System.Windows.Forms.CheckBox
    $cb.Text = $a[1]; $cb.Tag = $a
    $cb.Location = New-Object System.Drawing.Point(($x + 2), $y); $cb.Size = New-Object System.Drawing.Size(520, 24)
    $cb.ForeColor = $Theme.Text
    $cb.Add_Click({ Set-EnvLine $this.Tag[0] $(if ($this.Checked) { $this.Tag[2] } else { '' }); Update-AtlasState })
    $tips.SetToolTip($cb, "$($a[3]) ($($a[0]))")
    Add-FocusMark $cb
    $p.Controls.Add($cb)
    $l = New-Object System.Windows.Forms.Label
    $l.Text = $a[3]; $l.Font = $aboutFont; $l.ForeColor = $Theme.Muted
    $l.Location = New-Object System.Drawing.Point(($x + 20), ($y + 24)); $l.Size = New-Object System.Drawing.Size(502, $(if ($atlasLines[$i] -eq 1) { 18 } elseif ($i -eq 0) { 30 } else { 32 }))
    $p.Controls.Add($l)
    $wzAtlasChecks += $cb
    $i++
}
# The Mid-Layer's order, under its box: budget v2 (the package's default), by place, or the hybrid.
$wzAtlasOrder = New-Object System.Windows.Forms.ComboBox
$wzAtlasOrder.DropDownStyle = 'DropDownList'; $wzAtlasOrder.FlatStyle = 'Flat'; $wzAtlasOrder.BackColor = $Theme.Field; $wzAtlasOrder.ForeColor = $Theme.Text
$wzAtlasOrder.Location = New-Object System.Drawing.Point(20, 114); $wzAtlasOrder.Size = New-Object System.Drawing.Size(502, 26)
$atlasOrders = @(@('Mid-Layer order: budget v2 (age and distance; the package''s default)', 'atlas'), @('Mid-Layer order: by place (far first, near last)', 'place'), @('Mid-Layer order: hybrid (the oldest not near you)', 'hybrid'))
foreach ($o in $atlasOrders) { [void]$wzAtlasOrder.Items.Add($o[0]) }
$wzAtlasOrder.SelectedIndex = 0
$wzAtlasOrder.Add_SelectionChangeCommitted({
    $v = $atlasOrders[$wzAtlasOrder.SelectedIndex][1]
    $wzAtlasChecks[0].Tag[2] = $v
    if ($wzAtlasChecks[0].Checked) { Set-EnvLine 'VELO_MIDLAYER_BUDGET' $v; Update-AtlasState }
})
Add-FocusMark $wzAtlasOrder
$p.Controls.Add($wzAtlasOrder)
# Recommended tuning defaults; the upload pool and shared root signatures are newer
# (Atlas v1.6 / v1.8) and not proven on velo: the first run with them all on (10 Dec) showed blocky
# smears from the upload pool.
$atlasRecommended = @('VELO_MIDLAYER_BUDGET', 'VELO_DRIVER_CACHE_QUIET', 'VELO_COMPUTE_CHAIN_TEX', 'VELO_SYNC_AFTER_COMPUTE')
$wzAtlasAll = New-WizardButton $p 'Tick recommended set' 0 288 255 {
    foreach ($cb in $wzAtlasChecks) {
        $on = $cb.Tag[0] -in $atlasRecommended
        $cb.Checked = $on; Set-EnvLine $cb.Tag[0] $(if ($on) { $cb.Tag[2] } else { '' })
    }
    Update-AtlasState
}
$wzAtlasNone = New-WizardButton $p 'Untick all' 267 288 255 {
    foreach ($cb in $wzAtlasChecks) { $cb.Checked = $false; Set-EnvLine $cb.Tag[0] '' }
    Update-AtlasState
}
function Update-AtlasState {
    $on = @($wzAtlasChecks | Where-Object { $_.Checked }).Count
    $wzAtlasState.Text = if ($on) { "$on of $($wzAtlasChecks.Count) parts on, from the next start. Experimental: off unless ticked." } else { 'All off (as the release ships). Experimental: tick a part to try it from the next start.' }
    # (Always open to choose: switched off, Windows drew it white with grey text. It is used once ticked.)
}
# The boxes from env.ini as it is (Debugging options sets the same lines).
function Sync-WizardAtlas {
    $now = Get-EnvMap
    foreach ($cb in $wzAtlasChecks) {
        $v = $now[$cb.Tag[0]]
        $cb.Checked = [bool]$v -and $v -ne '0' -and $v -ne 'off'
    }
    $mv = $now['VELO_MIDLAYER_BUDGET']
    for ($k = 0; $k -lt $atlasOrders.Count; $k++) { if ($atlasOrders[$k][1] -eq $mv) { $wzAtlasOrder.SelectedIndex = $k; $wzAtlasChecks[0].Tag[2] = $mv } }
    Update-AtlasState
}

# RTX 20 and 30 cards only (Get-WizardNext passes it by on any other): DLSS Unlocked, downloaded by the player.
function Test-DlssUnlockedFolder([string]$d) {
    $d -and (@('version.dll', 'winmm.dll', 'dbghelp.dll', 'dinput8.dll', 'OptiScaler\dlssg_sm86\dlssg_sm86.dll') | Where-Object { Test-Path -LiteralPath (Join-Path $d $_) }).Count -gt 0
}
function Get-DlssUnlockedState {
    $v = Get-Choice 'dlss_unlocked'
    if ($v -eq 'off') { return 'off' }
    $d = if ($v -and $v -ne 'auto') { $v } else { Join-Path $Bin 'dlss-unlocked' }
    if (Test-DlssUnlockedFolder $d) { "found: $d" } else { 'none' }
}
function Select-DlssUnlockedFolder {
    $d = New-Object System.Windows.Forms.FolderBrowserDialog
    $d.Description = 'The DLSS Unlocked folder you extracted (with OptiScaler\dlssg_sm86 in it), or DLSSG for SM86''s (with version.dll)'
    if ($d.ShowDialog() -ne 'OK') { return }
    if (-not (Test-DlssUnlockedFolder $d.SelectedPath)) {
        [void][System.Windows.Forms.MessageBox]::Show("No DLSS Unlocked files in $($d.SelectedPath): choose the folder with OptiScaler\dlssg_sm86 (DLSS Unlocked) or version.dll and its dlssg_sm86 folder (DLSSG for SM86).", 'DLSS Unlocked')
        return
    }
    Set-ChoiceValue 'dlss_unlocked' $d.SelectedPath
    # Not with MFG Unlocker (12 Dec: both loaded crashed an RTX 3070 at the game's first DLSS call; velo refuses it too).
    if ($choices.Contains('mfg_unlocker')) { Set-ChoiceValue 'mfg_unlocker' 'off' }
    Show-WizardStep (Get-WizardNext)
}
$p = New-WizardStep 'dlssunlocked'
$wzDuHave = New-WizardButton $p 'Yes, I have it: choose its folder...' 0 0 620 { Select-DlssUnlockedFolder } $true
$wzDuGet = New-WizardButton $p 'No: open its download page' 0 72 620 {
    Start-Process 'https://github.com/ShyVortex/dlss-unlocked/releases'
    $wzDuNote.Text = 'Its download page is open in your browser: download the .zip (not the installer), extract it anywhere, then press "Yes, I have it" and choose that folder.'
} $true
$wzDuSkip = New-WizardButton $p 'Not now (frame generation by FSR or Skodar instead)' 0 144 620 { Set-ChoiceValue 'dlss_unlocked' 'auto'; Show-WizardStep (Get-WizardNext) } $true
$wzDuNote = New-Object System.Windows.Forms.Label
$wzDuNote.Location = New-Object System.Drawing.Point(0, 222); $wzDuNote.Size = New-Object System.Drawing.Size(760, 90)
$wzDuNote.ForeColor = $Theme.Muted; $wzDuNote.BackColor = $Theme.Back
$wzDuNote.Font = New-Object System.Drawing.Font('Segoe UI', 10)
$p.Controls.Add($wzDuNote)

# DLSS 5 (optional): where its model comes from (the community's Discord: not shipped) and adding it; then, once
# one is added, its calibration: the strengths as sliders in fine steps with a typed number and the default.
$isRtx50 = $gpu -match 'RTX\s*50[0-9]{2}'
$p = New-WizardStep 'dlss5'
$wzNrState = New-Object System.Windows.Forms.Label
$wzNrState.Location = New-Object System.Drawing.Point(2, 0); $wzNrState.Size = New-Object System.Drawing.Size(1080, 44); $wzNrState.ForeColor = $Theme.Muted
$p.Controls.Add($wzNrState)
# The model for this card: RTX 50 the standard build (in the package), any other card the FP16 build from the
# GraphicsMods pack, each checked by checksum (bin\graphicsmods.sha256).
$wzNrDiscord = New-WizardButton $p 'Use DLSS 5: put in the model for my card' 0 56 620 { if (Install-DlssNrForCard $isRtx50) { Update-WizardDlss5; Show-WizardStep (Get-WizardNext) } else { Update-WizardDlss5 } } $true
$wzNrAdd = New-WizardButton $p 'Add a model I have downloaded (.rar or .dll)...' 0 128 620 { if (Add-DlssNrModel) { Set-WizardNrBuild }; Update-WizardDlss5 } $true
$wzNrSkip = New-WizardButton $p 'Skip: no DLSS 5' 0 200 620 { Set-ChoiceValue 'dlss_nr' 'off'; Show-WizardStep 'done' } $true
# The build that suits this card, when it is there (else the one that is): the newest for RTX 50, the patched for older.
function Set-WizardNrBuild {
    $want = if ($isRtx50) { 'standard' } else { 'fp16' }
    if (Test-DlssNrBuild $want) { Set-ChoiceValue 'dlss_nr_build' $want }
    elseif (Test-DlssNrBuild 'standard') { Set-ChoiceValue 'dlss_nr_build' 'standard' }
    elseif (Test-DlssNrBuild 'fp16') { Set-ChoiceValue 'dlss_nr_build' 'fp16' }
}
function Update-WizardDlss5 {
    $have = @(@('standard', 'newest (RTX 50)'), @('fp16', 'unlocked (RTX 20, 30 and 40)') | Where-Object { Test-DlssNrBuild $_[0] } | ForEach-Object { $_[1] })
    $card = if ($isRtx50) { 'Your card is an RTX 50: the standard build suits it (in the package).' } else { 'Your card is older than RTX 50: the FP16 build suits it, from the GraphicsMods pack (GraphicsMods.7z).' }
    if ($have.Count) { $wzNrState.Text = "Added: $($have -join ', '). $card Next: its calibration."; $wzNrState.ForeColor = $Theme.Good }
    else { $wzNrState.Text = "Not added yet. $card"; $wzNrState.ForeColor = $Theme.Muted }
}

$p = New-WizardStep 'dlss5tone'
$wzNrRows = [System.Collections.Generic.List[object]]::new()
$wzNrY = 0
# The lists: on or off, the build, the look, the network, the auto mask.
foreach ($sp in @(@('dlss_nr', 'DLSS 5 (known to be buggy)'), @('dlss_nr_build', 'Model build'), @('dlss_nr_model', 'Look'), @('dlss_nr_network', 'Network'), @('dlss_nr_automask', 'Auto mask (characters)'))) {
    $l = New-Object System.Windows.Forms.Label
    $l.Text = $sp[1]; $l.Location = New-Object System.Drawing.Point(2, ($wzNrY + 6)); $l.Size = New-Object System.Drawing.Size(230, 24); $l.ForeColor = $Theme.Text
    $p.Controls.Add($l)
    $c = New-Object System.Windows.Forms.ComboBox
    $c.DropDownStyle = 'DropDownList'
    $c.Location = New-Object System.Drawing.Point(240, ($wzNrY + 2)); $c.Size = New-Object System.Drawing.Size(360, 26)
    $c.FlatStyle = 'Flat'; $c.BackColor = $Theme.Field; $c.ForeColor = $Theme.Text
    foreach ($i in $choices[$sp[0]].Tag) { [void]$c.Items.Add($i[0]) }
    $c.Tag = $sp[0]
    $c.Add_SelectionChangeCommitted({ Set-ChoiceValue $this.Tag $choices[$this.Tag].Tag[$this.SelectedIndex][1] })
    Add-FocusMark $c
    $p.Controls.Add($c)
    $wzNrRows.Add([pscustomobject]@{ Kind = 'list'; Key = $sp[0]; Box = $c })
    $wzNrY += 38
}
# The strengths: 0 to 1 in steps of 0.01 (the slider), any number in that range typed, the default by the arrow.
foreach ($sp in @(@('dlss_nr_intensity', 'Intensity (how much of the model''s picture)', '0.09'), @('dlss_nr_structure', 'Structure (surface detail)', '0.26'), @('dlss_nr_tone', 'Tone (local lighting)', '0.16'), @('dlss_nr_skin', 'Characters (with the auto mask)', '0.18'))) {
    $l = New-Object System.Windows.Forms.Label
    $l.Text = $sp[1]; $l.Location = New-Object System.Drawing.Point(2, ($wzNrY + 6)); $l.Size = New-Object System.Drawing.Size(230, 24); $l.ForeColor = $Theme.Text
    $p.Controls.Add($l)
    $bar = New-Object System.Windows.Forms.TrackBar
    $bar.AutoSize = $false
    $bar.Location = New-Object System.Drawing.Point(234, $wzNrY); $bar.Size = New-Object System.Drawing.Size(300, 34)
    $bar.Minimum = 0; $bar.Maximum = 100; $bar.TickStyle = 'None'; $bar.SmallChange = 1; $bar.LargeChange = 5
    $bar.BackColor = $Theme.Back
    $box = New-Object System.Windows.Forms.TextBox
    $box.Location = New-Object System.Drawing.Point(540, ($wzNrY + 4)); $box.Size = New-Object System.Drawing.Size(58, 24)
    $box.BackColor = $Theme.Field; $box.ForeColor = $Theme.Heading; $box.BorderStyle = 'FixedSingle'; $box.TextAlign = 'Right'
    $note = New-Object System.Windows.Forms.Label
    $note.Location = New-Object System.Drawing.Point(602, ($wzNrY + 7)); $note.Size = New-Object System.Drawing.Size(70, 22); $note.ForeColor = $Theme.Muted
    $reset = New-Object System.Windows.Forms.Button
    $reset.Text = [string][char]0x21BA; $reset.Location = New-Object System.Drawing.Point(676, ($wzNrY + 3)); $reset.Size = New-Object System.Drawing.Size(32, 26)
    $reset.FlatStyle = 'Flat'; $reset.BackColor = $Theme.Field; $reset.ForeColor = $Theme.Text; $reset.FlatAppearance.BorderColor = $Theme.Border
    $row = [pscustomobject]@{ Kind = 'num'; Key = $sp[0]; Default = $sp[2]; Bar = $bar; Box = $box; Note = $note }
    $bar.Tag = $row; $box.Tag = $row; $reset.Tag = $row
    $tips.SetToolTip($reset, "$($sp[1]): back to the default ($($sp[2]))")
    $tips.SetToolTip($box, 'Type a number from 0 to 1, then Enter')
    $bar.Add_Scroll({ if (-not $script:nrSyncing) { Set-WizardNrNumber $this.Tag ($this.Value / 100.0) } })
    $box.Add_KeyDown({ param($o, $e) if ($e.KeyCode -eq 'Enter') { $e.SuppressKeyPress = $true; $n = 0.0; if ([double]::TryParse($o.Text.Replace(',', '.'), [Globalization.NumberStyles]::Float, $inv, [ref]$n)) { Set-WizardNrNumber $o.Tag $n } else { Sync-WizardNrRow $o.Tag } } })
    $box.Add_Leave({ $n = 0.0; if ([double]::TryParse($this.Text.Replace(',', '.'), [Globalization.NumberStyles]::Float, $inv, [ref]$n)) { if ([Math]::Abs($n - (Get-WizardNrNumber $this.Tag)) -gt 0.0001) { Set-WizardNrNumber $this.Tag $n } } else { Sync-WizardNrRow $this.Tag } })
    $reset.Add_Click({ Set-ChoiceValue $this.Tag.Key $this.Tag.Default; Sync-WizardNrRow $this.Tag })
    $p.Controls.Add($bar); $p.Controls.Add($box); $p.Controls.Add($note); $p.Controls.Add($reset)
    Add-FocusMark $bar
    $wzNrRows.Add($row)
    $wzNrY += 40
}
function Get-WizardNrNumber($row) {
    $n = 0.0
    if ([double]::TryParse([string](Get-Choice $row.Key), [Globalization.NumberStyles]::Float, $inv, [ref]$n)) { $n } else { [double]::Parse($row.Default, $inv) }
}
# A number for the row: held to 0..1, written as the launcher keeps it (two decimals; 1 and 0 as 1.0 and 0).
function Set-WizardNrNumber($row, [double]$v) {
    $v = [Math]::Max(0.0, [Math]::Min(1.0, $v))
    $t = $v.ToString('0.0#', $inv)
    Set-ChoiceValue $row.Key $t
    Sync-WizardNrRow $row
}
function Sync-WizardNrRow($row) {
    $v = Get-WizardNrNumber $row
    $script:nrSyncing = $true
    try {
        $row.Bar.Value = [int][Math]::Round($v * 100)
        $row.Box.Text = $v.ToString('0.00', $inv)
        $row.Note.Text = if ([Math]::Abs($v - [double]::Parse($row.Default, $inv)) -lt 0.001) { '(default)' } else { '' }
    } finally { $script:nrSyncing = $false }
}
function Update-WizardDlss5Tone {
    foreach ($row in $wzNrRows) {
        if ($row.Kind -eq 'num') { Sync-WizardNrRow $row; continue }
        $v = Get-Choice $row.Key; $at = 0
        for ($i = 0; $i -lt $choices[$row.Key].Tag.Count; $i++) { if ($choices[$row.Key].Tag[$i][1] -eq $v) { $at = $i } }
        $row.Box.SelectedIndex = $at
    }
}

$p = New-WizardStep 'mods'
$wzViseInstall = New-WizardButton $p 'Optional plugins (place in mods\ folder)' 0 0 620 { Install-PluginBundleFromZip } $true
$wzViseOn = New-WizardButton $p 'Plugins enabled' 0 0 620 { Update-WizardStep } $true
$wzViseOff = New-WizardButton $p 'Plugins disabled' 0 72 620 { Update-WizardStep } $true
$wzModChecks = @()
# The mods in a list of their own that scrolls once more of them come than fit above the Back and Next buttons.
$wzModList = New-Object System.Windows.Forms.Panel
$wzModList.Location = New-Object System.Drawing.Point(0, 150); $wzModList.Size = New-Object System.Drawing.Size(760, 262)
$wzModList.AutoScroll = $true; Set-DarkScroll $wzModList
$wzModList.BackColor = $Theme.Back
$p.Controls.Add($wzModList)
# Optional plugin cards omitted in this launcher build.

$p = New-WizardStep 'done'
$wzPlay = New-WizardButton $p 'Play' 0 0 360 { Start-Game (Get-Choice '_console') } $true
$wzDebug = New-WizardButton $p 'Debugging options (A/B)...' 0 372 260 { Show-DebugOptions }
$wzDebugNote = New-Object System.Windows.Forms.Label
$wzDebugNote.Text = 'Only when asked to, to debug a problem.'
$wzDebugNote.ForeColor = [System.Drawing.Color]::FromArgb(255, 80, 80)
$wzDebugNote.Location = New-Object System.Drawing.Point(272, 380); $wzDebugNote.AutoSize = $true
$p.Controls.Add($wzDebugNote)
$wzPlay.Font = New-DisplayFont 16
$wzPlay.BackColor = $Theme.Accent; $wzPlay.ForeColor = [System.Drawing.Color]::White; $wzPlay.FlatAppearance.MouseOverBackColor = $Theme.AccentHover

$p = New-WizardStep 'home'
$wzHomePlay = New-WizardButton $p 'Play' 0 0 360 { Start-Game (Get-Choice '_console') } $true
$wzHomePlay.Font = New-DisplayFont 16
$wzHomePlay.BackColor = $Theme.Accent; $wzHomePlay.ForeColor = [System.Drawing.Color]::White; $wzHomePlay.FlatAppearance.MouseOverBackColor = $Theme.AccentHover
$wzHomeUpdate = New-WizardButton $p 'Update' 0 72 520 { Invoke-Update } $true
# Saves of other builds (or a shared folder or zip of saves) brought here: the list of every save found.
$wzHomeSetup = New-WizardButton $p 'Setup wizard (ask the questions again)' 0 144 520 { $script:wzHistory.Clear(); Show-WizardStep 'folder' } $true
$wzHomeSaves = New-WizardButton $p 'Import saves from another build...' 0 216 520 { Show-SaveImporter; Update-WizardStep } $true
# Every setting, here in the column (the footer's button would lie over the experimental track's card below).
$wzHomeAll = New-WizardButton $p 'All options (every setting)' 0 288 520 { Hide-Wizard } $true
# HDR screenshots taken (F11 in play) since the calibration last showed them: straight to it.
$wzHomeHdr = New-WizardButton $p 'HDR calibration with your screenshots' 560 0 520 { Show-WizardStep 'hdrtone' } $true
$wzHomeShots = New-WizardButton $p 'Screenshots (view in HDR)...' 560 72 520 { Show-Screenshots } $true
# The two columns close up over a button that is hidden (Update, the HDR calibration's), so the first row of
# each lines up with Play and no gap is left (seen 10 Dec).
function Update-HomeLayout([bool]$update, [bool]$hdr) {
    # Places as made (New-WizardButton's numbers), times the scale the window has now: it is scaled for the
    # screen's DPI and when resized, after the buttons are made. A big button is made 60 high.
    $k = $wzHomeSetup.Height / 60.0
    $shift = if ($update) { 0 } else { 72 }
    $wzHomeUpdate.Top = [int](72 * $k)
    $wzHomeSetup.Top = [int]((144 - $shift) * $k)
    $wzHomeSaves.Top = [int]((216 - $shift) * $k)
    $wzHomeAll.Top = [int]((288 - $shift) * $k)
    $wzHomeState.Top = [int]((356 - $shift) * $k)
    $wzHomeMissing.Top = [int]((352 - $shift) * $k)
    $rshift = if ($hdr) { 0 } else { 72 }
    $wzHomeShots.Top = [int]((72 - $rshift) * $k)
    $wzWhatsNewLabel.Top = [int]((144 - $rshift) * $k)
    $wzWhatsNewBox.Top = [int]((166 - $rshift) * $k)
    $wzWhatsNewBox.Height = [int]((226 + $rshift) * $k)
}
# This build's notes (only what changed in it), on the Play screen.
$wzWhatsNewLabel = New-Object System.Windows.Forms.Label
$wzWhatsNewLabel.Text = 'What''s new in this build'
$wzWhatsNewLabel.Location = New-Object System.Drawing.Point(560, 144)
$wzWhatsNewLabel.Size = New-Object System.Drawing.Size(520, 20)
$wzWhatsNewLabel.ForeColor = $Theme.Heading
$p.Controls.Add($wzWhatsNewLabel)
$wzWhatsNewBox = New-WhatsNewBox 560 166 520 226
$p.Controls.Add($wzWhatsNewBox)
$wzHomeState = New-Object System.Windows.Forms.Label
$wzHomeState.Location = New-Object System.Drawing.Point(2, 356)
$wzHomeState.Size = New-Object System.Drawing.Size(540, 40)
# ---- Optional user wallpapers in bin\wizard\wallpapers and F11 screenshots skin the launcher views.
function Test-ArtworkPresent {
    (Test-Path -LiteralPath $wallpapersDir) -and [bool](Get-ChildItem -LiteralPath $wallpapersDir -File -Recurse -ErrorAction SilentlyContinue | Where-Object { $_.Extension -in '.jpg', '.jpeg', '.png', '.webp' } | Select-Object -First 1)
}
function Request-ArtworkPack { }

# What this PC lacks that would help it (each only where it applies): a button that offers each in turn.
function Get-MissingCompanions {
    $m = [System.Collections.Generic.List[object]]::new()
    if ($isNvidia -and -not (Test-Streamline)) {
        $m.Add(@('NVIDIA Streamline', 'Skodar (the default frame generator on RTX 40 and 50) and the Streamline option need it; a download from NVIDIA (100 to 300 MB).', { $out.AppendText("Streamline: downloading...`r`n"); Invoke-Step { [void](Get-Streamline -Yes) } }))
    }
    if ($isRtx2030 -and (Get-DlssUnlockedState) -eq 'none') {
        $m.Add(@('DLSS Unlocked', 'DLSS frame generation on your RTX 20 or 30 card (by ShyVortex; downloaded by you, single-player only).', {
            Start-Process 'https://github.com/ShyVortex/dlss-unlocked/releases'
            $d = New-Object System.Windows.Forms.FolderBrowserDialog
            $d.Description = 'Once downloaded and extracted: the DLSS Unlocked folder (with OptiScaler\dlssg_sm86 in it)'
            if ($d.ShowDialog() -eq 'OK' -and (Test-DlssUnlockedFolder $d.SelectedPath)) {
                Set-ChoiceValue 'dlss_unlocked' $d.SelectedPath
                if ($choices.Contains('mfg_unlocker')) { Set-ChoiceValue 'mfg_unlocker' 'off' }   # (not with DLSS Unlocked)
            }
        }))
    }
    , $m
}
function Show-MissingCompanions {
    foreach ($c in (Get-MissingCompanions)) {
        $a = [System.Windows.Forms.MessageBox]::Show("$($c[0]): $($c[1])`r`n`r`nGet it now?", 'Recommended for this PC', 'YesNoCancel')
        if ($a -eq 'Cancel') { break }
        if ($a -eq 'Yes') { try { & $c[2] } catch { [void][System.Windows.Forms.MessageBox]::Show("$($c[0]): $($_.Exception.Message)", 'Recommended for this PC') } }
    }
    Update-WizardStep
}
# The newest of each track, with a button to get it (as on the Setup tab).
New-ReleaseCard $p 'rc' 0 400 540 66 | Out-Null
New-ReleaseCard $p 'experimental' 560 400 520 66 | Out-Null
$wzHomeMissing = New-WizardButton $p 'Recommended for this PC' 300 352 240 { Show-MissingCompanions }
$wzHomeMissing.ForeColor = $Theme.Warn
$wzHomeState.ForeColor = $Theme.Muted
$p.Controls.Add($wzHomeState)

# --- moving through it ---
function Test-WizardFolder { $d = Get-GameDir; [bool]($d -and (Test-GameDir $d)) }
function Get-WizardNext {
    $i = [array]::IndexOf($wzOrder, $script:wzAt)
    if ($i -lt 0 -or $i -ge $wzOrder.Count - 1) { return 'done' }
    $next = $wzOrder[$i + 1]
    # HDR's tone mapping only with HDR on.
    if ($next -eq 'hdrtone' -and (Get-Choice 'hdr') -ne 'on') { $i++; $next = $wzOrder[$i + 1] }
    # DLSS Unlocked only for an RTX 20 or 30 card.
    if ($next -eq 'dlssunlocked' -and -not $isRtx2030) { $i++; $next = $wzOrder[$i + 1] }
    # The DualSense's page only for a controller player who picked a DualSense on the Controls page.
    # DLSS 5 only on an NVIDIA card, and its calibration only once a model is added.
    if ($next -eq 'dlss5' -and -not $isNvidia) { $i++; $next = $wzOrder[$i + 1] }
    if ($next -eq 'dlss5tone' -and -not ((Test-DlssNrBuild 'standard') -or (Test-DlssNrBuild 'fp16'))) { $i++; $next = $wzOrder[$i + 1] }
    if ($next -eq 'dualsense' -and ((Get-Choice 'kbm_controls') -eq 'on' -or (Get-WizardPadType) -ne 'ps')) { $i++; $next = $wzOrder[$i + 1] }
    $next
}
# The step's text and state as things are now.
function Update-WizardStep {
    $id = $script:wzAt
    $wzTitle.Text = T $wzText[$id][0]
    $body = $wzText[$id][1]
    switch ($id) {
        'folder' {
            $d = Get-GameDir
            if ($d -and (Test-GameDir $d)) { $wzFolderState.Text = "Found: $d"; $wzFolderState.ForeColor = $Theme.Good }
            elseif ($d) { $wzFolderState.Text = "Not a valid title folder: $d (no MicrosoftGame.config or executable there)"; $wzFolderState.ForeColor = $Theme.Warn }
            else { $wzFolderState.Text = 'Not chosen yet.'; $wzFolderState.ForeColor = $Theme.Muted }
        }
        'saves' {
            # (Looked for once each time the step shows: it reads a few folders.)
            if ($null -eq $script:wzFound) {
                $form.Cursor = [System.Windows.Forms.Cursors]::WaitCursor
                try { $script:wzFound = @(Find-VeloSaves $Root (Get-GameDir) | Where-Object { $_.Build -notlike 'this install*' }) } catch { $script:wzFound = @() }
                finally { $form.Cursor = [System.Windows.Forms.Cursors]::Default }
            }
            $here = Get-SaveSummary (Join-Path $Root "data\$SaveTitle\saves")
            $wzSavesState.Text = if ($here) { "Here now: $($here.Count) save(s), last written $($here.Modified.ToString('d MMM yyyy HH:mm'))." } else { 'No saves here yet.' }
            $f = $script:wzFound | Select-Object -First 1
            $wzSavesNewest.Visible = [bool]$f
            if ($f) { $wzSavesNewest.Text = "Import the newest: $($f.Build), $($f.Count) save(s), $(if ($f.Modified) { $f.Modified.ToString('d MMM yyyy HH:mm') })" }
            else { $wzSavesState.Text += ' No saves of other builds found in the usual places: choose a folder or zip below, or press Next.' }
        }
        'input' { Set-WizardPicked @($wzPad, $wzKbm) $(if ((Get-Choice 'kbm_controls') -eq 'on') { $wzKbm } else { $wzPad }) }
        'shaders' {
            Set-WizardPicked @($wzShAll, $wzShDrawn) $(if ((Get-Choice 'pipeline_hold') -eq 'drawn') { $wzShDrawn } else { $wzShAll })
            $vp = Get-Choice 'vram_priority'
            $wzVram.Checked = $vp -eq 'on' -or ($vp -eq 'default' -and $script:cardMb -gt 12800)
        }
        'threads' {
            # What is set already, if a number; else the default (all threads less 2), set now.
            $have = [string](Get-Choice 'compile_threads')
            $v = if ($have -match '^\d+$') { [Math]::Min([Math]::Max(1, [int]$have), $wzThreadsMax) } else { [Math]::Max(1, $wzThreadsMax - 2) }
            if ($wzThreads.Value -ne $v) { $wzThreads.Value = $v }
            Update-WizardThreads
            Update-WizardCpu
        }
        'pacing' {
            Set-WizardPicked @($wzSmooth, $wzUncapped) $(if ((Get-Choice 'frame_pacing') -eq 'cap') { $wzUncapped } elseif ((Get-Choice 'frame_pacing') -eq 'smooth') { $wzSmooth } else { $null })
            if ($wzPaceMfg.Visible -and (Test-WizardMfgOn (Get-Choice 'mfg_unlocker') $gpu $Bin)) { $wzPaceMfg.Text = 'DLSS MFG unlock: on (from the next start)' }
            $wzPacingNote.Text = if ((Get-Choice 'kbm_controls') -eq 'on') { 'With mouse and keyboard, Uncapped is recommended: Smooth can make the mouse camera stutter.' } else { '' }
        }
        'controls' { Update-WizardKeys; $body = $wzKeyInfo.Text }
        'dualsense' { Update-WizardDualSense }
        'dlss5' { Update-WizardDlss5 }
        'dlss5tone' { Update-WizardDlss5Tone }
        'console' { Set-WizardPicked @($wzAuto, $wzX, $wzS) $(if ((Get-Choice '_console') -eq 's') { $wzS } elseif (-not $script:wzAutoConsole) { $wzX } else { $wzAuto }) }
        'display' {
            $mv = Get-Choice 'monitor'
            for ($i = 0; $i -lt $choices['monitor'].Tag.Count; $i++) { if ($choices['monitor'].Tag[$i][1] -eq $mv) { $wzMonitor.SelectedIndex = $i } }
            $bv = if ($gameChoices.Contains('borderless')) { Get-GameChoice 'borderless' } else { '' }
            Set-WizardPicked @($wzBorderless, $wzWindow) $(if ($bv -eq 'off') { $wzWindow } elseif ($bv -eq 'on') { $wzBorderless } else { $null })
        }
        'hdr' { Set-WizardPicked @($wzSdr, $wzHdr) $(if ((Get-Choice 'hdr') -eq 'on') { $wzHdr } else { $wzSdr }) }
        'dlssunlocked' {
            $st = Get-DlssUnlockedState
            Set-WizardPicked @($wzDuHave, $wzDuGet, $wzDuSkip) $(if ($st -like 'found:*') { $wzDuHave } else { $null })
            $wzDuNote.Text = if ($st -like 'found:*') { "DLSS Unlocked $st. It loads with the game; set frame generation in the game's menu (F10)." } else { '' }
        }
        'hdrtone' {
            foreach ($row in $wzHdrRows) {
                $from = if ($row[0] -eq 'opt') { $choices[$row[1]] } else { $gameChoices[$row[1]] }
                if ($from -and $from.SelectedIndex -ge 0 -and $from.SelectedIndex -lt $row[2].Items.Count) { $row[2].SelectedIndex = $from.SelectedIndex }
            }
            foreach ($s in $wzHdrSliders) { Sync-HdrSlider $s }
            # Screenshots taken or replaced since the list was made, then the picture with the settings as they are.
            $latestHdr = @(Get-HdrShots $Root)
            if (Test-HdrShotListChanged $script:hdrShots $latestHdr) { Update-HdrShotList }
            Update-HdrPreview
            Set-HdrShotsSeen
        }
        'quality' {
            $vd = 100; [void][int]::TryParse(((Get-Choice 'view_distance') -replace '[^0-9]', ''), [ref]$vd); if ($vd -lt 75 -or $vd -gt 200) { $vd = 100 }; $wzView.Value = $vd; Update-ViewLabel; Sync-WizardTexture
            Invoke-TopEndOffer
            $have = $gameChoices.Contains('quality_preset')
            foreach ($b in $wzQuality) { $b.Visible = $have }
            if ($have) {
                # Low (Performance) leaves All quality at the game's own (its rows hold the Series S values): shown as Low while
                # nothing has changed All quality since (12 Dec: the game's own stayed lit).
                $qTag = Get-GameChoice 'quality_preset'
                if ($qTag -in 'default', 'perf_low' -and $script:wzQualityPick -eq 'low') { $qTag = 'low' }
                Set-WizardPicked $wzQuality ($wzQuality | Where-Object { $_.Tag -eq $qTag } | Select-Object -First 1)
            }
            else { $body = 'The quality options come from the game''s settings file, which this package carries (bin\settings-template.ini) or the game writes at its first start. Press Next; set them on the In-game tab or in F10 later.' }
            # Ticked only when switched on: a box ticked by a default read as on, so it was never switched on (10 Dec).
            $wzRtUltra.Checked = (Get-Choice 'rt_experimental') -eq 'on'
            Update-WizardRtNote
            Sync-WizardRt
        }
        'atlas' { Sync-WizardAtlas }
        'mods' {
            $wzViseInstall.Visible = $false; $wzViseOn.Visible = $false; $wzViseOff.Visible = $false
            foreach ($cb in $wzModChecks) { $cb.Parent.Visible = $false }
            $body = 'Optional .dll and .asi plugins can be placed in the mods\ folder.'
        }
        'graphics' {
            $who = @{ nvidia = 'your NVIDIA card'; amd = 'your AMD card'; intel = 'your Intel card' }
            $body = "Upscaling renders fewer pixels and fills in the rest; frame generation adds pictures between the game's frames, for smoother motion. Choices for $(if ($mine) { $who[$mine] } else { 'any card' }):"
            $ready = $gameChoices.Contains('upscaler')
            $opts = $wzGraphics[$wzMaker]
            $btns = @($wzG1, $wzG2, $wzG3, $wzG4)
            for ($i = 0; $i -lt $btns.Count; $i++) { $has = $i -lt $opts.Count; if ($has) { $btns[$i].Text = $opts[$i][0] }; $btns[$i].Visible = $ready -and $has }
            # The choice set now picked, as the other pages show theirs: its upscaler, and frame generation on or off.
            if ($ready) {
                $up = Get-GameValue 'upscaler'
                $fgOn = Test-FrameGenerationEnabled (Get-GameValue 'frame_generation')
                $at = -1
                for ($i = 0; $i -lt $opts.Count; $i++) { if ($opts[$i][1] -eq $up -and ([bool]$opts[$i][2]) -eq $fgOn) { $at = $i; break } }
                Set-WizardPicked $btns $(if ($at -ge 0) { $btns[$at] } else { $null })
            }
            if (-not $ready) { $body = 'The upscaler and frame generation can be chosen once the game has started once (it writes its settings file then). Press Next; after the first start, choose them on your card maker''s tab (All options) or in the game''s F10 menu.' }
            $needHeap = $isNvidia -and ((Get-ShaderHeapMb -ExePath (Get-ActiveVeloExe -BinDir $Bin -RootDir $Root)) -lt (Get-WantedShaderHeapMb))
            $wzHeap.Visible = $needHeap
            $wzMfg.Visible = $wzMfgCard
            $wzMfg.Checked = Test-WizardMfgOn (Get-Choice 'mfg_unlocker') $gpu $Bin
            if ($needHeap -and -not $script:wzHeapAsked) {
                # Once per wizard: applied as soon as the page is drawn.
                $script:wzHeapAsked = $true
                [void]$form.BeginInvoke([System.Action]{ Invoke-WizardHeap })
            }
        }
        'home' {
            $d = Get-GameDir
            $ok = $d -and (Test-GameDir $d)
            $body = if ($ok) { "Ready: $(if ((Get-Choice '_console') -eq 's') { 'Xbox Series S' } else { 'Xbox Series X' }), $(if ((Get-Choice 'kbm_controls') -eq 'on') { 'mouse and keyboard' } else { 'controller' })." } else { 'The game''s folder is not set: press Setup wizard.' }
            if ($isNvidia -and ((Get-ShaderHeapMb -ExePath (Get-ActiveVeloExe -BinDir $Bin -RootDir $Root)) -lt (Get-WantedShaderHeapMb))) {
                $body += ' WARNING: REQUIRED 2048 MiB NVIDIA Shader Heap is NOT set -- this build will be unstable (crashes / broken rendering) until applied on Setup.'
            }
            if ($script:systemAlert) { $body += " $script:systemAlert" }
            $wzHomePlay.Enabled = [bool]$ok
            $wzHomeUpdate.Visible = [bool]$script:pendingUpdate
            if ($script:pendingUpdate) { $wzHomeUpdate.Text = "Update to $($script:pendingUpdate.Release.tag_name)" }
            $wzHomeState.Text = "Updates: $($status['update'].Text)"
            $missing = Get-MissingCompanions
            $wzHomeMissing.Visible = $missing.Count -gt 0
            $wzHomeState.Width = if ($missing.Count) { 290 } else { 540 }
            if ($missing.Count) {
                $wzHomeMissing.Text = "Recommended: $(@($missing | ForEach-Object { $_[0] }) -join ', ')"
                $tips.SetToolTip($wzHomeMissing, (@($missing | ForEach-Object { "$($_[0]): $($_[1])" }) -join "`r`n"))
            }
            $new = @(Get-HdrShots $Root | Where-Object { $_.LastWriteTime -gt (Get-HdrShotsSeen) }).Count
            $wzHomeHdr.Visible = $new -gt 0
            if ($new -gt 0) { $wzHomeHdr.Text = "HDR calibration: $new new screenshot$(if ($new -ne 1) { 's' })" }
            Update-HomeLayout ([bool]$script:pendingUpdate) ($new -gt 0)
        }
    }
    $wzBody.Text = T $body
    # A long text (four lines and more) ran into the step's first control: the step starts 22 under the
    # text's end (22: the measure comes out a little short), never higher than its usual place (156), and at most 40 lower (seen 10 Dec).
    $k = [Math]::Max(0.5, [double]$script:uiScale)
    $need = $wzBody.GetPreferredSize((New-Object System.Drawing.Size($wzBody.Width, 0))).Height
    $wzBody.Height = [Math]::Max([int](78 * $k), $need)
    $wzSteps[$id].Top = [int][Math]::Min(196 * $k, [Math]::Max(156 * $k, $wzBody.Top + $need + 22 * $k))
    $n = [array]::IndexOf($wzOrder, $id)
    $wzStepText.Text = if ($n -ge 0 -and $id -ne 'done') { ((T 'Question {0} of {1}') -f ($n + 1), ($wzOrder.Count - 1)) } else { '' }
    $wzJump.Visible = $id -notin @('mode', 'home')
    $script:wzJumping = $true
    try { $wzJump.SelectedIndex = $n } finally { $script:wzJumping = $false }
    $wzBack.Visible = $script:wzHistory.Count -gt 0 -and $id -ne 'home'
    # Next: where a step needs no answer (the folder once found, the graphics before the first start), or
    # to keep the answer shown.
    $wzReset.Visible = $wzResetKeys.ContainsKey($id)
    $wzNext.Visible = $id -in 'dlss5', 'dlss5tone', 'folder', 'saves', 'input', 'controls', 'dualsense', 'console', 'display', 'pacing', 'threads', 'shaders', 'hdr', 'hdrtone', 'graphics', 'dlssunlocked', 'quality', 'atlas', 'mods'
    $wzNext.Enabled = $id -ne 'folder' -or (Test-WizardFolder)
    # Every setting only at the last page (12 Dec, the user's: the wizard is the way in; the settings stay hidden
    # until its end, where All options is offered).
    $wzAll.Visible = $id -eq 'done'
}
function Show-WizardStep([string]$id, [bool]$back = $false) {
    if ($script:wzAt -and -not $back -and $script:wzAt -ne $id -and $script:wzAt -ne 'home') { $script:wzHistory.Add($script:wzAt) }
    # The new picture made first, then the page and it shown together.
    $wizard.SuspendLayout()
    try {
        Set-WizardBackdrop
        foreach ($k in $wzSteps.Keys) { $wzSteps[$k].Visible = $k -eq $id }
        $script:wzAt = $id
        Update-WizardStep
    } finally { try { Invoke-L10n $wizard } catch { }; $wizard.ResumeLayout() }
    if ($id -eq 'done') {
        try { Set-Content -LiteralPath $guideDone -Value (Get-Date -Format 'yyyy-MM-dd HH:mm') -Encoding ascii } catch { }
    }
    # The first thing to press: the picked answer, else the step's first button.
    $first = $wzSteps[$id].Controls | Where-Object { $_ -is [System.Windows.Forms.Button] -and $_.Visible } | Sort-Object { $_.Top } | Select-Object -First 1
    $picked = $wzSteps[$id].Controls | Where-Object { $_ -is [System.Windows.Forms.Button] -and $_.Visible -and $_.BackColor -eq $Theme.AccentDim } | Select-Object -First 1
    if ($picked) { [void]$picked.Focus() } elseif ($first) { [void]$first.Focus() } else { [void]$wzNext.Focus() }
}
function Move-WizardNext { if ($wzNext.Enabled) { Show-WizardStep (Get-WizardNext) } }
function Move-WizardBack {
    if ($script:wzHistory.Count -eq 0) { return }
    $prev = $script:wzHistory[$script:wzHistory.Count - 1]
    $script:wzHistory.RemoveAt($script:wzHistory.Count - 1)
    Show-WizardStep $prev $true
}
function Show-Wizard([string]$id) {
    Stop-Guide
    $saveTimer.Stop(); [void](Save-Choices)
    $sidebar.Visible = $false; $content.Visible = $false; $footer.Visible = $false
    $wizard.Visible = $true
    $script:wzHistory.Clear(); $script:wzAt = ''
    Show-WizardStep $id
}
function Hide-Wizard {
    $wizard.Visible = $false
    $sidebar.Visible = $true; $content.Visible = $true; $footer.Visible = $true
    Update-Sidebar
    [void](Get-StartButton).Focus()
}
New-FooterButton 'Wizard' 80 $footLeft { Show-Wizard $(if ((Get-GameDir) -and (Test-GameDir (Get-GameDir))) { 'home' } else { 'folder' }) } | Out-Null

# ================= show =================
# The setup pages see through to their artwork: labels, ticks and plain panels of the page's colour
# (cards, fields and buttons keep theirs). Not the scrolling lists, which redraw too slowly see-through.
function Set-SeeThrough($parent) {
    foreach ($c in $parent.Controls) {
        $kind = $c.GetType().Name
        if ($kind -in 'Label', 'LinkLabel', 'CheckBox', 'RadioButton', 'PictureBox' -or ($kind -eq 'Panel' -and -not $c.AutoScroll)) {
            if ($c.BackColor.ToArgb() -eq $Theme.Back.ToArgb()) { $c.BackColor = [System.Drawing.Color]::Transparent }
        }
        if ($c.Controls.Count -and $kind -notin 'DataGridView', 'ComboBox', 'NumericUpDown', 'TextBox') { Set-SeeThrough $c }
    }
}
Set-SeeThrough $wizard
Set-Skin $tabs
# Every control above the labels on its page (a note that wraps longer than its room does not cover a
# list or a button placed below it).
function Lift-Controls($parent) {
    foreach ($c in @($parent.Controls)) {
        if ($c -isnot [System.Windows.Forms.Label]) { $c.BringToFront() }
        if ($c.Controls.Count -gt 0 -and $c -isnot [System.Windows.Forms.DataGridView]) { Lift-Controls $c }
    }
}
foreach ($pg in $tabs.TabPages) { Lift-Controls $pg }
Update-Sidebar
Update-StartButtons
Update-Status
Update-Ultra
Set-OwnFonts $form
# (No accept button: Enter presses the button that has focus, never Start from a list or a key field.)
foreach ($b in @($sidebar.Controls) + @($footLeft.Controls) + @($footRight.Controls) + @($guideButtons.Controls)) { if ($b -is [System.Windows.Forms.Button]) { Add-FocusMark $b } }
$form.MinimumSize = New-Object System.Drawing.Size(760, 520)
Set-UiScale ($script:baseScale * $script:zoom)
$size = New-Object System.Drawing.Size([int][Math]::Min($designW * $script:uiScale, $screenArea.Width * 0.98), [int][Math]::Min($designH * $script:uiScale, $screenArea.Height * 0.96))
$form.Size = $size
$form.Location = New-Object System.Drawing.Point(($screenArea.X + [int](($screenArea.Width - $size.Width) / 2)), ($screenArea.Y + [int](($screenArea.Height - $size.Height) / 2)))
if ($script:atPoint) { $form.Location = $script:atPoint }
# ---- Recommended test settings for top-end PCs ----
# An RTX 5090 with a Ryzen X3D or a top Intel desktop processor (Core i9 12th to 14th generation K, Core
# Ultra 9 K) is offered, once, a test of the best picture: every quality option at Ultra, all ray tracing at
# Ultra with RT tuning Max (Experimental ray tracing kept off), volumetrics at full resolution, DLSS at Balanced and
# frame generation at 2x.
# The answer is kept in ultra-test-offered.txt beside bin\ (delete it to be asked again).
$cpuName = try { [string](@(Get-CimInstance Win32_Processor -ErrorAction Stop)[0].Name).Trim() } catch { '' }
function Test-TopEndPc {
    $gpuTop = $gpu -match 'RTX\s*5090'
    $cpuTop = ($cpuName -match 'Ryzen.*X3D') -or ($cpuName -match 'i9-1[2-4]\d{3}K') -or ($cpuName -match 'Ultra 9 2\d\dK')
    $gpuTop -and $cpuTop
}
$ultraOffered = Join-Path $Root 'ultra-test-offered.txt'
function Set-TopEndTest {
    if ($gameChoices.Contains('quality_preset')) { Set-GameChoice 'quality_preset' 'ultra' }
    # Volumetrics (fog, light shafts) ray marched at full resolution.
    if ($gameChoices.Contains('volumetrics_raymarch_resolution_unclamped')) { Set-GameChoice 'volumetrics_raymarch_resolution_unclamped' 'on' }
    if ($choices.Contains('rt_experimental')) { Set-ChoiceValue 'rt_experimental' 'off' }
    if ($gameChoices.Contains('rt_preset')) { Set-GameChoice 'rt_preset' 'ultra' }
    if ($choices.Contains('rt_ultra')) { Set-ChoiceValue 'rt_ultra' 'max' }
    if ($gameChoices.Contains('upscaler')) { Set-GameChoice 'upscaler' 'dlss' }
    if ($gameChoices.Contains('upscaler_mode')) { Set-GameChoice 'upscaler_mode' 'balanced' }
    if ($gameChoices.Contains('frame_generator')) { Set-GameChoice 'frame_generator' 'default' }
    if ($gameChoices.Contains('frame_generation')) { Set-GameChoice 'frame_generation' '2x' }
    if (Get-Command Sync-MakerPicks -ErrorAction SilentlyContinue) { Sync-MakerPicks }
    if (Get-Command Update-Ultra -ErrorAction SilentlyContinue) { Update-Ultra }
    Request-Save
}
function Get-InitialWizardStep([bool]$FolderOk, [bool]$HasExistingProfile) {
    if (-not $FolderOk) { return 'folder' }
    if ($HasExistingProfile) { return 'home' }
    return 'saves'
}
function Test-ShouldOfferTopEndTest([bool]$IsTopEnd, [bool]$AlreadyOffered, [string]$ProfileMarker) {
    if (-not $IsTopEnd -or $AlreadyOffered) { return $false }
    if ($ProfileMarker -and $ProfileMarker.Trim().Length -gt 0) { return $false }
    return $true
}
function Invoke-TopEndOffer {
    if (-not (Test-ShouldOfferTopEndTest (Test-TopEndPc) (Test-Path -LiteralPath $ultraOffered) (Get-ProfileMarker $gameIni))) { return }
    $q = "Recommended test for your PC ($gpu with $cpuName):`r`n`r`n" +
        "  - every quality option at Ultra, volumetrics at full resolution`r`n" +
        "  - all ray tracing at Ultra, with RT tuning Max`r`n" +
        "  - DLSS at Balanced`r`n" +
        "  - frame generation at 2x`r`n`r`n" +
        "The best picture velo can give, for testing on top-end hardware. Try it? Every setting can be changed after (Game and In-game tabs, or F10)."
    $a = [System.Windows.Forms.MessageBox]::Show($form, $q, 'Recommended test settings', 'YesNo', 'Question')
    try { Set-Content -LiteralPath $ultraOffered -Value "$(Get-Date -Format 'yyyy-MM-dd HH:mm') $a" -Encoding ascii } catch { }
    if ($a -eq 'Yes') {
        Set-TopEndTest
        Set-SaveState 'Recommended test settings set: Ultra, ray tracing Ultra, DLSS Balanced, frame generation 2x'
    }
}

$script:savedLauncherOptions = Get-LauncherOptionValues
$form.Add_Shown({
    try { Invoke-L10n $form } catch { }
    $script:setupText = $setupHint.Text
    $choices['system_checks'].Add_SelectedIndexChanged({ Update-SystemNotice })
    Update-SystemNotice
    # The denoiser recording's ray-tracing options back as they were, once its game has closed.
    try { Restore-RecordSettings } catch { }
    $form.Activate()
    $script:wzAutoConsole = ((Get-Choice '_console') -ne 's')
    $script:loading = $false
    # The Setup tab first: its top is the landing page (the newest of each track, and the game's folder).
    $tabs.SelectedIndex = 0
    Update-Sidebar
    # The first time the launcher opens: wizard or all options? With the wizard chosen: its Play screen (or
    # its questions while the game's folder is not set). Else the guide the first time.
    $folderOk = (Get-GameDir) -and (Test-GameDir (Get-GameDir))
    # A new install goes straight into the wizard (12 Dec, the user's: the wizard is the default way in; All
    # options waits at its last page). An install that chose All options before keeps it.
    if (-not $script:mode -and -not (Test-Path -LiteralPath $guideDone)) {
        $script:mode = 'wizard'; try { Write-LauncherState } catch { }
        $existingProfile = [bool](Get-ProfileMarker $gameIni)
        Show-Wizard (Get-InitialWizardStep $folderOk $existingProfile)
    }
    elseif ($script:mode -eq 'wizard') { Show-Wizard $(if ($folderOk) { 'home' } else { 'folder' }) }
    elseif (-not (Test-Path -LiteralPath $guideDone)) { Start-Guide } else { [void](Get-StartButton).Focus() }
    $padTimer.Start()
    # The builds folder (made, or asked for where Windows refuses) and this install's track.
    if ($script:gameFound) { $out.AppendText("Game folder: found and set to $($script:gameFound) (Setup tab: Browse... to choose another).`r`n") }
    try { foreach ($line in @(Initialize-Tracks $Root)) { $out.AppendText("$line`r`n") }; Update-Tracks } catch { $out.AppendText("Tracks: $($_.Exception.Message)`r`n") }
    # The shared launcher (both tracks, one window): kept up to date from this install, and opened in place
    # of this install's own launcher when this install is its track's current one.
    # Sync-Hub disabled
    if ($false) { try { foreach ($line in @(Sync-Hub $Root)) { $out.AppendText("$line`r`n") } } catch { $out.AppendText("Launcher: $($_.Exception.Message)`r`n") } }
    if ($false) {
        $b_ = Read-BuildJson $Root
        $tr_ = if ($b_ -and $b_.version) { Get-BuildTrack ([string]$b_.version) } else { '' }
        $cur_ = if ($tr_) { Get-TrackFolder $tr_ } else { '' }
        if ($tr_ -and $cur_ -and [IO.Path]::GetFullPath($cur_).TrimEnd('\') -ieq [IO.Path]::GetFullPath($Root).TrimEnd('\')) { Restart-InLauncher $tr_; return }
    }
    if ($Hub) { $form.Text = "$($form.Text)  -  $($TrackNames[$activeTrack])" }
    # (Off: says so on the Setup tab and release cards, checks nothing.)
    Start-UpdateCheck
    Start-ReleaseCards
    # The newest Release Candidate and Experimental build, for the landing cards (whatever Updates says).
    # Top-end PCs: the recommended test settings, once (not over the first start's questions).
    if ($folderOk -and $script:mode) { Invoke-TopEndOffer }
})
# Test hook (only while bin\launcher-drive-<its PID>.txt exists, which no package has): each line written to it is done
# and the file emptied, so the pages can be gone through and looked at without the mouse. Lines:
# "step <id>", "wizard" / "options" (Hide-Wizard), "tab <text>", "click <button text start>", "scroll <px>",
# "close" (the open dialog). What was done goes to bin\launcher-drive.log.
# (Each launcher its own file, by its process id: with two open, one took the other's lines.)
$driveFile = Join-Path $Bin "launcher-drive-$PID.txt"
$driveTimer = New-Object System.Windows.Forms.Timer
$driveTimer.Interval = 400
function Find-DriveButton($parent, [string]$text) {
    foreach ($c in $parent.Controls) {
        if ($c.Visible -and ($c -is [System.Windows.Forms.ButtonBase]) -and ((Get-EnText $c) -like "$text*" -or $c.Text -like "$text*")) { return $c }
        $f = Find-DriveButton $c $text
        if ($f) { return $f }
    }
    $null
}
$driveTimer.Add_Tick({
    if (-not (Test-Path -LiteralPath $driveFile)) { return }
    $lines = @(Get-Content -LiteralPath $driveFile -ErrorAction SilentlyContinue | Where-Object { $_.Trim() })
    if (-not $lines.Count) { return }
    Set-Content -LiteralPath $driveFile -Value '' -NoNewline
    $log = Join-Path $Bin 'launcher-drive.log'
    foreach ($l in $lines) {
        $verb, $rest = $l.Trim() -split '\s+', 2
        # The newest window open (a dialog over the launcher), whether or not it has the focus.
        $open = @([System.Windows.Forms.Application]::OpenForms | Where-Object { $_.Visible })
        $top = if ($open.Count) { $open[-1] } else { $form }
        try {
            $r = switch ($verb) {
                'step' { Show-WizardStep $rest; "step $rest" }
                'options' { Hide-Wizard; 'options' }
                'tab' { $pg = @($tabs.TabPages | Where-Object { (Get-EnText $_) -like "$rest*" -or $_.Text -like "$rest*" })[0]; if ($pg) { $tabs.SelectedTab = $pg; "tab $($pg.Text)" } else { "no tab $rest" } }
                'click' {
                    $b = Find-DriveButton $top $rest
                    if (-not $b) { $b = Find-DriveButton $form $rest }
                    if ($b) { "click $($b.Text)" | Add-Content -LiteralPath $log; $b.PerformClick(); "clicked $($b.Text)" } else { "no button $rest" }
                }
                'scroll' {
                    $sc = $null
                    if ($top -eq $form -and $tabs.Visible) { $sc = $tabs.SelectedTab } else { $sc = $top.ActiveControl }
                    foreach ($c in @($top.Controls)) { if ($c.AutoScroll -and $c.Visible) { $sc = $c } }
                    if ($tabs.Visible -and $top -eq $form) { $sc = $tabs.SelectedTab }
                    if ($sc) { $sc.AutoScrollPosition = New-Object System.Drawing.Point(0, [int]$rest); "scroll $rest on $($sc.Name)$($sc.Text)" } else { 'nothing to scroll' }
                }
                'buildview' { Show-BuildView $form $rest { Close-BuildView } $null $null; "build view on $rest" }
                'hdrfull' { Enter-HdrFull; 'hdr full' }
                'hdrback' { Exit-HdrFull; 'hdr back' }
                'bvinfo' { $b = $script:bv; $o = "slides $($b.Slides.Count); first: $(($b.Slides | Select-Object -First 3 | ForEach-Object { "[$($_[0])|$($_[1])]" }) -join ' ')"; try { $x = Get-BuildSlide $b.At; $o += "; slide ok $($x.Count)" } catch { $o += "; ERROR $($_.Exception.Message) at $($_.InvocationInfo.ScriptLineNumber)" }; $o }
                'closebuild' { Close-BuildView; 'build view closed' }
                'wall' { "wall $(if ($script:wallPath) { Split-Path $script:wallPath -Leaf } else { 'none' }) for $($wizard.ClientSize.Width)x$($wizard.ClientSize.Height)" }
                'wide' {
                    $pg = $tabs.SelectedTab; $w = $pg.ClientSize.Width
                    @($pg.Controls | Where-Object { $_.Visible -and ($_.Right - $pg.AutoScrollPosition.X) -gt $w } | ForEach-Object { "wide: $($_.GetType().Name) '$($_.Text)' x=$($_.Left) right=$($_.Right) (page $w)" })
                }
                'close' { if ($top -ne $form) { $top.Close(); "closed $($top.Text)" } else { 'no dialog' } }
                default { "unknown $l" }
            }
            $r | Add-Content -LiteralPath $log
        } catch { "error in '$l': $($_.Exception.Message)" | Add-Content -LiteralPath $log }
    }
})
$driveTimer.Start()
$form.Add_FormClosed({ $padTimer.Stop(); $driveTimer.Stop() })
[void]$form.ShowDialog()
