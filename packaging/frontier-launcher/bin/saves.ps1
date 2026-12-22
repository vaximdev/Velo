# Game saves from other builds (the launcher's Setup tab: Import saves...).
# Every velo build keeps the game's saves the same way: <data>\<title_id>\saves\0009000000000001\<config>\
# <container>~<hash>\v<N>\..., with the game's persistent local storage beside it (<data>\<title_id>\storage).
# Older builds / forks (including older installations) may also hold legacy un-hashed containers (<container>\.display + blobs),
# which velo migrates automatically on load. Known places:
#   %LOCALAPPDATA%\velo\data           velo's default data directory
#   %LOCALAPPDATA%\velo-launcher\launcher.ini   custom launcher custom data_dir, if set (or VELO_LAUNCHER_DIR)
#   %LOCALAPPDATA%\<other>\data        any other fork that keeps velo's layout under its own name
#   <install>\data                     packages that keep data beside themselves (portable packages), looked for near this install, on the Desktop, in
#                                      Downloads and Documents, and beside the game's folder
#   <this install>\data\<title_id>\save-backups\<time>   the saves an earlier import here replaced
# An import replaces this install's saves (and storage, when the source has it); what it replaces goes to
# save-backups first. If this install already has its own game profile settings (SettingsProfileSettings*),
# those stay this install's; on a fresh install with none yet, the imported SettingsProfileSettings* is kept
# so the game does not reset initial brightness/minimap setup screens (velo's settings.ini is never touched).

function Get-SaveTitleId([string]$RootDir = '', [string]$GameDir = '') {
    if (Get-Command Get-TitleId -ErrorAction SilentlyContinue) {
        $tid = Get-TitleId $RootDir $GameDir
        if ($tid -and $tid -ne '00000000') { return $tid }
    }
    if ($SaveTitle) { return $SaveTitle }
    return '00000000'
}
function Get-SaveScid([string]$TitleId = '') {
    if (-not $TitleId) { $TitleId = Get-SaveTitleId }
    return "00000000-0000-0000-0000-$($TitleId.ToLowerInvariant().PadLeft(12, '0'))"
}
$SaveTitle = Get-SaveTitleId
$SaveUser = '0009000000000001'
$SaveScid = Get-SaveScid $SaveTitle

function Test-SaveContainerName([string]$name) { $name -match '^[^~]+~[0-9A-Fa-f]{16}$' }
function Test-SettingsContainer([string]$name) { $name -like 'SettingsProfileSettings*' }

# Recognizes both modern versioned containers (<name>~<16 hex>) and legacy un-hashed containers
# (e.g. SARC0000, Player, SettingsProfileSettings containing .display or blob files; xgamesave.rs migrates them).
function Test-SaveContainerDir($dir) {
    if (-not $dir) { return $false }
    $info = if ($dir -is [IO.DirectoryInfo]) { $dir } else { Get-Item -LiteralPath ([string]$dir) -ErrorAction SilentlyContinue }
    if (-not ($info -is [IO.DirectoryInfo])) { return $false }
    if (Test-SaveContainerName $info.Name) { return $true }
    if ($info.Name -match '\.' -or $info.Name -match '^v\d+$') { return $false }
    if (Test-Path -LiteralPath (Join-Path $info.FullName '.display') -PathType Leaf) { return $true }
    if ($info.Name -match '^(SARC\d+|Player|SettingsProfileSettings)$') {
        $hasFiles = @(Get-ChildItem -LiteralPath $info.FullName -File -ErrorAction SilentlyContinue | Select-Object -First 1).Count -gt 0
        $hasVer = @(Get-ChildItem -LiteralPath $info.FullName -Directory -ErrorAction SilentlyContinue | Where-Object { $_.Name -match '^v\d+$' } | Select-Object -First 1).Count -gt 0
        return ($hasFiles -or $hasVer)
    }
    $false
}

