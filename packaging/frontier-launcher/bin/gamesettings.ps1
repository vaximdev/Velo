# The game's own settings file, data\<title_id>\settings.ini, which the F10 menu reads and writes: shared by
# the launcher (its In-game tab, the video memory limit) and launch.ps1 (options moved there from
# options.ini). The game writes the file at its first start, each option with two comment lines above it:
#   ; Label. What it does.
#   ; Values: default, a, b. When a change takes effect.
#   key = value
# These functions read those rows and change single `key = value` lines, keeping everything else.

function Get-GameSettingsPath([string]$root) {
    $tid = if (Get-Command Get-TitleId -ErrorAction SilentlyContinue) { Get-TitleId $root } else { '00000000' }
    Join-Path (Join-Path (Join-Path $root 'data') $tid) 'settings.ini'
}
# The file as the game writes it at its first start (every option at default, with its comments), made by
# `velo.exe settings-template` when the package is built: the launcher shows the F10 options from it before
# the game has run, and the file is started from it when the launcher changes one first.
function Get-GameSettingsTemplate { Join-Path $(if ($Bin) { $Bin } else { $PSScriptRoot }) 'settings-template.ini' }

# The file's options as objects: Section, Key, Value, Label, About, Items (the values listed), When.
function Read-GameSettings([string]$path) {
    # Before the game's first start: the template's rows (all at default). A file the game has not written
    # whole yet (a few lines an older launcher wrote, before there was a template): its values over the
    # template's rows, so every option still shows.
    $template = Get-GameSettingsTemplate
    if (-not (Test-Path -LiteralPath $path)) { return , (Read-GameSettingsFile $template) }
    $rows = Read-GameSettingsFile $path
    if (-not (Test-Path -LiteralPath $template) -or $path -eq $template) { return , $rows }
    $have = @{}
    foreach ($r in $rows) { $have[$r.Key] = $r }
    $all = [System.Collections.Generic.List[object]]::new()
    # (Into a variable first: a function's list, written with a comma, reaches foreach as one object.)
    $templateRows = Read-GameSettingsFile $template
    foreach ($t in $templateRows) {
        $r = $have[$t.Key]
        if ($r) { $t.Value = $r.Value; $have.Remove($t.Key) }
        $all.Add($t)
    }
    # (Keys the template doesn't know, as the file has them.)
    foreach ($r in $rows) { if ($have.ContainsKey($r.Key)) { $all.Add($r) } }
    , $all
}
function Read-GameSettingsFile([string]$path) {
    $rows = [System.Collections.Generic.List[object]]::new()
    if (-not $path -or -not (Test-Path -LiteralPath $path)) { return , $rows }
    $lines = [IO.File]::ReadAllLines($path)
    $section = ''
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $l = $lines[$i].Trim()
        if ($l -match '^\[(.+)\]$') { $section = $Matches[1]; continue }
        if ($l -notmatch '^([a-z0-9_]+)\s*=\s*(.*?)\s*$') { continue }
        $key = $Matches[1]; $value = $Matches[2]
        $label = $key; $about = ''; $items = @(); $when = ''
        $first = if ($i -ge 2) { $lines[$i - 2].Trim() } else { '' }
        $second = if ($i -ge 1) { $lines[$i - 1].Trim() } else { '' }
        if ($second -match '^;\s*Values:\s*(.+?)\.\s+(.*)$') {
            $items = @($Matches[1] -split ',\s*'); $when = $Matches[2]
            if ($first -match '^;\s*(.+?)\.\s+(.*)$') { $label = $Matches[1]; $about = $Matches[2] }
            elseif ($first -match '^;\s*(.+?)\.?$') { $label = $Matches[1] }
        }
        $rows.Add([pscustomobject]@{ Section = $section; Key = $key; Value = $value; Label = $label; About = $about; Items = $items; When = $when })
    }
    , $rows
}

# The game uses the last value and permits trailing comments in settings.ini.
function Get-GameSettingValue($rows, [string]$key) {
    $row = $rows | Where-Object Key -eq $key | Select-Object -Last 1
    if ($row) { ($row.Value -replace '[;#].*$', '').Trim() }
}

function Test-FrameGenerationEnabled([string]$Multiplier, [string]$XessMultiplier = '') {
    $Multiplier.Trim() -match '^[2-6]x$' -or $XessMultiplier.Trim() -match '^[2-4]x?$'
}

