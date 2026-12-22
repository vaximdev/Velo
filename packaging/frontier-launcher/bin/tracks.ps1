# Multi-track remote downloads are disabled on this package.

$TrackNames = @{ rc = 'velo experimental'; experimental = 'velo experimental' }
$RollbackKeep = 0

function Get-BuildTrack([string]$version) { 'rc' }
function Read-BuildJson([string]$root) { $null }
function Get-Tracks { @{} }
function Save-Tracks($tracks) { }
function Test-Writable([string]$dir) { $true }
function Get-TrackFolder([string]$track) { '' }
function Set-TrackFolder([string]$track, [string]$folder) { }
function Initialize-Tracks([string]$root) { @() }
function Get-SuggestedBuildsFolder([string]$root) { $root }
function New-TrackFolderPath([string]$track, [string]$version, [bool]$ownFolder) { $root }
function Copy-PlayerFiles([string]$from, [string]$to) { }
function Get-SharedCache([string]$root, [string]$preset = '', [string]$localAppData = $env:LOCALAPPDATA) {
    if ($preset) { return @($preset, "VELO_CACHE_DIR set before the launch, kept as it is ($preset)") }
    if ($localAppData) {
        $shared = Join-Path (Join-Path $localAppData 'velo-epoch3-frontier') 'cache-v06'
        try {
            [void][IO.Directory]::CreateDirectory($shared)
            $probe = Join-Path $shared ('.write-test-' + [guid]::NewGuid())
            [IO.File]::WriteAllText($probe, '')
            [IO.File]::Delete($probe)
            return @($shared, "the shared cache folder, kept across installs and updates ($shared)")
        } catch { }
    }
    @((Join-Path $root 'cache-v06'), 'this install''s own (cache-v06)')
}
function Resolve-RealPath([string]$path) {
    $full = [IO.Path]::GetFullPath($path).TrimEnd('\', '/')
    for ($hop = 0; $hop -lt 32; $hop++) {
        $root = [IO.Path]::GetPathRoot($full)
        $parts = @($full.Substring($root.Length).Split([char[]]@('\', '/'), [StringSplitOptions]::RemoveEmptyEntries))
        $at = $root
        $linked = $null
        for ($k = 0; $k -lt $parts.Count; $k++) {
            $at = Join-Path $at $parts[$k]
            $item = Get-Item -LiteralPath $at -Force -ErrorAction SilentlyContinue
            if (-not $item) { break }
            $target = @($item.Target | Where-Object { $_ })
            if (-not $item.LinkType -or -not $target.Count) { continue }
            $next = [string]$target[0]
            if ($next -match '^Volume\{') { $next = '\\?\' + $next }
            if (-not [IO.Path]::IsPathRooted($next)) { $next = Join-Path (Split-Path -Parent $at) $next }
            foreach ($rest in @($parts | Select-Object -Skip ($k + 1))) { $next = Join-Path $next $rest }
            $linked = $next
            break
        }
        if (-not $linked) { return $full }
        $full = [IO.Path]::GetFullPath($linked).TrimEnd('\', '/')
    }
    $full
}
function Move-LegacyCache([string]$from, [string]$to, $sameDrive = $null, [hashtable]$outcome = @{}) {
    if (-not (Test-Path -LiteralPath $from -PathType Container)) { return }
    $fromFull = [IO.Path]::GetFullPath($from).TrimEnd('\', '/')
    $toFull = [IO.Path]::GetFullPath($to).TrimEnd('\', '/')
    $fromReal = Resolve-RealPath $fromFull
    $toReal = Resolve-RealPath $toFull
    if ($fromReal -eq $toReal) { return }
    $copiedMark = Join-Path $fromFull '.velo-copied'
    if ((Test-Path -LiteralPath $copiedMark -PathType Leaf) -and ([IO.File]::ReadAllText($copiedMark) -eq $toReal)) { return }
    $scopes = @(Get-PackScopes $fromFull)
    if (-not $scopes.Count -and -not @(Get-MissingCacheItems $fromFull $toFull | Where-Object { $_.From -ne $copiedMark }).Count) { return }
    if ($null -eq $sameDrive) { $sameDrive = [IO.Path]::GetPathRoot($fromReal) -eq [IO.Path]::GetPathRoot($toReal) }
    $lock = $null
    $packLocks = @()
    $stagings = @{}
    $published = @()
    $copied = $false
    try {
        [void][IO.Directory]::CreateDirectory($toFull)
        try {
            $lock = [IO.FileStream]::new((Join-Path $toFull '.velo-migrate.lock'), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None, 1, [IO.FileOptions]::DeleteOnClose)
        } catch {
            $outcome.Refused = $true
            return "shader cache: another launcher is moving a cache into $toFull, so $fromFull is left for the next launch"
        }
        foreach ($side in 'source', 'destination') {
            $busy = @()
            foreach ($s in $scopes) {
                $dir = if ($side -eq 'source') { $s.Dir } else { $toFull + $s.Dir.Substring($fromFull.Length) }
                try {
                    [void][IO.Directory]::CreateDirectory($dir)
                    $packLocks += [IO.FileStream]::new((Join-Path $dir "$($s.Stem).lock"), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
                } catch {
                    $busy += $dir
                }
            }
            if ($busy.Count) {
                $outcome.Refused = $true
                return "shader cache: a running game holds the pack in $(@($busy | Select-Object -Unique) -join ', '), so $fromFull is left for the next launch"
            }
        }
        $missing = @(Get-MissingCacheItems $fromFull $toFull | Where-Object { $_.From -ne $copiedMark })
        $held = @($scopes | ForEach-Object { Join-Path $_.Dir $_.Stem })
        $unheld = @(Get-PackScopes $fromFull | Where-Object { (Join-Path $_.Dir $_.Stem) -notin $held })
        if ($unheld.Count) {
            $outcome.Refused = $true
            return "shader cache: a game started a pack in $(@($unheld | ForEach-Object { $_.Dir } | Select-Object -Unique) -join ', ') while the launcher was moving it, so $fromFull is left for the next launch"
        }
        try {
            foreach ($m in @($missing | Where-Object { -not $_.Pack })) {
                [void][IO.Directory]::CreateDirectory((Split-Path -Parent $m.To))
                $moved = Publish-CacheItem $m $sameDrive $stagings
                $published += [pscustomobject]@{ From = $m.From; To = $m.To; Moved = $moved }
                if (-not $moved) { $copied = $true }
            }
            foreach ($scope in @($missing | Where-Object { $_.Pack } | Group-Object { Join-Path (Split-Path -Parent $_.To) $_.Stem })) {
                $parent = Split-Path -Parent $scope.Name
                if (Test-HasPack $parent) { continue }
                $items = @(0..3 | ForEach-Object { $rank = $_; $scope.Group | Where-Object { $_.Rank -eq $rank } })
                $staged = @(foreach ($m in $items) { if ($sameDrive) { '' } else { Copy-ToStaging $m.From $parent $stagings } })
                $before = $published.Count
                for ($k = 0; $k -lt $items.Count; $k++) {
                    $m = $items[$k]
                    if (-not $m.Rank -and (Test-HasPack $parent)) {
                        if ($published.Count -gt $before) { throw "a pack appeared in $parent while its legacy shards were published" }
                        break
                    }
                    if ($m.Replace -and (Test-Path -LiteralPath $m.To -PathType Container) -and -not (Test-CompleteGenerationDir $m.To)) {
                        $removing = Join-Path $parent ('.removing-{0}-{1}' -f $PID, [guid]::NewGuid().ToString('N'))
                        Move-CacheItem $m.To $removing
                        Remove-Item -LiteralPath $removing -Recurse -Force -ErrorAction SilentlyContinue
                    }
                    $moved = Publish-CacheItem $m $sameDrive $stagings $staged[$k]
                    $published += [pscustomobject]@{ From = $m.From; To = $m.To; Moved = $moved }
                    if (-not $moved) { $copied = $true }
                }
            }
        } catch {
            foreach ($p in @($published[($published.Count - 1)..0] | Where-Object { $_ })) {
                try {
                    if (-not $p.Moved) { Remove-Item -LiteralPath $p.To -Recurse -Force -ErrorAction Stop }
                    elseif (Test-Path -LiteralPath $p.To -PathType Container) { [IO.Directory]::Move($p.To, $p.From) }
                    else { [IO.File]::Move($p.To, $p.From) }
                } catch { }
            }
            throw
        }
        if (-not $published.Count) { return }
        if (-not $copied) { return "shader cache: moved this install's $(Split-Path -Leaf $fromFull) into $toFull" }
        try { [IO.File]::WriteAllText($copiedMark, $toReal) } catch { }
        "shader cache: copied this install's $(Split-Path -Leaf $fromFull) into $toFull (another drive; the old folder stays until it is deleted)"
    } catch {
        $outcome.Failed = $true
        "shader cache: not moved from $fromFull ($($_.Exception.Message)); its shaders are built again in $toFull"
    } finally {
        foreach ($staging in $stagings.Values) { Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue }
        foreach ($packLock in $packLocks) { $packLock.Dispose() }
        if ($lock) { $lock.Dispose() }
    }
}
function Test-LegacyPackLeft([string]$from, [string]$to) {
    if (-not (Test-Path -LiteralPath $from -PathType Container)) { return $false }
    foreach ($m in @(Get-MissingCacheItems $from $to)) {
        if ($m.Pack) { return $true }
        if (-not (Test-Path -LiteralPath $m.From -PathType Container)) { continue }
        $dirs = @(Get-Item -LiteralPath $m.From -Force) + @(Get-ChildItem -LiteralPath $m.From -Recurse -Force -Directory)
        if (@($dirs | Where-Object { Test-HasPack $_.FullName }).Count) { return $true }
    }
    $false
}
function Select-RunCache([string]$own, [string]$shared, [string]$why) {
    $outcome = @{}
    foreach ($l in @(Move-LegacyCache $own $shared -outcome $outcome)) { Write-Host $l }
    $stopped = ($outcome.Refused -or $outcome.Failed) -and [bool]@(Get-PackScopes $own | Where-Object { Test-HasPack $_.Dir }).Count
    if ($stopped -or (Test-LegacyPackLeft $own $shared)) { return @($own, "this install's own ($(Split-Path -Leaf $own)), since its pack has not moved into $shared yet") }
    @($shared, $why)
}
function Publish-CacheItem($m, [bool]$sameDrive, [hashtable]$stagings, [string]$staged = '') {
    if (-not $staged -and $sameDrive) {
        try { Move-CacheItem $m.From $m.To; return $true } catch { if (Test-Path -LiteralPath $m.To) { throw } }
    }
    if (-not $staged) { $staged = Copy-ToStaging $m.From (Split-Path -Parent $m.To) $stagings }
    Move-CacheItem $staged $m.To
    $false
}
function Copy-ToStaging([string]$item, [string]$parent, [hashtable]$stagings) {
    if (-not $stagings.ContainsKey($parent)) {
        $stagings[$parent] = Join-Path $parent ('.staging-{0}-{1}' -f $PID, [guid]::NewGuid().ToString('N'))
        [void][IO.Directory]::CreateDirectory($stagings[$parent])
    }
    $staged = Join-Path $stagings[$parent] ([guid]::NewGuid().ToString('N'))
    Copy-Item -LiteralPath $item -Destination $staged -Recurse -Force -ErrorAction Stop
    $staged
}
function Test-CompleteGenerationDir([string]$dir) {
    -not (Test-Path -LiteralPath (Join-Path $dir '.compact.incomplete')) -and
        [bool]@(Get-ChildItem -LiteralPath $dir -Filter '*.data' -File -Force -ErrorAction SilentlyContinue).Count
}
function Test-HasPack([string]$dir) {
    (Test-Path -LiteralPath $dir -PathType Container) -and
        [bool]@(Get-ChildItem -LiteralPath $dir -Force | Where-Object { $_.Name -notlike '.removing-*' -and ($_.Name -match '\.(data|index)$' -or ($_.Name -match '-generation-' -and (Test-CompleteGenerationDir $_.FullName))) }).Count
}
function Get-PackScopes([string]$dir, [bool]$withLocks = $false) {
    $stems = [ordered]@{}
    foreach ($i in @(Get-ChildItem -LiteralPath $dir -Force)) {
        if ($i.Name -like '.*') { continue }
        if ($i.Name -match '\.(data|index)$|\.shard-|-generation-' -or ($withLocks -and $i.Name -match '\.lock$')) {
            $stems[($i.Name -replace '(\.data|\.index|\.lock|\.shard-.*|-generation-.*)$', '')] = $true
        } elseif ($i.PSIsContainer -and -not $i.LinkType) {
            Get-PackScopes $i.FullName $withLocks
        }
    }
    foreach ($stem in $stems.Keys) { [pscustomobject]@{ Dir = $dir; Stem = $stem } }
}
function Get-MissingCacheItems([string]$from, [string]$to) {
    $packed = Test-HasPack $to
    foreach ($i in @(Get-ChildItem -LiteralPath $from -Force)) {
        if ($i.Name -like '.staging-*' -or $i.Name -like '.removing-*' -or $i.Name -match '\.lock$') { continue }
        $loose = $i.Name -like '.*'
        $generation = -not $loose -and $i.Name -match '-generation-'
        if ($generation -and -not (Test-CompleteGenerationDir $i.FullName)) { continue }
        $pack = -not $loose -and $i.Name -match '\.(data|index)$|\.shard-|-generation-'
        if ($packed -and $pack) { continue }
        $dest = Join-Path $to $i.Name
        $exists = Test-Path -LiteralPath $dest
        $replace = $generation -and (Test-Path -LiteralPath $dest -PathType Container) -and -not (Test-CompleteGenerationDir $dest)
        $tree = $i.PSIsContainer -and -not $i.LinkType -and -not $generation -and -not $loose
        if ($tree -and ((Test-Path -LiteralPath $dest -PathType Container) -or (-not $exists -and [bool]@(Get-PackScopes $i.FullName $true).Count))) {
            Get-MissingCacheItems $i.FullName $dest
        } elseif (-not $exists -or $replace) {
            $rank = if ($i.Name -match '\.index$') { 3 } elseif ($i.Name -match '\.data$') { 2 } elseif ($generation) { 1 } else { 0 }
            $stem = $i.Name -replace '(\.data|\.index|\.shard-.*|-generation-.*)$', ''
            [pscustomobject]@{ From = $i.FullName; To = $dest; Pack = $pack; Rank = $rank; Stem = $stem; Replace = $replace }
        }
    }
}
function Move-CacheItem([string]$from, [string]$to) {
    if (Test-Path -LiteralPath $from -PathType Container) { [IO.Directory]::Move($from, $to) } else { [IO.File]::Move($from, $to) }
}
function Get-ActiveTrack { 'rc' }
function Set-ActiveTrack([string]$track) { }
function Get-TrackHistory([string]$track) { @() }
function Test-VersionFolder([string]$folder) { $false }
function Copy-PipelineLists([string]$from, [string]$to) { }
function Switch-TrackVersion([string]$track, [string]$folder) { }
function Sync-Hub([string]$root) { @() }
function Get-InstallOptionNames([string]$root) {
    $lps = Join-Path $root 'bin\launch.ps1'
    $names = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    if (Test-Path -LiteralPath $lps) {
        $inSpec = $false
        foreach ($line in [IO.File]::ReadAllLines($lps)) {
            if ($line -match '^\$spec\s*=\s*\[ordered\]@\{') { $inSpec = $true; continue }
            if ($inSpec -and $line -match '^\}') { break }
            if ($inSpec -and $line -match '^\s*([a-z0-9_]+)\s*=\s*@\(') { [void]$names.Add($Matches[1]) }
        }
    }
    $names
}