# Finds the active user folder under <saves>: prefers 0009000000000001, then falls back to any 16-hex XUID folder
# that actually holds save containers.
function Get-SaveUserDir([string]$saves) {
    if (-not $saves -or -not (Test-Path -LiteralPath $saves)) { return $null }
    $preferred = Join-Path $saves $SaveUser
    $candidates = [System.Collections.Generic.List[string]]::new()
    if (Test-Path -LiteralPath $preferred -PathType Container) { $candidates.Add($preferred) }
    foreach ($u in @(Get-ChildItem -LiteralPath $saves -Directory -ErrorAction SilentlyContinue | Where-Object { $_.Name -match '^[0-9A-Fa-f]{16}$' -and $_.Name -ine $SaveUser })) {
        $candidates.Add($u.FullName)
    }
    foreach ($cand in $candidates) {
        $containers = @(Get-ChildItem -LiteralPath $cand -Directory -ErrorAction SilentlyContinue |
            ForEach-Object { Get-ChildItem -LiteralPath $_.FullName -Directory -ErrorAction SilentlyContinue } |
            Where-Object { (Test-SaveContainerDir $_) -and -not (Test-SettingsContainer $_.Name) })
        if ($containers.Count -gt 0) { return $cand }
    }
    $null
}

# A save folder's save containers (the game's settings not counted) and when the newest was written.
function Get-SaveSummary([string]$saves) {
    $user = Get-SaveUserDir $saves
    if (-not $user) { return $null }
    $containers = @(Get-ChildItem -LiteralPath $user -Directory -ErrorAction SilentlyContinue |
        ForEach-Object { Get-ChildItem -LiteralPath $_.FullName -Directory -ErrorAction SilentlyContinue } |
        Where-Object { (Test-SaveContainerDir $_) -and -not (Test-SettingsContainer $_.Name) })
    if (-not $containers.Count) { return $null }
    # Save slots (SARCnnnn) are what a player calls saves; the profile container (Player~) is not one.
    $slots = @($containers | Where-Object { $_.Name -like 'SARC*' })
    if ($slots.Count) { $containers = $slots }
    $newest = Get-ChildItem -LiteralPath $user -Recurse -File -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 1
    [pscustomobject]@{ Count = $containers.Count; Modified = $(if ($newest) { $newest.LastWriteTime } else { $null }) }
}

# The save slots of a saves folder, newest first: Slot (its number), Container (its folder), Mission (the name the
# game shows, "(Autosave) ..." for the autosave), Saved (when the game wrote it). The newest version (v<N>) of
# each slot holds a header (file 1): u32 version, u32 size, u64 hash, u32 Unix time saved, ..., the mission's
# name in UTF-16 from byte 36.
function Get-SaveSlots([string]$saves) {
    $user = Get-SaveUserDir $saves
    if (-not $user) { return @() }
    $out = foreach ($c in @(Get-ChildItem -LiteralPath $user -Directory -ErrorAction SilentlyContinue |
            ForEach-Object { Get-ChildItem -LiteralPath $_.FullName -Directory -ErrorAction SilentlyContinue } |
            Where-Object { (Test-SaveContainerDir $_) -and $_.Name -like 'SARC*' })) {
        $v = Get-ChildItem -LiteralPath $c.FullName -Directory -ErrorAction SilentlyContinue | Where-Object { $_.Name -match '^v(\d+)$' } |
            Sort-Object { [int]($_.Name.Substring(1)) } -Descending | Select-Object -First 1
        $mission = ''; $saved = $null
        if ($v) {
            $h = Join-Path $v.FullName '1'
            try {
                $b = [IO.File]::ReadAllBytes($h)
                if ($b.Length -ge 38) {
                    $t = [BitConverter]::ToUInt32($b, 16)
                    if ($t -gt 1500000000) { $saved = [DateTimeOffset]::FromUnixTimeSeconds($t).LocalDateTime }
                    $mission = [Text.Encoding]::Unicode.GetString($b, 36, [Math]::Min(256, $b.Length - 36)).Split([char]0)[0].Trim()
                }
            } catch { }
            if (-not $saved) {
                $f = Get-ChildItem -LiteralPath $v.FullName -File -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 1
                if ($f) { $saved = $f.LastWriteTime }
            }
        } else {
            $disp = Join-Path $c.FullName '.display'
            if (Test-Path -LiteralPath $disp -PathType Leaf) {
                try { $mission = ([IO.File]::ReadAllText($disp)).Trim() } catch { }
            }
            $f = Get-ChildItem -LiteralPath $c.FullName -File -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 1
            if ($f) { $saved = $f.LastWriteTime }
        }
        $num = -1; if ($c.Name -match '^SARC(\d+)(?:~|$)') { $num = [int]$Matches[1] }
        [pscustomobject]@{
            Slot = $num; Container = $c.Name; Path = $c.FullName
            Mission = $(if ($mission) { $mission } else { '(no name)' }); Saved = $saved
            Autosave = $mission -like '(Autosave)*'
        }
    }
    @($out | Sort-Object { if ($_.Saved) { $_.Saved } else { [datetime]::MinValue } } -Descending)
}