function Get-DefaultRrMode([string]$upscaler, [string]$mode) {
    # rr_mode = default follows upscaler_mode in the engine; never force balanced (#147).
    $null
}

$script:GameSettingsLocksHeld = @{}
function Get-GameSettingsLockKey([string]$path) {
    $norm = [IO.Path]::GetFullPath($path).TrimEnd('\', '/').ToLowerInvariant()
    $bytes = [Text.Encoding]::UTF8.GetBytes($norm)
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return (-join ($sha.ComputeHash($bytes) | ForEach-Object { $_.ToString('x2') })).Substring(0, 32) }
    finally { $sha.Dispose() }
}
function Ensure-LinuxFlockType {
    if (-not ('FrontierPosixLock' -as [type])) {
        Add-Type -TypeDefinition @'
using System.Runtime.InteropServices;
public static class FrontierPosixLock {
    [DllImport("libc", SetLastError = true)]
    private static extern int open([MarshalAs(UnmanagedType.LPUTF8Str)] string pathname, int flags, int mode);
    [DllImport("libc", SetLastError = true)]
    private static extern int close(int fd);
    [DllImport("libc", SetLastError = true)]
    private static extern int flock(int fd, int operation);
    public static int OpenLockFile(string path, out int errno) {
        // Linux UAPI: O_RDWR (2) | O_CREAT (0x40) | O_CLOEXEC (0x80000), mode 0666
        int fd = open(path, 2 | 0x40 | 0x80000, 438);
        errno = fd >= 0 ? 0 : Marshal.GetLastWin32Error();
        return fd;
    }
    public static int TryLockExNb(int fd) {
        if (flock(fd, 6) == 0) return 0;
        int e = Marshal.GetLastWin32Error();
        return e == 0 ? -1 : e;
    }
    public static void Close(int fd, bool unlock) {
        if (fd < 0) return;
        if (unlock) flock(fd, 8);
        close(fd);
    }
}
'@
    }
}
function Invoke-WithGameSettingsLock([string]$path, [scriptblock]$action, [int]$TimeoutMs = 15000) {
    $path = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($path)
    $key = Get-GameSettingsLockKey $path
    if ($script:GameSettingsLocksHeld.ContainsKey($key)) { return (& $action) }
    # First-run edits and preset launches can reach the lock before the title has made its data folder.
    try {
        [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path))
    } catch {
        Write-Error -ErrorRecord $_
    }
    $lockFile = "$path.lock"
    $onLinux = [bool](Get-Variable IsLinux -ValueOnly -ErrorAction SilentlyContinue)
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $stream = $null
    if ($onLinux) {
        Ensure-LinuxFlockType
        $openErrno = 0
        $fd = [FrontierPosixLock]::OpenLockFile($lockFile, [ref]$openErrno)
        if ($fd -lt 0) {
            throw [IO.IOException]::new("Failed to open settings lock ($lockFile): errno=$openErrno")
        }
        $locked = $false
        try {
            while (-not $locked) {
                $errno = [FrontierPosixLock]::TryLockExNb($fd)
                if ($errno -eq 0) { $locked = $true; break }
                if (($errno -ne 11 -and $errno -ne 4) -or $sw.ElapsedMilliseconds -ge $TimeoutMs) {
                    throw [IO.IOException]::new("Failed to acquire settings lock ($lockFile): errno=$errno")
                }
                Start-Sleep -Milliseconds 20
            }
            $script:GameSettingsLocksHeld[$key] = $true
            try { return (& $action) }
            finally { $script:GameSettingsLocksHeld.Remove($key) }
        } finally {
            [FrontierPosixLock]::Close($fd, $locked)
        }
    }
    while ($null -eq $stream) {
        try {
            $stream = [IO.FileStream]::new($lockFile, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
        } catch [UnauthorizedAccessException] {
            throw
        } catch [IO.IOException] {
            $hr = $_.Exception.HResult
            $busy = ($hr -eq -2147024864) -or ($hr -eq -2147024863)
            if (-not $busy -or $sw.ElapsedMilliseconds -ge $TimeoutMs) { throw }
            Start-Sleep -Milliseconds 20
        }
    }
    $script:GameSettingsLocksHeld[$key] = $true
    try { return (& $action) }
    finally {
        $script:GameSettingsLocksHeld.Remove($key)
        $stream.Dispose()
    }
}
function Get-ProfileMarker([string]$path) {
    if (-not (Test-Path -LiteralPath $path)) { return '' }
    foreach ($l in [IO.File]::ReadAllLines($path)) { if ($l -match '^\s*;\s*frontier-profile:\s*(\S.*?)\s*$') { return $Matches[1] } }
    ''
}
function Update-GameSettingsFile([string]$path, [scriptblock]$change) {
    return (Invoke-WithGameSettingsLock $path {
        $nonce = "{0}-{1}" -f $PID, ([Guid]::NewGuid().ToString('N').Substring(0, 12))
        $staged = "$path.$nonce.staged-tmp"
        $backup = "$path.$nonce.replace-bak"
        try {
            if (Test-Path -LiteralPath $path) { [IO.File]::Copy($path, $staged, $true) }
            $res = & $change $staged
            if ($res -eq $false) { return $false }
            if (-not (Test-Path -LiteralPath $staged)) { throw [IO.IOException]::new("Staged settings file missing before commit: $staged") }
            if (-not (Test-Path -LiteralPath $path)) { [IO.File]::Move($staged, $path); return $res }
            try { [IO.File]::Replace($staged, $path, $backup) }
            catch {
                if (-not (Test-Path -LiteralPath $path) -and (Test-Path -LiteralPath $backup)) { [IO.File]::Move($backup, $path) }
                throw
            }
            Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue
            return $res
        } finally { if (Test-Path -LiteralPath $staged) { Remove-Item -LiteralPath $staged -Force -ErrorAction SilentlyContinue } }
    })
}
function Write-GameSettingsStaged([string]$path, $values, [string]$ProfileMarker = '', [switch]$ClearProfileMarker, [switch]$PreserveLayout) {
    $lines = [System.Collections.Generic.List[string]]::new()
    $existed = Test-Path -LiteralPath $path
    # None yet (the game has not started): the whole file, from the template, so it is as the game writes it.
    $from = if ($existed) { $path } else { Get-GameSettingsTemplate }
    # A file the game has not written whole (no option comments): the template's, with the file's values.
    $template = Get-GameSettingsTemplate
    $partial = @{}
    $reconstructed = $false
    $origMarkerLine = ''
    $origValues = @{}
    if (-not $PreserveLayout -and $existed -and (Test-Path -LiteralPath $template) -and -not (Select-String -LiteralPath $path -Pattern '^\s*;\s*Values:' -Quiet)) {
        $reconstructed = $true
        foreach ($l in [IO.File]::ReadAllLines($path)) {
            if (-not $origMarkerLine -and $l -match '^\s*;\s*frontier-profile:\s*(\S.*?)\s*$') { $origMarkerLine = $l }
            if ($l -match '^\s*([a-z0-9_]+)\s*=\s*(.*?)\s*$') {
                $partial[$Matches[1]] = $Matches[2]
                $origValues[$Matches[1]] = ($Matches[2] -replace '[;#].*$', '').Trim()
            }
        }
        $from = $template
    }
    if (Test-Path -LiteralPath $from) { foreach ($l in [IO.File]::ReadAllLines($from)) { $lines.Add($l) } }
    if ($reconstructed -and $origMarkerLine) { $lines.Insert(0, $origMarkerLine) }
    $rowsChanged = (-not $existed) -and ($lines.Count -gt 0)
    $formatChanged = $reconstructed
    # A new file starts without a game frame-rate cap unless the caller supplies one.
    if (-not $existed -and -not $values.Contains('frame_rate')) {
        $withRate = [ordered]@{ frame_rate = 'unlimited' }
        foreach ($k in $values.Keys) { $withRate[$k] = $values[$k] }
        $values = $withRate
    }
    $requestedKeys = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($rk in $values.Keys) { [void]$requestedKeys.Add($rk) }
    if ($partial.Count) {
        $merged = [ordered]@{}
        foreach ($k in $partial.Keys) { $merged[$k] = $partial[$k] }
        foreach ($k in $values.Keys) { $merged[$k] = $values[$k] }
        $values = $merged
    }
    foreach ($k in $values.Keys) {
        $wantVal = [string]$values[$k]
        $wantNorm = ($wantVal -replace '[;#].*$', '').Trim()
        $line = "$k = $wantVal"
        $at = -1
        for ($i = $lines.Count - 1; $i -ge 0; $i--) { if ($lines[$i] -match "^\s*$([regex]::Escape($k))\s*=(.*)$") { $at = $i; break } }
        if ($at -ge 0) {
            $baseNorm = if ($reconstructed -and $origValues.ContainsKey($k)) { $origValues[$k] } else { ($Matches[1] -replace '[;#].*$', '').Trim() }
            if ($lines[$at] -eq $line) {
                if ($reconstructed -and $requestedKeys.Contains($k) -and $origValues.ContainsKey($k) -and $baseNorm -ne $wantNorm) { $rowsChanged = $true }
                continue
            }
            if ($baseNorm -ne $wantNorm) {
                $lines[$at] = $line
                $rowsChanged = $true
            } else {
                $lines[$at] = $line
                $formatChanged = $true
            }
            continue
        }
        $head = $lines.IndexOf('[picture]')
        if ($head -lt 0) { $lines.Add('[picture]'); $head = $lines.Count - 1 }
        $lines.Insert($head + 1, $line)
        if (-not $reconstructed -or -not $origValues.ContainsKey($k) -or $origValues[$k] -ne $wantNorm) { $rowsChanged = $true }
    }
    $changed = $rowsChanged -or $formatChanged
    if ($ProfileMarker) {
        $want = "; frontier-profile: $ProfileMarker"
        $filtered = [System.Collections.Generic.List[string]]::new()
        $filtered.Add($want)
        foreach ($l in $lines) { if ($l -notmatch '^\s*;\s*frontier-profile:') { $filtered.Add($l) } }
        if ($lines.Count -ne $filtered.Count -or ($lines.Count -gt 0 -and $lines[0] -ne $want)) { $changed = $true }
        $lines = $filtered
    } elseif ($ClearProfileMarker -and $rowsChanged) {
        $filtered = [System.Collections.Generic.List[string]]::new()
        foreach ($l in $lines) {
            if ($l -match '^\s*;\s*frontier-profile:') { $changed = $true; continue }
            $filtered.Add($l)
        }
        $lines = $filtered
    }
    if (-not $changed) { return [pscustomobject]@{ Changed = $false; RowsChanged = $false } }
    [IO.File]::WriteAllLines($path, $lines)
    [pscustomobject]@{ Changed = $true; RowsChanged = $rowsChanged }
}
# Sets `key = value` for each entry of $values (an ordered dictionary) in place of the key's line, or under
# [picture] for a key the file has no line for (the game adds its comments at its next start).
function Write-GameSettings([string]$path, $values, [string]$ProfileMarker = '', [switch]$ClearProfileMarker, [hashtable]$Result = $null) {
    $res = Update-GameSettingsFile $path {
        param($staged)
        $r = Write-GameSettingsStaged $staged $values -ProfileMarker $ProfileMarker -ClearProfileMarker:$ClearProfileMarker
        if (-not $r.Changed) { return $false }
        $r
    }
    if ($null -ne $Result) { $Result['RowsChanged'] = [bool]($res -and $res.RowsChanged) }
}

# Seed missing rows under the same lock as the staged write. Keep explicit values and comments.
function Seed-GameSettings([string]$path, $values, [switch]$MigrateBorderless, [string[]]$ReplaceDefaultKeys = @(), [switch]$SeedRrMode, [string]$RrUpscalerOverride = '') {
    [void](Update-GameSettingsFile $path {
        param($staged)
        $present = @{}
        foreach ($row in (Read-GameSettingsFile $staged)) {
            $present[$row.Key] = ($row.Value -replace '[;#].*$', '').Trim()
        }
        $missing = [ordered]@{}
        foreach ($key in $values.Keys) {
            if (-not $present.ContainsKey($key) -or ($key -in $ReplaceDefaultKeys -and $present[$key] -in '', 'default') -or
                ($MigrateBorderless -and $key -eq 'borderless' -and $present[$key] -eq 'default')) {
                $missing[$key] = $values[$key]
            }
        }
        if ($SeedRrMode) {
            $upscaler = if ($RrUpscalerOverride) { $RrUpscalerOverride } else { $present['upscaler'] }
            $rrDefault = Get-DefaultRrMode $upscaler $present['rr_mode']
            if ($rrDefault) { $missing['rr_mode'] = $rrDefault }
        }
        if (-not $missing.Count) { return $false }
        Write-GameSettingsStaged $staged $missing -PreserveLayout
    })
}