# Every place on this PC that holds saves, but this install's own: Path (the <data>\<title_id> folder),
# Build (what it is), Count, Modified; newest first.
function Find-VeloSaves([string]$root, [string]$gameDir) {
    $SaveTitle = Get-SaveTitleId $root $gameDir; $SaveScid = Get-SaveScid $SaveTitle
    if ($SaveTitle -ne '00000000') { $script:SaveTitle = $SaveTitle; $script:SaveScid = $SaveScid }
    $mine = [IO.Path]::GetFullPath((Join-Path $root "data\$SaveTitle")).TrimEnd('\')
    $found = [ordered]@{}
    $add = {
        param([string]$dir, [string]$build)
        try { $full = [IO.Path]::GetFullPath($dir).TrimEnd('\') } catch { return }
        if ($full -ieq $mine -or $found.Contains($full.ToLowerInvariant())) { return }
        $s = Get-SaveSummary (Join-Path $full 'saves')
        if ($s) { $found[$full.ToLowerInvariant()] = [pscustomobject]@{ Path = $full; Build = $build; Count = $s.Count; Modified = $s.Modified } }
    }
    $local = $env:LOCALAPPDATA
    # External launchers may keep data outside the install and default search roots.
    $customLauncherDir = if ($env:VELO_LAUNCHER_DIR) { $env:VELO_LAUNCHER_DIR }
        elseif ($local) { Join-Path $local 'velo-launcher' }
    if ($customLauncherDir) {
        try {
            $customLauncherIni = [IO.Path]::Combine($customLauncherDir, 'launcher.ini')
            if ([IO.File]::Exists($customLauncherIni)) {
                $dataLine = [IO.File]::ReadLines($customLauncherIni) | Where-Object { $_.StartsWith('data_dir=') } | Select-Object -Last 1
                if ($dataLine) {
                    # Unescape doubled backslashes from launcher.ini paths.
                    $customLauncherData = $dataLine.Substring('data_dir='.Length).Replace('\\', '\')
                    if ([IO.Path]::IsPathRooted($customLauncherData) -and $customLauncherData -notmatch '^[A-Za-z]:(?:$|[^\\/])') {
                        & $add ([IO.Path]::Combine($customLauncherData, $SaveTitle)) 'Custom launcher data folder'
                    }
                }
            }
        } catch {
            Write-Verbose "Could not read configured launcher data folder: $($_.Exception.Message)"
        }
    }
    if ($local) {
        & $add (Join-Path $local "velo\data\$SaveTitle") 'velo default folder'
        foreach ($d in Get-ChildItem -LiteralPath $local -Directory -ErrorAction SilentlyContinue) {
            $tag = "$($d.Name) (in %LOCALAPPDATA%)"
            & $add (Join-Path $d.FullName "data\$SaveTitle") $tag
            & $add (Join-Path $d.FullName $SaveTitle) $tag
        }
    }
    if ($env:USERPROFILE) {
        $localLow = Join-Path $env:USERPROFILE 'AppData\LocalLow'
        if (Test-Path -LiteralPath $localLow) {
            foreach ($d in Get-ChildItem -LiteralPath $localLow -Directory -ErrorAction SilentlyContinue) {
                & $add (Join-Path $d.FullName "data\$SaveTitle") "$($d.Name) (in LocalLow)"
                & $add (Join-Path $d.FullName $SaveTitle) "$($d.Name) (in LocalLow)"
            }
        }
    }
    if ($env:APPDATA -and (Test-Path -LiteralPath $env:APPDATA)) {
        foreach ($d in Get-ChildItem -LiteralPath $env:APPDATA -Directory -ErrorAction SilentlyContinue) {
            & $add (Join-Path $d.FullName "data\$SaveTitle") "$($d.Name) (in %APPDATA%)"
            & $add (Join-Path $d.FullName $SaveTitle) "$($d.Name) (in %APPDATA%)"
        }
    }
    # Packages that keep data beside themselves: a folder up to four down from these that has data\<title_id> or saves\.
    $near = @((Split-Path -Parent $root), [Environment]::GetFolderPath('Desktop'), [Environment]::GetFolderPath('MyDocuments'))
    if ($env:USERPROFILE) { $near += Join-Path $env:USERPROFILE 'Downloads' }
    if ($gameDir) { $near += $gameDir; $near += (Split-Path -Parent $gameDir) }
    foreach ($top in ($near | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -Unique)) {
        $dirs = @(Get-Item -LiteralPath $top) + @(Get-ChildItem -LiteralPath $top -Directory -Recurse -Depth 3 -ErrorAction SilentlyContinue)
        foreach ($d in $dirs) {
            $t = Join-Path $d.FullName "data\$SaveTitle"
            if (Test-Path -LiteralPath (Join-Path $t 'saves')) {
                $what = "velo package: $($d.Name)"

                if (Test-Path -LiteralPath (Join-Path $d.FullName 'bin\launcher.ps1')) { $what = "velo package: $($d.Name)" }
                & $add $t $what
            }
            # A shared or standalone folder of saves with saves\<user> directly beneath it (including standalone <title_id>
            # folders copied to Desktop/Downloads, or shared mission save packs). Deduplicated by full path in $add.
            elseif (Test-Path -LiteralPath (Join-Path $d.FullName 'saves')) {
                $what = if ($d.Name -ieq $SaveTitle -and $d.Parent) { "saves folder: $($d.Parent.Name)\$($d.Name)" } else { "saves folder: $($d.Name)" }
                & $add $d.FullName $what
            }
        }
    }
    # The saves earlier imports here replaced.
    $backups = Join-Path $mine 'save-backups'
    foreach ($b in Get-ChildItem -LiteralPath $backups -Directory -ErrorAction SilentlyContinue) { & $add $b.FullName "this install, before an import ($($b.Name))" }
    @($found.Values | Sort-Object { if ($_.Modified) { $_.Modified } else { [datetime]::MinValue } } -Descending)
}

function Remove-DirectoryForce([string]$dir) {
    if (-not (Test-Path -LiteralPath $dir)) { return }
    try {
        foreach ($item in @(Get-ChildItem -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue)) {
            if (($item.Attributes -band [IO.FileAttributes]::ReadOnly) -ne 0) {
                $item.Attributes = $item.Attributes -band (-bnot [IO.FileAttributes]::ReadOnly)
            }
        }
    } catch { }
    Remove-Item -LiteralPath $dir -Recurse -Force
}

function Copy-NormalizedSaves([string]$srcSaves, [string]$dstSaves) {
    $userDir = Get-SaveUserDir $srcSaves
    if (-not $userDir) { throw "no game saves in $srcSaves" }
    $userLeaf = Split-Path -Leaf $userDir
    if ($userLeaf -ieq $SaveUser) {
        Copy-Item -LiteralPath $srcSaves -Destination $dstSaves -Recurse -Force
    } else {
        $dstUser = Join-Path $dstSaves $SaveUser
        New-Item -ItemType Directory -Force $dstUser | Out-Null
        foreach ($child in @(Get-ChildItem -LiteralPath $userDir -Force -ErrorAction SilentlyContinue)) {
            Copy-Item -LiteralPath $child.FullName -Destination $dstUser -Recurse -Force
        }
    }
}

# A folder or zip shared by hand, as a <data>\<title_id> folder: the one it holds, or one made in `stage` from a
# zip or folder that starts lower down (at saves, at 0009000000000001, at the title's folder, or at the
# save containers themselves). Always verifies the matched candidate actually contains saves.
function Resolve-SaveSource([string]$path, [string]$stage = '') {
    $SaveTitle = Get-SaveTitleId; $SaveScid = Get-SaveScid $SaveTitle
    $getStageTitle = {
        if (-not $stage) { $stage = Join-Path ([IO.Path]::GetTempPath()) ('velo-save-stage-' + [guid]::NewGuid().ToString('n')) }
        Join-Path $stage 'title'
    }
    $from = $path
    if ((Get-Item -LiteralPath $path) -is [IO.FileInfo]) {
        if ([IO.Path]::GetExtension($path) -ine '.zip') { throw "$([IO.Path]::GetFileName($path)): choose a save folder or a .zip" }
        if (-not $stage) { $stage = Join-Path ([IO.Path]::GetTempPath()) ('velo-save-stage-' + [guid]::NewGuid().ToString('n')) }
        $from = Join-Path $stage 'unzipped'
        Expand-Archive -LiteralPath $path -DestinationPath $from -Force
    }
    $dirs = @(Get-Item -LiteralPath $from) + @(Get-ChildItem -LiteralPath $from -Directory -Recurse -Depth 6 -ErrorAction SilentlyContinue) |
        Sort-Object { $_.FullName.Length }
    foreach ($d in $dirs) {
        $candSaves = Join-Path $d.FullName 'saves'
        if ((Test-Path -LiteralPath $candSaves -PathType Container) -and (Get-SaveSummary $candSaves)) {
            $uDir = Get-SaveUserDir $candSaves
            if ($uDir -and ((Split-Path -Leaf $uDir) -ieq $SaveUser)) { return $d.FullName }
            $title = & $getStageTitle
            Remove-DirectoryForce $title
            New-Item -ItemType Directory -Force $title | Out-Null
            Copy-NormalizedSaves $candSaves (Join-Path $title 'saves')
            $sibStorage = Join-Path $d.FullName 'storage'
            if (Test-Path -LiteralPath $sibStorage -PathType Container) {
                Copy-Item -LiteralPath $sibStorage -Destination (Join-Path $title 'storage') -Recurse -Force
            }
            return $title
        }
        $into = $null; $what = $null; $storageSource = $null
        if ($d.Name -ieq 'saves' -and (Get-SaveSummary $d.FullName)) {
            $title = & $getStageTitle
            Remove-DirectoryForce $title
            New-Item -ItemType Directory -Force $title | Out-Null
            Copy-NormalizedSaves $d.FullName (Join-Path $title 'saves')
            if ($d.Parent) {
                $sibStorage = Join-Path $d.Parent.FullName 'storage'
                if (Test-Path -LiteralPath $sibStorage -PathType Container) {
                    Copy-Item -LiteralPath $sibStorage -Destination (Join-Path $title 'storage') -Recurse -Force
                }
            }
            return $title
        }
        elseif ($d.Name -match '^[0-9A-Fa-f]{16}$') {
            $hasContainers = @(Get-ChildItem -LiteralPath $d.FullName -Directory -ErrorAction SilentlyContinue |
                ForEach-Object { Get-ChildItem -LiteralPath $_.FullName -Directory -ErrorAction SilentlyContinue } |
                Where-Object { (Test-SaveContainerDir $_) -and -not (Test-SettingsContainer $_.Name) }).Count -gt 0
            if ($hasContainers) {
                $into = "saves\$SaveUser"
                $what = @(Get-ChildItem -LiteralPath $d.FullName -Force -ErrorAction SilentlyContinue)
            }
        }
        elseif ($d.Name -ieq $SaveScid) {
            $hasContainers = @(Get-ChildItem -LiteralPath $d.FullName -Directory -ErrorAction SilentlyContinue |
                Where-Object { (Test-SaveContainerDir $_) -and -not (Test-SettingsContainer $_.Name) }).Count -gt 0
            if ($hasContainers) { $into = "saves\$SaveUser"; $what = @($d) }
        }
        elseif ((Test-SaveContainerDir $d) -and -not (Test-SettingsContainer $d.Name)) {
            $into = "saves\$SaveUser\$SaveScid"; $what = @($d)
        }
        else {
            $c = @(Get-ChildItem -LiteralPath $d.FullName -Directory -ErrorAction SilentlyContinue | Where-Object { Test-SaveContainerDir $_ })
            $nonSettings = @($c | Where-Object { -not (Test-SettingsContainer $_.Name) })
            if ($nonSettings.Count) { $into = "saves\$SaveUser\$SaveScid"; $what = $c }
        }
        if ($into) {
            $title = & $getStageTitle
            Remove-DirectoryForce $title
            $to = Join-Path $title $into
            New-Item -ItemType Directory -Force $to | Out-Null
            foreach ($w in $what) { Copy-Item -LiteralPath $w.FullName -Destination $to -Recurse -Force }
            if ($storageSource -and (Test-Path -LiteralPath $storageSource -PathType Container)) {
                Copy-Item -LiteralPath $storageSource -Destination (Join-Path $title 'storage') -Recurse -Force
            }
            if (Get-SaveSummary (Join-Path $title 'saves')) { return $title }
        }
    }
    throw "no game saves in $([IO.Path]::GetFileName($path)) (looked for saves\$SaveUser, or save containers named <name>~<16 hex digits>)"
}

# Makes `source` (a <data>\<title_id> folder) this install's saves; returns what it did, a line each.
function Import-VeloSaves([string]$root, [string]$source) {
    if (@(Get-CimInstance Win32_Process -Filter "Name='velo.exe' OR Name='velo-znver5.exe' OR Name='velo-alderlake.exe' OR Name='velo-diag.exe' OR Name='velo-bench.exe'" -ErrorAction SilentlyContinue | Where-Object { [string]$_.CommandLine -notmatch '\bhdr-view\b' }).Count) { throw 'the game is running: close it, then import' }
    $SaveTitle = Get-SaveTitleId $root; $SaveScid = Get-SaveScid $SaveTitle
    if ($SaveTitle -ne '00000000') { $script:SaveTitle = $SaveTitle; $script:SaveScid = $SaveScid }
    if (-not (Get-SaveSummary (Join-Path $source 'saves'))) { throw "no game saves in $source" }
    $mine = Join-Path $root "data\$SaveTitle"
    $srcFull = [IO.Path]::GetFullPath($source).TrimEnd('\')
    $mineFull = [IO.Path]::GetFullPath($mine).TrimEnd('\')
    if ($srcFull -ieq $mineFull) { throw 'that folder is already this install''s saves' }
    New-Item -ItemType Directory -Force $mine | Out-Null
    $stamp = Get-Date -Format 'yyyy-MM-dd HH-mm-ss'
    $backup = Join-Path $mine "save-backups\$stamp"
    $lines = @()
    $parts = @('saves')
    if (Test-Path -LiteralPath (Join-Path $source 'storage')) { $parts += 'storage' }
    # What is replaced goes to save-backups first (copied, so this install is whole if a step fails).
    foreach ($p in $parts) {
        $have = Join-Path $mine $p
        if (Test-Path -LiteralPath $have) {
            New-Item -ItemType Directory -Force $backup | Out-Null
            Copy-Item -LiteralPath $have -Destination (Join-Path $backup $p) -Recurse -Force
        }
    }
    if (Test-Path -LiteralPath $backup) { $lines += "Saves: this install's own kept in data\$SaveTitle\save-backups\$stamp" }
    foreach ($p in $parts) {
        $to = Join-Path $mine $p
        Remove-DirectoryForce $to
        if ($p -eq 'saves') {
            Copy-NormalizedSaves (Join-Path $source 'saves') $to
        } else {
            Copy-Item -LiteralPath (Join-Path $source $p) -Destination $to -Recurse -Force
        }
    }
    # Preserve this install's own SettingsProfileSettings* ONLY if it already had one;
    # on a fresh install with none yet, keep the imported SettingsProfileSettings* so the game
    # does not reset initial brightness/minimap setup screens (velo's settings.ini is never touched).
    $saves = Join-Path $mine 'saves'
    $old = Join-Path $backup 'saves'
    $localSettings = if (Test-Path -LiteralPath $old) {
        @(Get-ChildItem -LiteralPath $old -Directory -Recurse -ErrorAction SilentlyContinue | Where-Object { Test-SettingsContainer $_.Name })
    } else { @() }
    if ($localSettings.Count -gt 0) {
        foreach ($s in @(Get-ChildItem -LiteralPath $saves -Directory -Recurse -ErrorAction SilentlyContinue | Where-Object { Test-SettingsContainer $_.Name })) {
            Remove-DirectoryForce $s.FullName
        }
        foreach ($s in $localSettings) {
            $rel = $s.FullName.Substring($old.Length).TrimStart('\')
            $dest = Join-Path $saves $rel
            New-Item -ItemType Directory -Force (Split-Path -Parent $dest) | Out-Null
            Copy-Item -LiteralPath $s.FullName -Destination $dest -Recurse -Force
        }
        $lines += 'Saves: the game''s settings (picture, controls, sound) kept as they were here'
    } else {
        $importedSettings = @(Get-ChildItem -LiteralPath $saves -Directory -Recurse -ErrorAction SilentlyContinue | Where-Object { Test-SettingsContainer $_.Name })
        if ($importedSettings.Count -gt 0) {
            $lines += 'Saves: initial profile settings kept from the import (skips first-time brightness/minimap setup)'
        }
    }
    $sum = Get-SaveSummary $saves
    if (-not $sum -or $sum.Count -le 0) { throw "import finished with no readable saves in $saves" }
    $lines += "Saves: $($sum.Count) save(s) imported from $source$(if ('storage' -in $parts) { ', with its local storage' })"
    $lines
}

# Adds the chosen save slots (`paths`: containers inside `source`'s saves) to this install's saves, each in
# place of the same slot here, the rest of this install's saves kept. This install's saves go to save-backups
# first. On a fresh install with no profile/settings containers yet, copies missing SettingsProfileSettings*,
# Player*, and storage from the source so imported slots are detected on first launch without resetting setup.
function Import-VeloSaveSlots([string]$root, [string]$source, [string[]]$paths) {
    if (@(Get-CimInstance Win32_Process -Filter "Name='velo.exe' OR Name='velo-znver5.exe' OR Name='velo-alderlake.exe' OR Name='velo-diag.exe' OR Name='velo-bench.exe'" -ErrorAction SilentlyContinue | Where-Object { [string]$_.CommandLine -notmatch '\bhdr-view\b' }).Count) { throw 'the game is running: close it, then import' }
    $SaveTitle = Get-SaveTitleId $root; $SaveScid = Get-SaveScid $SaveTitle
    if ($SaveTitle -ne '00000000') { $script:SaveTitle = $SaveTitle; $script:SaveScid = $SaveScid }
    $from = Join-Path $source 'saves'
    $srcUserDir = Get-SaveUserDir $from
    $srcUserLeaf = if ($srcUserDir) { Split-Path -Leaf $srcUserDir } else { $SaveUser }
    $mine = Join-Path $root "data\$SaveTitle"
    $saves = Join-Path $mine 'saves'
    $lines = @()
    if (Test-Path -LiteralPath $saves) {
        $stamp = Get-Date -Format 'yyyy-MM-dd HH-mm-ss'
        $backup = Join-Path $mine "save-backups\$stamp"
        New-Item -ItemType Directory -Force $backup | Out-Null
        Copy-Item -LiteralPath $saves -Destination (Join-Path $backup 'saves') -Recurse -Force
        $lines += "Saves: this install's own kept in data\$SaveTitle\save-backups\$stamp"
    }
    $fromFull = [IO.Path]::GetFullPath($from).TrimEnd('\')
    $normalizeRel = {
        param([string]$relPath)
        if ($srcUserLeaf -ine $SaveUser -and $relPath.StartsWith($srcUserLeaf + '\', [StringComparison]::OrdinalIgnoreCase)) {
            return $SaveUser + $relPath.Substring($srcUserLeaf.Length)
        }
        $relPath
    }
    $n = 0
    foreach ($p in $paths) {
        $full = [IO.Path]::GetFullPath($p).TrimEnd('\')
        if (-not $full.StartsWith($fromFull + '\', [StringComparison]::OrdinalIgnoreCase)) { continue }
        $rel = & $normalizeRel ($full.Substring($fromFull.Length + 1))
        $dest = Join-Path $saves $rel
        $parent = Split-Path -Parent $dest
        New-Item -ItemType Directory -Force $parent | Out-Null
        # The same slot here (its name before ~) goes, whatever its hash.
        $slot = ([IO.Path]::GetFileName($full) -split '~', 2)[0]
        foreach ($old in @(Get-ChildItem -LiteralPath $parent -Directory -ErrorAction SilentlyContinue | Where-Object { ($_.Name -split '~', 2)[0] -ieq $slot })) {
            Remove-DirectoryForce $old.FullName
        }
        Copy-Item -LiteralPath $full -Destination $dest -Recurse -Force
        $n++
    }
    if ($srcUserDir) {
        $haveSettings = @(Get-ChildItem -LiteralPath $saves -Directory -Recurse -ErrorAction SilentlyContinue | Where-Object { Test-SettingsContainer $_.Name }).Count -gt 0
        $havePlayer = @(Get-ChildItem -LiteralPath $saves -Directory -Recurse -ErrorAction SilentlyContinue | Where-Object { $_.Name -like 'Player*' -and (Test-SaveContainerDir $_) }).Count -gt 0
        foreach ($extra in @(Get-ChildItem -LiteralPath $srcUserDir -Directory -ErrorAction SilentlyContinue |
                ForEach-Object { Get-ChildItem -LiteralPath $_.FullName -Directory -ErrorAction SilentlyContinue })) {
            $wantSettings = (-not $haveSettings) -and (Test-SettingsContainer $extra.Name)
            $wantPlayer = (-not $havePlayer) -and ($extra.Name -like 'Player*') -and (Test-SaveContainerDir $extra)
            if ($wantSettings -or $wantPlayer) {
                $rel = & $normalizeRel ($extra.FullName.Substring($fromFull.Length + 1))
                $dest = Join-Path $saves $rel
                New-Item -ItemType Directory -Force (Split-Path -Parent $dest) | Out-Null
                Copy-Item -LiteralPath $extra.FullName -Destination $dest -Recurse -Force
            }
        }
    }
    $srcStorage = Join-Path $source 'storage'
    $dstStorage = Join-Path $mine 'storage'
    if ((Test-Path -LiteralPath $srcStorage -PathType Container) -and -not (Test-Path -LiteralPath $dstStorage)) {
        Copy-Item -LiteralPath $srcStorage -Destination $dstStorage -Recurse -Force
    }
    $lines += "Saves: $n save(s) added from $source, the rest of this install's saves kept"
    $lines
}