# Apply game rows once per profile name and preset content. The marker is
# committed with the settings and survives edits made by the in-game menu.
function Apply-ProfileGameSettings([string]$path, $values, [string]$ProfileMarker) {
    [void](Update-GameSettingsFile $path {
        param($staged)
        if ((Get-ProfileMarker $staged) -eq $ProfileMarker) { return $false }

        $toWrite = [ordered]@{}
        foreach ($key in $values.Keys) { $toWrite[$key] = $values[$key] }
        $rows = Read-GameSettingsFile $staged
        foreach ($key in 'resolution', 'borderless', 'rr_mode') {
            $value = Get-GameSettingValue $rows $key
            if ($value -and $value -ne 'default') { $toWrite.Remove($key) }
        }
        Write-GameSettingsStaged $staged $toWrite -ProfileMarker $ProfileMarker -PreserveLayout
    })
}

function Get-LaunchDisplayMode([string]$path, $options) {
    $row = (Read-GameSettingsFile $path) | Where-Object { $_.Key -eq 'borderless' } | Select-Object -Last 1
    $fromGame = if ($row) { ($row.Value -replace '[;#].*$', '').Trim() }
    if ($fromGame -in @('on', 'borderless')) { return 'borderless' }
    if ($fromGame -in @('off', 'windowed')) { return 'windowed' }
    if ($options['display_mode'] -in @('borderless', 'windowed', 'fullscreen')) { return $options['display_mode'] }
    switch ($options['borderless']) {
        { $_ -in @('on', 'borderless') } { return 'borderless' }
        { $_ -in @('off', 'windowed') } { return 'windowed' }
    }
}

# Options earlier launchers kept in options.ini that the game's settings file (and F10) now own: a value
# other than "leave it to the game" is moved into settings.ini once and options.ini's line set back, so
# F10 can change it again. Returns what was moved, as text.
$MovedToGame = [ordered]@{
    # options.ini key = @(the value that leaves it to the game, settings.ini key, map from options.ini's value)
    frame_rate     = @('menu', 'frame_rate', { param($v) $v })
    antilag2       = @('menu', 'antilag2', { param($v) $v })
    borderless     = @('menu', 'borderless', { param($v) if ($v -in @('on', 'borderless')) { 'on' } elseif ($v -in @('off', 'windowed')) { 'off' } })
    vehicle_camera = @('menu', 'vehicle_camera', { param($v) $v })
    vram_limit     = @('menu', 'vram_limit', { param($v) if ($v -eq 'off') { 'off' } else { "$v%" } })
}
$GameSizes = @('3840x2160', '2560x1440', '1920x1080', '1664x936', '1280x720', '2560x1080', '3440x1440', '3840x1600',
    '5120x1440', '5120x2160')
function Move-OptionsToGame([string]$optionsIni, [string]$gameIni) {
    if (-not (Test-Path -LiteralPath $optionsIni)) { return @() }
    $lines = [System.Collections.Generic.List[string]]::new()
    foreach ($l in [IO.File]::ReadAllLines($optionsIni)) { $lines.Add($l) }
    $toGame = [ordered]@{}
    $moved = @()
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $t = ($lines[$i] -replace '[;#].*$', '').Trim()
        if ($t -notmatch '^([a-z0-9_]+)\s*=\s*(.+)$') { continue }
        $k = $Matches[1].ToLowerInvariant(); $v = $Matches[2].Trim().ToLowerInvariant()
        $leave = $null; $value = $null; $target = $k
        if ($MovedToGame.Contains($k)) {
            $m = $MovedToGame[$k]; $leave = $m[0]; $target = $m[1]
            if ($v -ne $leave) { $value = & $m[2] $v }
        } elseif ($k -eq 'resolution' -and $v -in $GameSizes) {
            $leave = 'default'; $value = $v
        }
        if ($null -ne $value) {
            $toGame[$target] = $value
            $lines[$i] = [regex]::Replace($lines[$i], '^([^=]+=\s*)[^;#]*', ('$1' + $leave + ' ')).TrimEnd()
            $moved += "$k = $v"
        }
    }
    if ($moved.Count -gt 0) {
        # An explicit legacy borderless setting also fills a template's unset display choice.
        Seed-GameSettings $gameIni $toGame -MigrateBorderless -ReplaceDefaultKeys @('resolution')
        [IO.File]::WriteAllLines($optionsIni, $lines)
    }
    $moved
}
