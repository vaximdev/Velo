# The setup steps, shared by the launcher's Setup tab (launcher.ps1) and configure.cmd (configure.ps1):
#
#   Set-GameDir        names the game's folder (the one holding MicrosoftGame.config and the title executable) in game-dir.txt
#   Get-Streamline     NVIDIA's Streamline SDK into bin\streamline (DLSS frame generation through Streamline).
#                      Release packages ship it; this downloads it from NVIDIA's GitHub releases (signature
#                      checked) where it is missing (a package made without the runtime DLLs)
#   Set-ShaderHeap     NVIDIA's shader heap for velo.exe (velo.exe nv-profile; one administrator prompt):
#                      512 MiB by default, which fills once the ray tracing and compute pipelines load and ends
#                      in Device Removed (0x887A0005)
#   Set-GpuPreference  Windows' graphics preference for bin\velo.exe: the high-performance GPU (a PC with an
#                      integrated GPU beside the card)
#   Get-SetupStatus    what is set and what is not, for the launcher
#
# Each writes what it did with Write-Host and returns $true when it did it. -Yes runs a step without asking.
# Dot-source it: . "$PSScriptRoot\setup.ps1"

# The install these steps work on: the launcher's $Root and $Bin when it set them (the shared launcher runs
# from its own copy of the scripts), else the install this file is in.
$SetupBin = if ($Bin) { $Bin } else { $PSScriptRoot }
$SetupRoot = if ($Root) { $Root } else { Split-Path -Parent $PSScriptRoot }

$StreamlineVersion = '2.14.16'
$StreamlineUrl = "https://github.com/NVIDIA-RTX/Streamline/releases/download/v$StreamlineVersion/streamline-sdk-v$StreamlineVersion.zip"
# The files velo loads (crates/velo-gpu/src/streamline.rs): the interposer and its plugins, and DLSS-G's model.
$StreamlineFiles = @('sl.interposer.dll', 'sl.common.dll', 'sl.dlss_g.dll', 'sl.reflex.dll', 'sl.pcl.dll', 'nvngx_dlssg.dll')

# A path under a folder, without Join-Path: Windows PowerShell's Join-Path stops with "Cannot find drive" when the
# folder is on a drive this PC does not have (a Steam library on a removed disk, a game-dir.txt from another PC),
# which ended the setup. $null for a path Windows cannot take.
function Join-AnyPath([string]$Dir, [string]$Rel) {
    if (-not $Dir) { return $null }
    try { return [IO.Path]::Combine($Dir, $Rel) } catch { return $null }
}

function Get-EnvIniValue([string]$Path, [string]$Name) {
    if (-not $Path -or -not (Test-Path -LiteralPath $Path)) { return '' }
    $val = ''
    foreach ($line in [IO.File]::ReadAllLines($Path)) {
        $t = ($line -split '#', 2)[0].Trim()
        if ($t -match '^\s*([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*?)\s*$') {
            if ($Matches[1] -ieq $Name) { $val = $Matches[2].Trim() }
        }
    }
    return $val
}

# Follow the native MFG loader's search order. An explicit DLL replaces the search.
function Find-MfgUnlockerDll([string]$BinPath, [string]$ExplicitDll = '') {
    if ($ExplicitDll) {
        if (Test-Path -LiteralPath $ExplicitDll -PathType Leaf) { return $ExplicitDll }
        return
    }
    $dirs = @((Join-Path $BinPath 'mfg'), (Join-Path (Split-Path -Parent $BinPath) 'mfg'))
    if ($env:LOCALAPPDATA) {
        foreach ($app in 'velo') {
            $base = Join-Path $env:LOCALAPPDATA $app
            $dirs += (Join-Path $base 'mfg'), (Join-Path $base 'mfg-unlocker')
        }
    }
    foreach ($dir in $dirs) {
        foreach ($name in 'winmm.dll', 'MFGUnlocker.dll') {
            $dll = Join-Path $dir $name
            if (Test-Path -LiteralPath $dll -PathType Leaf) { return $dll }
        }
    }
    $beside = Join-Path $BinPath 'winmm.dll'
    if (Test-Path -LiteralPath $beside -PathType Leaf) { $beside }
}
function Test-MfgUnlockerDll([string]$BinPath) {
    [bool](Find-MfgUnlockerDll $BinPath)
}

# Only the selected candidate can compete with the exe-side proxy, which another DLL can pull in early.
function Get-MfgUnlockerConflict([string]$BinPath, [string]$SelectedDll) {
    if (-not $SelectedDll) { return }
    $beside = Join-Path $BinPath 'winmm.dll'
    $proxy = Get-Item -LiteralPath $beside -ErrorAction SilentlyContinue
    if (-not $proxy -or $proxy.PSIsContainer) { return }
    $selected = Get-Item -LiteralPath $SelectedDll -ErrorAction SilentlyContinue
    if ($selected -and -not $selected.PSIsContainer -and $selected.FullName -ine $proxy.FullName) {
        "MFG Unlocker: $SelectedDll and $beside are both installed. Keep one proxy path to avoid loading two DLLs."
    }
}
function Find-TitleExe([string]$Dir) {
    if (-not $Dir) { return $null }
    $Dir = $Dir.Trim().Trim('"')
    $manifest = Join-AnyPath $Dir 'MicrosoftGame.config'
    if ($manifest -and (Test-Path -LiteralPath $manifest -PathType Leaf -ErrorAction SilentlyContinue)) {
        try {
            $xml = [xml](Get-Content -LiteralPath $manifest -Raw)
            $exes = @($xml.SelectNodes('//Executable') | ForEach-Object { $_.GetAttribute('Name') } | Where-Object { $_ })
            foreach ($name in $exes) {
                $p = Join-AnyPath $Dir $name
                if ($p -and (Test-Path -LiteralPath $p -PathType Leaf -ErrorAction SilentlyContinue)) { return $p }
            }
        } catch { }
    }
    $first = Get-ChildItem -LiteralPath $Dir -Filter '*.exe' -File -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($first) { return $first.FullName }
    return $null
}

function Get-TitleId([string]$RootDir = $SetupRoot, [string]$GameDir = '') {
    if (-not $GameDir) { $GameDir = Get-GameDir }
    if ($GameDir) {
        $manifest = Join-AnyPath $GameDir 'MicrosoftGame.config'
        if ($manifest -and (Test-Path -LiteralPath $manifest -PathType Leaf -ErrorAction SilentlyContinue)) {
            try {
                $xml = [xml](Get-Content -LiteralPath $manifest -Raw)
                $tid = $xml.SelectSingleNode('//TitleId')
                if ($tid -and $tid.InnerText.Trim() -match '^[0-9A-Fa-f]{8}$') { return $tid.InnerText.Trim().ToUpperInvariant() }
            } catch { }
        }
    }
    if ($RootDir) {
        $dataDir = Join-AnyPath $RootDir 'data'
        if ($dataDir -and (Test-Path -LiteralPath $dataDir -PathType Container -ErrorAction SilentlyContinue)) {
            $d = Get-ChildItem -LiteralPath $dataDir -Directory -ErrorAction SilentlyContinue | Where-Object { $_.Name -match '^[0-9A-Fa-f]{8}$' } | Select-Object -First 1
            if ($d) { return $d.Name.ToUpperInvariant() }
        }
    }
    return '00000000'
}

function Test-GameDir([string]$Dir) {
    if (-not $Dir) { return $false }
    $Dir = $Dir.Trim().Trim('"')
    $manifest = Join-AnyPath $Dir 'MicrosoftGame.config'
    if ($manifest -and (Test-Path -LiteralPath $manifest -PathType Leaf -ErrorAction SilentlyContinue)) {
        return [bool](Find-TitleExe $Dir)
    }
    return $false
}

function Get-GameDir {
    $file = Join-Path $SetupRoot 'game-dir.txt'
    if (-not (Test-Path -LiteralPath $file)) { return $null }
    $d = (Get-Content -LiteralPath $file -TotalCount 1)
    if (-not $d) { return $null }
    $d = $d.Trim().Trim('"')
    # A folder on a drive this PC does not have (removed, or game-dir.txt copied from another PC) counts as none,
    # so the launcher asks for the folder again instead of stopping on "Cannot find drive".
    $root = try { [IO.Path]::GetPathRoot($d) } catch { '' }
    if (-not $root -or -not (Test-Path -LiteralPath $root -ErrorAction SilentlyContinue)) { return $null }
    return $d
}

# The game's folders found on this PC (each holds MicrosoftGame.config and the title executable), the likeliest first: the one
# game-dir.txt names, the other installs' (tracks), the folder this install sits in or above, Steam's
# libraries, and the usual places on every fixed drive. Used by the launcher's game folder (Setup tab,
# wizard) and by the question of where to install velo (tracks.ps1), so both find the same game.
function Find-GameDirs {
    $tries = [System.Collections.Generic.List[string]]::new()
    $add = { param($d) if ($d) { $tries.Add(([string]$d).Trim().Trim('"')) } }
    & $add (Get-GameDir)
    if (Get-Command Get-Tracks -ErrorAction SilentlyContinue) {
        $t = Get-Tracks
        foreach ($r in @($t.rc, $t.experimental)) {
            $f = if ($r) { Join-AnyPath $r 'game-dir.txt' } else { '' }
            if ($f -and (Test-Path -LiteralPath $f -ErrorAction SilentlyContinue)) { & $add ([string](Get-Content -LiteralPath $f -TotalCount 1)) }
        }
    }
    # An install inside or beside a title folder.
    $up = $SetupRoot
    for ($i = 0; $i -lt 3 -and $up; $i++) { $up = Split-Path -Parent $up; if ($up) { & $add $up; & $add (Join-AnyPath $up 'game') } }
    # Scan standard XboxGames Content folders on fixed drives if present.
    foreach ($drive in [IO.DriveInfo]::GetDrives() | Where-Object { $_.DriveType -eq 'Fixed' -and $_.IsReady }) {
        $xbox = Join-AnyPath $drive.RootDirectory.FullName 'XboxGames'
        if ($xbox -and (Test-Path -LiteralPath $xbox -PathType Container -ErrorAction SilentlyContinue)) {
            foreach ($d in Get-ChildItem -LiteralPath $xbox -Directory -ErrorAction SilentlyContinue) {
                & $add (Join-AnyPath $d.FullName 'Content')
            }
        }
    }
    $seen = @{}
    foreach ($d in $tries) {
        if (-not $d -or -not (Test-GameDir $d)) { continue }
        $full = try { [IO.Path]::GetFullPath($d).TrimEnd('\') } catch { $d }
        if ($seen.ContainsKey($full.ToLowerInvariant())) { continue }
        $seen[$full.ToLowerInvariant()] = $true
        $full
    }
}

# The likeliest game folder on this PC ('' if none: Find-GameDirs).
function Find-GameDir { $f = @(Find-GameDirs); if ($f.Count) { $f[0] } else { '' } }

function Set-GameDir([string]$Dir) {
    $Dir = $Dir.Trim().Trim('"')
    if (-not (Test-GameDir $Dir)) {
        Write-Host "Title folder: no MicrosoftGame.config / title executable in $Dir"
        return $false
    }
    $Dir = (Resolve-Path -LiteralPath $Dir).Path
    $Dir | Set-Content -Encoding utf8 (Join-Path $SetupRoot 'game-dir.txt')
    Write-Host "Game folder: $Dir"
    return $true
}

function Test-Streamline([string]$BinPath = $SetupBin, [string]$RuntimeDir = '', [string]$DlssDir = '') {
    $dirs = if ($RuntimeDir) { @($RuntimeDir) } else { (Join-Path $BinPath 'streamline'), (Join-Path $BinPath 'dlss'), $DlssDir }
    foreach ($dir in $dirs) {
        if (-not $dir) { continue }
        if (-not (Test-Path -LiteralPath (Join-Path $dir 'sl.interposer.dll') -PathType Leaf)) { continue }
        foreach ($file in 'sl.common.dll', 'sl.dlss_g.dll', 'sl.reflex.dll', 'sl.pcl.dll') {
            if (-not (Test-Path -LiteralPath (Join-Path $dir $file) -PathType Leaf)) { return $false }
        }
        return $true
    }
    return $false
}

function Get-Streamline([switch]$Yes) {
    $dest = Join-Path $SetupBin 'streamline'
    if (Test-Streamline) {
        Write-Host "Streamline: already in $dest"
        return $true
    }
    if (-not $Yes) {
        Write-Host ''
        Write-Host "Optional: NVIDIA Streamline SDK $StreamlineVersion for DLSS frame generation through Streamline"
        Write-Host "  (NVIDIA cards only; downloaded from $StreamlineUrl, roughly 100-300 MB)."
        $answer = Read-Host 'Download it now? [y/N]'
        if ($answer -notmatch '^(y|yes)$') {
            Write-Host 'Streamline: skipped (DLSS frame generation goes through NGX).'
            return $false
        }
    }
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    # (Windows PowerShell's progress bar slows a large download many times over.)
    $ProgressPreference = 'SilentlyContinue'
    $work = Join-Path ([IO.Path]::GetTempPath()) ("velo-streamline-" + [guid]::NewGuid())
    New-Item -ItemType Directory -Path $work | Out-Null
    try {
        $zip = Join-Path $work 'streamline.zip'
        $url = $StreamlineUrl
        try {
            Write-Host "Streamline: downloading $url ..."
            Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $zip -TimeoutSec 1800
        } catch {
            # The asset's name may differ: ask GitHub for the release's assets.
            Write-Host "Streamline: not found under that name ($($_.Exception.Message)); asking GitHub for the release's files"
            $release = Invoke-RestMethod -UseBasicParsing -Uri "https://api.github.com/repos/NVIDIA-RTX/Streamline/releases/tags/v$StreamlineVersion" -Headers @{ 'User-Agent' = 'velo-setup' }
            $asset = $release.assets | Where-Object { $_.name -like '*.zip' -and $_.name -notlike '*source*' } | Select-Object -First 1
            if (-not $asset) { throw "no zip among the release's files" }
            $url = $asset.browser_download_url
            Write-Host "Streamline: downloading $url ..."
            Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $zip -TimeoutSec 1800
        }
        Write-Host 'Streamline: unpacking ...'
        Expand-Archive -LiteralPath $zip -DestinationPath (Join-Path $work 'sdk') -Force
        # The release (production) DLLs: bin\x64, not the development or debug ones.
        $interposer = Get-ChildItem -LiteralPath (Join-Path $work 'sdk') -Recurse -Filter 'sl.interposer.dll' |
            Where-Object { $_.FullName -notmatch '\\(development|debug)\\' -and $_.Directory.Name -eq 'x64' } |
            Select-Object -First 1
        if (-not $interposer) { throw 'no release sl.interposer.dll (bin\x64) in the download' }
        $from = $interposer.Directory.FullName
        New-Item -ItemType Directory -Path $dest -Force | Out-Null
        $missing = @()
        foreach ($f in $StreamlineFiles) {
            $src = Join-Path $from $f
            if (Test-Path -LiteralPath $src) {
                Copy-Item -LiteralPath $src $dest -Force
            } elseif ($f -eq 'nvngx_dlssg.dll' -and (Test-Path -LiteralPath (Join-Path $SetupBin "dlss\$f"))) {
                Copy-Item -LiteralPath (Join-Path $SetupBin "dlss\$f") $dest -Force
            } else {
                $missing += $f
            }
        }
        # velo checks the interposer's signature before it loads it; check it here too.
        $sig = Get-AuthenticodeSignature -LiteralPath (Join-Path $dest 'sl.interposer.dll')
        if ($sig.Status -ne 'Valid') {
            Remove-Item -Recurse -Force -LiteralPath $dest
            throw "sl.interposer.dll is not validly signed ($($sig.Status)); nothing kept"
        }
        if ($missing.Count -gt 0) {
            Write-Host "Streamline: in $dest, but missing: $($missing -join ', ')"
        } else {
            Write-Host "Streamline ${StreamlineVersion}: in $dest (signed by $($sig.SignerCertificate.Subject))"
        }
        return $true
    } catch {
        Write-Host "Streamline: not set up: $($_.Exception.Message)"
        Write-Host "  You can download streamline-sdk-v$StreamlineVersion.zip yourself from https://github.com/NVIDIA-RTX/Streamline/releases"
        Write-Host "  and copy bin\x64\ $($StreamlineFiles -join ', ') into $dest"
        return $false
    } finally {
        Remove-Item -Recurse -Force -LiteralPath $work -ErrorAction SilentlyContinue
    }
}

# Read memory in the background. A slow or unavailable Windows provider must never hold up Play.
function Start-MemoryRead {
    try {
        $reader = [PowerShell]::Create()
        [void]$reader.AddScript({
            try {
                Get-CimInstance Win32_PhysicalMemory -Property ConfiguredClockSpeed,Speed,SMBIOSMemoryType,FormFactor -OperationTimeoutSec 2 -ErrorAction Stop
            } catch { }
        })
        @{ Reader = $reader; Pending = $reader.BeginInvoke() }
    } catch { if ($reader) { $reader.Dispose() } }
}

function Receive-MemoryRead($Read, [int]$WaitMs = 0) {
    if (-not $Read) { return }
    try {
        if ($Read.Pending.AsyncWaitHandle.WaitOne($WaitMs)) { $Read.Reader.EndInvoke($Read.Pending) }
        else { [void]$Read.Reader.BeginStop($null, $null) }
    } catch { }
    finally { if ($Read.Pending.IsCompleted) { $Read.Reader.Dispose() } }
}

# Windows reports the configured rate, not whether the BIOS has a profile selected.
function Get-SystemStatus($Adapters, $Modules, [string]$Checks) {
    $warnings = @()
    $speeds = @()
    $slow = @()
    foreach ($m in $Modules) {
        try {
            $rate = [int]$m.ConfiguredClockSpeed
            if ($rate -le 0 -or $rate -eq 65535) { continue }
            $speeds += $rate
            if ($Checks -eq 'off' -or $m.FormFactor -notin 8,12 -or $m.SMBIOSMemoryType -in 27,28,29,30,35) { continue }
            $unknown = $m.SMBIOSMemoryType -in $null,0,1,2
            $ddr5 = $m.SMBIOSMemoryType -eq 34 -or ($unknown -and $rate -ge 3600 -and $rate -le 4800)
            $ddr4 = $m.SMBIOSMemoryType -eq 26 -or ($unknown -and $rate -ge 1866 -and $rate -le 2400)
            $baseline = $m.FormFactor -eq 8 -and (($ddr5 -and $rate -le 4800) -or ($ddr4 -and $rate -le 2400))
            if ($baseline -or ([int]$m.Speed -gt $rate -and $m.Speed -ne 65535)) { $slow += $rate }
        } catch { }
    }
    if ($Checks -ne 'off') {
        foreach ($adapter in $Adapters) {
            $name = $adapter.Name
            if ($name -notmatch 'NVIDIA|Radeon.*\b(RX|Pro)\b|Intel.*\b(Arc.*\b(Pro\s+)?[AB]\d{2,3}M?|Iris.*\bXe MAX)\b') { continue }
            $version = [string]$adapter.DriverVersion
            $old = $false
            if ($name -match 'NVIDIA') {
                # WDDM 32.0.16.2147 -> 621.47 (the last five digits).
                if ($version -match '^\d+\.\d+\.(\d{1,2})\.(\d{1,4})$') {
                    $v = ([int]$Matches[1] % 10) * 10000 + [int]$Matches[2]
                    $version = ($v / 100).ToString('F2', [Globalization.CultureInfo]::InvariantCulture)
                }
                $old = $version -match '^(\d{3})\.(\d{2})$' -and (([int]$Matches[1] * 100 + [int]$Matches[2]) -lt 62101)
            }
            $stale = $false
            if ($adapter.DriverDate) {
                try {
                    $date = $adapter.DriverDate
                    if ($date -is [string] -and $date -match '^(\d{8})\d{6}\.') {
                        $date = [datetime]::ParseExact($Matches[1], 'yyyyMMdd', [Globalization.CultureInfo]::InvariantCulture)
                    }
                    $stale = ([datetime]$date).Date -lt [datetime]::Today.AddDays(-180)
                } catch { }
            }
            if ($old -or $stale) {
                $why = if ($old) { 'below 621.01' } else { 'over 180 days old' }
                $warnings += "Update the $name driver ($version is $why)."
            }
        }
    }
    if ($slow.Count) {
        $lowest = ($slow | Measure-Object -Minimum).Minimum
        $warnings += "RAM runs at $lowest MT/s. If supported, enabling XMP/EXPO/DOCP in BIOS may improve CPU-limited FPS."
    }
    $speed = if ($speeds.Count) { ($speeds | Sort-Object -Unique) -join '/' }
    [pscustomobject]@{ Speed = $speed; Warnings = $warnings }
}

# --- The graphics cards ---
function Get-Gpus {
    @(Get-CimInstance Win32_VideoController | Where-Object { $_.Name -notmatch 'Basic|Virtual|Remote' })
}

function Test-Nvidia { [bool](@(Get-Gpus | Where-Object { $_.Name -match 'NVIDIA' }).Count) }

function Get-NvidiaVramGB {
    # The adapters' qwMemorySize in their driver keys (Win32_VideoController's AdapterRAM stops at 4 GB).
    $class = 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}'
    $most = 0
    foreach ($k in (Get-ChildItem $class -ErrorAction SilentlyContinue)) {
        $p = Get-ItemProperty $k.PSPath -ErrorAction SilentlyContinue
        if ($p -and $p.DriverDesc -match 'NVIDIA' -and $p.'HardwareInformation.qwMemorySize') {
            $gb = [double]$p.'HardwareInformation.qwMemorySize' / 1GB
            if ($gb -gt $most) { $most = $gb }
        }
    }
    $most
}

$script:cachedCpuVariantByBin = @{}

function Parse-CpuVariantOutput([string]$Output, [int]$ExitCode = 0) {
    if ($ExitCode -ne 0 -or -not $Output) { return 'x86-64-v3' }
    foreach ($line in ($Output -split '\r?\n')) {
        $t = $line.Trim().ToLowerInvariant()
        if ($t -in @('znver5', 'alderlake', 'x86-64-v3')) { return $t }
    }
    return 'x86-64-v3'
}

function Get-HostCpuVariant([string]$BinDir = $SetupBin) {
    $isLinuxHost = [bool](Get-Variable IsLinux -ValueOnly -ErrorAction SilentlyContinue)
    if ($isLinuxHost -or -not $BinDir) { return 'x86-64-v3' }
    $cacheKey = $BinDir.ToLowerInvariant()
    if ($script:cachedCpuVariantByBin.ContainsKey($cacheKey)) {
        return $script:cachedCpuVariantByBin[$cacheKey]
    }
    $v3Exe = Join-Path $BinDir 'velo.exe'
    $variant = 'x86-64-v3'
    if (Test-Path -LiteralPath $v3Exe -PathType Leaf) {
        $was = $ErrorActionPreference
        $prevNoMsgBox = $env:VELO_NO_MESSAGEBOX
        $ErrorActionPreference = 'Continue'
        try {
            $env:VELO_NO_MESSAGEBOX = '1'
            $raw = (& $v3Exe 'cpu-variant' 2>$null | ForEach-Object { "$_" }) -join "`n"
            $code = if ($null -ne $LASTEXITCODE) { [int]$LASTEXITCODE } else { 1 }
            $variant = Parse-CpuVariantOutput $raw $code
        } catch {
            $variant = 'x86-64-v3'
        } finally {
            if ($null -eq $prevNoMsgBox) { Remove-Item Env:VELO_NO_MESSAGEBOX -ErrorAction SilentlyContinue } else { $env:VELO_NO_MESSAGEBOX = $prevNoMsgBox }
            $ErrorActionPreference = $was
        }
    }
    $script:cachedCpuVariantByBin[$cacheKey] = $variant
    return $variant
}

function Get-ActiveVeloExe(
    [string]$BinDir = $SetupBin,
    [string]$RootDir = $SetupRoot,
    [string]$CpuVariantOverride = '',
    $IsZen5Override = $null,
    $IsAlderLakeOverride = $null,
    [string]$DetectedVariantOverride = ''
) {
    $v3 = Join-Path $BinDir 'velo.exe'
    $z5 = Join-Path $BinDir 'velo-znver5.exe'
    $adl = Join-Path $BinDir 'velo-alderlake.exe'
    $cpuVariant = if ($CpuVariantOverride) { $CpuVariantOverride.Trim().ToLowerInvariant() } elseif ($env:VELO_CPU_VARIANT) { $env:VELO_CPU_VARIANT.Trim().ToLowerInvariant() } else { '' }
    if (-not $CpuVariantOverride -and $RootDir) {
        $envIniPath = Join-Path $RootDir 'env.ini'
        if (Test-Path -LiteralPath $envIniPath) {
            try {
                foreach ($line in [IO.File]::ReadAllLines($envIniPath)) {
                    $t = ($line -split '#', 2)[0].Trim()
                    if ($t -cmatch '^VELO_CPU_VARIANT\s*=\s*(.*)$') {
                        $cpuVariant = $Matches[1].Trim().ToLowerInvariant()
                    }
                }
            } catch { }
        }
    }
    $hasZ5 = [bool](Test-Path -LiteralPath $z5)
    $hasAdl = [bool](Test-Path -LiteralPath $adl)
    if ($cpuVariant -eq 'x86-64-v3') { return $v3 }
    if ($cpuVariant -eq 'znver5') { if ($hasZ5) { return $z5 } else { return $v3 } }
    if ($cpuVariant -eq 'alderlake') { if ($hasAdl) { return $adl } else { return $v3 } }
    if (-not $hasZ5 -and -not $hasAdl) { return $v3 }
    if ($null -ne $IsZen5Override -or $null -ne $IsAlderLakeOverride) {
        if ($hasZ5 -and [bool]$IsZen5Override) { return $z5 }
        if ($hasAdl -and [bool]$IsAlderLakeOverride) { return $adl }
        return $v3
    }
    $detected = if ($DetectedVariantOverride) { Parse-CpuVariantOutput $DetectedVariantOverride 0 } else { Get-HostCpuVariant $BinDir }
    if ($hasZ5 -and $detected -eq 'znver5') { return $z5 }
    if ($hasAdl -and $detected -eq 'alderlake') { return $adl }
    return $v3
}

function Get-ShaderHeapQueryArgs([string]$ExePath = '') {
    $leaf = if ($ExePath) { Split-Path -Leaf $ExePath } else { 'velo.exe' }
    if ($leaf -ne 'velo.exe') { return , [string[]]@('nv-profile', '--exe', $leaf) }
    return , [string[]]@('nv-profile')
}

function Parse-ShaderHeapMb([string]$Output, [string]$ExePath = '') {
    if (-not $Output) { return 0 }
    $leaf = if ($ExePath) { Split-Path -Leaf $ExePath } else { 'velo.exe' }
    if ($Output -match "(?im)^$([regex]::Escape($leaf)):.*shader heap (\d+) MiB") { [int]$Matches[1] } else { 0 }
}

function Get-ShaderHeapMb([string]$ExePath = '') {
    # velo.exe nv-profile without arguments says the heap of each name: "... shader heap 2048 MiB (0x...)".
    $velo = Join-Path $SetupBin 'velo.exe'
    if (-not (Test-Path -LiteralPath $velo)) { return 0 }
    [string[]]$nvArgs = Get-ShaderHeapQueryArgs $ExePath
    $was = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    $out = (& $velo @nvArgs 2>&1 | ForEach-Object { "$_" }) -join "`n"
    $ErrorActionPreference = $was
    return (Parse-ShaderHeapMb $out $ExePath)
}

function Get-WantedShaderHeapMb {
    return 2048
}

function Format-ShaderHeapManualCommand([string]$ExePath = '', [int]$Mb = 2048) {
    $resolvedExe = if ($ExePath) { $ExePath } else { Join-Path $SetupBin 'velo.exe' }
    $binDir = ''
    $leaf = ''
    if ($resolvedExe -match '^(.*)[\\/]([^\\/]+)$') {
        $binDir = $Matches[1]
        $leaf = $Matches[2]
    } else {
        $binDir = $SetupBin
        $leaf = if ($resolvedExe) { $resolvedExe } else { 'velo.exe' }
    }
    if (-not $binDir) { $binDir = $SetupBin }
    if (-not $leaf) { $leaf = 'velo.exe' }
    $quotedDir = if ($binDir -match '["`$]') {
        "'" + $binDir.Replace("'", "''") + "'"
    } else {
        "`"$binDir`""
    }
    $exeCall = if ($leaf -match '^[A-Za-z0-9._-]+$') {
        ".\$leaf"
    } else {
        "& '.\" + $leaf.Replace("'", "''") + "'"
    }
    return "Set-Location -LiteralPath $quotedDir; $exeCall nv-profile --mb $Mb"
}

function Test-ShaderHeapPromptBypass {
    foreach ($name in @('VELO_SKIP_NV_PROFILE_PROMPT', 'VELO_ALLOW_LOW_NV_HEAP', 'CI')) {
        $v = [Environment]::GetEnvironmentVariable($name)
        if ($v -and $v.Trim() -match '^(1|true|yes|on)$') { return $true }
    }
    foreach ($entry in [Environment]::GetEnvironmentVariables().GetEnumerator()) {
        $k = [string]$entry.Key
        $v = [string]$entry.Value
        if (-not $v -or -not $v.Trim()) { continue }
        if ($k -imatch '^VELO_BENCH_' -or $k -ieq 'VELO_INPUT_SCRIPT') { return $true }
    }
    return $false
}

function Format-ShaderHeapWarningBanner([string]$ExePath = '', [int]$HaveMb = 0, [int]$WantMb = 2048) {
    $leaf = if ($ExePath -match '([^\\/]+)$') { $Matches[1] } else { 'velo.exe' }
    $cur = if ($HaveMb -gt 0) { "$HaveMb MiB" } else { '512 MiB (NVIDIA driver default)' }
    $cmd = Format-ShaderHeapManualCommand -ExePath $ExePath -Mb $WantMb
    $lines = @(
        '================================================================================',
        '!!! REQUIRED NVIDIA SETUP MISSING -- BUILD WILL NOT WORK PROPERLY WITHOUT THIS !!!',
        "NVIDIA Shader Heap is NOT set to $WantMb MiB for $leaf (currently $cur).",
        "THIS BUILD WILL BE UNSTABLE (crashes, 0x887A0005 Device Lost, broken rendering,",
        "or pipeline failures) WITHOUT ``nv-profile --mb $WantMb``.",
        '',
        'Fix once in an Administrator PowerShell (copy-paste this exact command):',
        "  $cmd",
        '================================================================================'
    )
    return ($lines -join "`r`n")
}

function Format-ShaderHeapWarningDialogText([string]$ExePath = '', [int]$HaveMb = 0, [int]$WantMb = 2048) {
    $leaf = if ($ExePath -match '([^\\/]+)$') { $Matches[1] } else { 'velo.exe' }
    $cur = if ($HaveMb -gt 0) { "$HaveMb MiB" } else { '512 MiB (NVIDIA driver default)' }
    $cmd = Format-ShaderHeapManualCommand -ExePath $ExePath -Mb $WantMb
    $lines = @(
        'REQUIRED NVIDIA SETUP MISSING:',
        "NVIDIA Shader Heap is NOT set to $WantMb MiB for $leaf (currently $cur).",
        '',
        'THIS BUILD WILL NOT WORK PROPERLY WITHOUT IT -- expect crashes (0x887A0005 Device Lost), broken rendering, or pipeline failures.',
        '',
        'Choose how to proceed:',
        '',
        "- YES (Recommended): Apply $WantMb MiB NVIDIA Shader Heap now (1 Windows Admin prompt).",
        "- NO: Continue Anyway (Acknowledge Risk) -- launch knowing this build will be unstable (crashes / broken rendering / pipeline failures) without nv-profile --mb $WantMb.",
        '- CANCEL: Stop launch so you can run it manually from an Administrator PowerShell:',
        '',
        $cmd
    )
    return ($lines -join "`r`n")
}

function Show-ShaderHeapWarningPrompt([string]$ExePath = '', [int]$HaveMb = 0, [int]$WantMb = 2048) {
    $text = Format-ShaderHeapWarningDialogText -ExePath $ExePath -HaveMb $HaveMb -WantMb $WantMb
    $title = "REQUIRED NVIDIA SETUP MISSING -- $WantMb MiB Shader Heap"
    $isWin = [Environment]::OSVersion.Platform -eq [PlatformID]::Win32NT
    if ($isWin -and [Environment]::UserInteractive) {
        try {
            Add-Type -AssemblyName System.Windows.Forms -ErrorAction Stop
            $res = [System.Windows.Forms.MessageBox]::Show($text, $title, 'YesNoCancel', 'Warning', 'Button1')
            if ($res -eq 'Yes') { return 'Retry' }
            if ($res -eq 'No') { return 'ContinueAnyway' }
            return 'Cancel'
        } catch { }
    }
    try {
        $answer = Read-Host 'Press [R] to Apply 2048 MiB (Admin, Recommended), [I] to Ignore & Continue Anyway (UNSTABLE), or [C] to Cancel [R/i/c]'
        if ($null -eq $answer) { return 'Cancel' }
        $t = $answer.Trim().ToLowerInvariant()
        if ($t -in @('r', 'retry', 'y', 'yes')) { return 'Retry' }
        if ($t -in @('i', 'ignore', 'continue', 'n', 'no')) { return 'ContinueAnyway' }
    } catch { }
    return 'Cancel'
}

function Invoke-ShaderHeapMissingGuard(
    [string]$ExePath = '',
    [int]$HaveMb = 0,
    [int]$WantMb = 2048,
    [scriptblock]$RetryAction = $null,
    [scriptblock]$PromptAction = $null
) {
    $leaf = if ($ExePath -match '([^\\/]+)$') { $Matches[1] } else { 'velo.exe' }
    $cmd = Format-ShaderHeapManualCommand -ExePath $ExePath -Mb $WantMb
    Write-Host (Format-ShaderHeapWarningBanner -ExePath $ExePath -HaveMb $HaveMb -WantMb $WantMb)
    if (Test-ShaderHeapPromptBypass) {
        Write-Host "WARNING: NVIDIA shader heap prompt bypassed for $leaf (automated or explicit env bypass active)."
        return 'Bypassed'
    }
    while ($true) {
        $choice = if ($PromptAction) {
            & $PromptAction $ExePath $HaveMb $WantMb
        } else {
            Show-ShaderHeapWarningPrompt -ExePath $ExePath -HaveMb $HaveMb -WantMb $WantMb
        }
        if ($choice -eq 'Retry') {
            $ok = if ($RetryAction) {
                [bool](& $RetryAction)
            } else {
                [bool](Set-ShaderHeap -Yes -ExePath $ExePath)
            }
            if ($ok) {
                Write-Host "NVIDIA shader heap: verified $WantMb MiB for $leaf."
                return 'Applied'
            }
            Write-Host (Format-ShaderHeapWarningBanner -ExePath $ExePath -HaveMb $HaveMb -WantMb $WantMb)
            continue
        }
        if ($choice -eq 'ContinueAnyway') {
            Write-Host "WARNING: User acknowledged risk and chose to continue WITHOUT $WantMb MiB NVIDIA Shader Heap for $leaf. Expect crashes, broken rendering, or pipeline failures until applied: $cmd"
            return 'ContinueAnyway'
        }
        Write-Host "Launch cancelled: $WantMb MiB NVIDIA Shader Heap is required for $leaf. Run this in an Administrator PowerShell, then relaunch:"
        Write-Host "  $cmd"
        return 'Cancel'
    }
}

function Set-ShaderHeap([switch]$Yes, [string]$ExePath = '') {
    if (-not (Test-Nvidia)) { Write-Host 'Shader heap: no NVIDIA card here, nothing to set.'; return $false }
    $mb = Get-WantedShaderHeapMb
    $have = Get-ShaderHeapMb -ExePath $ExePath
    $leaf = if ($ExePath) { Split-Path -Leaf $ExePath } else { 'velo.exe' }
    if ($have -ge $mb) { Write-Host "Shader heap: already $have MiB for $leaf"; return $true }
    $hasBanner = [bool](Get-Command Format-ShaderHeapWarningBanner -ErrorAction SilentlyContinue)
    $fallbackCmd = "Set-Location -LiteralPath `"$SetupBin`"; .\$leaf nv-profile --mb $mb"
    if (-not $Yes) {
        if ($hasBanner) {
            Write-Host (Format-ShaderHeapWarningBanner -ExePath $ExePath -HaveMb $have -WantMb $mb)
        } else {
            Write-Host "REQUIRED NVIDIA SETUP MISSING: Shader heap is below $mb MiB for $leaf. Manual command: $fallbackCmd"
        }
        $answer = Read-Host "REQUIRED: Set NVIDIA shader heap to $mb MiB for $leaf? Windows asks for administrator rights once [Y/n]"
        if ($answer -match '^(n|no)$') {
            Write-Host "WARNING: Shader heap left below $mb MiB for $leaf -- this build will be unstable (crashes / broken rendering / pipeline failures)."
            return $false
        }
    }
    $velo = Join-Path $SetupBin 'velo.exe'
    [string[]]$nvArgs = @('nv-profile', '--mb', "$mb")
    if ($leaf -ne 'velo.exe') { $nvArgs += @('--exe', $leaf) }
    try {
        # Not -WindowStyle Hidden: an elevated process started hidden is what antivirus heuristics look for (Kaspersky
        # took RC9's launcher.ps1 for a trojan); its console shows for a moment instead.
        $p = Start-Process -FilePath $velo -ArgumentList $nvArgs -Verb RunAs -Wait -PassThru
        $now = Get-ShaderHeapMb -ExePath $ExePath
        if ($now -ge $mb) {
            Write-Host "Shader heap: $now MiB for $leaf (an NVIDIA profile; it stays until the profile is deleted)"
            return $true
        }
        Write-Host "Shader heap: NOT SET (exit $($p.ExitCode))."
        if ($hasBanner) {
            Write-Host (Format-ShaderHeapWarningBanner -ExePath $ExePath -HaveMb $now -WantMb $mb)
        } else {
            Write-Host "From an administrator PowerShell: $fallbackCmd"
        }
    } catch {
        Write-Host "Shader heap: NOT SET ($($_.Exception.Message))."
        if ($hasBanner) {
            Write-Host (Format-ShaderHeapWarningBanner -ExePath $ExePath -HaveMb $have -WantMb $mb)
        } else {
            Write-Host "From an administrator PowerShell: $fallbackCmd"
        }
    }
    return $false
}

$GpuPrefKey = 'HKCU:\Software\Microsoft\DirectX\UserGpuPreferences'

function Test-GpuPreference {
    $targets = @(Join-Path $SetupBin 'velo.exe')
    $zen5 = Join-Path $SetupBin 'velo-znver5.exe'
    if (Test-Path -LiteralPath $zen5) { $targets += $zen5 }
    $adl = Join-Path $SetupBin 'velo-alderlake.exe'
    if (Test-Path -LiteralPath $adl) { $targets += $adl }
    foreach ($t in $targets) {
        if ((Get-ItemProperty -Path $GpuPrefKey -Name $t -ErrorAction SilentlyContinue).$t -ne 'GpuPreference=2;') { return $false }
    }
    return $true
}

# -Always: set even where Windows lists one GPU (the launcher, at each start: harmless there, and a
# built-in GPU Windows doesn't list still can't take velo.exe).
function Set-GpuPreference([switch]$Yes, [switch]$Always) {
    $gpus = Get-Gpus
    if ($gpus.Count -lt 2 -and -not $Always) { Write-Host 'Graphics preference: one GPU here, nothing to choose.'; return $true }
    if (Test-GpuPreference) { Write-Host 'Graphics preference: velo.exe already on the high-performance GPU'; return $true }
    if (-not $Yes) {
        $answer = Read-Host 'Set velo.exe to the high-performance GPU in Windows graphics settings? [Y/n]'
        if ($answer -match '^(n|no)$') { return $false }
    }
    $targets = @(Join-Path $SetupBin 'velo.exe')
    $zen5 = Join-Path $SetupBin 'velo-znver5.exe'
    if (Test-Path -LiteralPath $zen5) { $targets += $zen5 }
    $adl = Join-Path $SetupBin 'velo-alderlake.exe'
    if (Test-Path -LiteralPath $adl) { $targets += $adl }
    if (-not (Test-Path $GpuPrefKey)) { New-Item -Path $GpuPrefKey | Out-Null }
    foreach ($t in $targets) {
        Set-ItemProperty -Path $GpuPrefKey -Name $t -Value 'GpuPreference=2;'
    }
    Write-Host 'Graphics preference: velo.exe on the high-performance GPU (Settings > System > Display > Graphics shows it)'
    return $true
}

function Get-WindowsBuildNumber {
    try {
        $cur = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -Name CurrentBuildNumber, CurrentBuild -ErrorAction SilentlyContinue
        foreach ($raw in @($cur.CurrentBuildNumber, $cur.CurrentBuild)) {
            $n = 0
            if ($raw -and [int]::TryParse(([string]$raw).Trim(), [ref]$n) -and $n -gt 0) { return $n }
        }
    } catch { }
    try { return [int][Environment]::OSVersion.Version.Build } catch { return 0 }
}

# Hardware-Accelerated GPU Scheduling status:
# - HwSchMode = 2 => explicitly ON
# - HwSchMode = 1 (or 0) => explicitly OFF
# - HwSchMode absent ($null) => Windows 11 (build >= 22000) enables HAGS by default on WDDM 2.7+ drivers
#   without always creating the registry value until the user toggles it; Windows 10 defaults to OFF.
function Get-HagsStatus {
    param(
        $HwSchMode = $null,
        [int]$OsBuild = -1
    )
    $mode = if ($PSBoundParameters.ContainsKey('HwSchMode')) {
        $HwSchMode
    } else {
        try {
            (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\GraphicsDrivers' -Name HwSchMode -ErrorAction SilentlyContinue).HwSchMode
        } catch { $null }
    }
    if ($null -ne $mode) {
        $parsed = 0
        if ([int]::TryParse(([string]$mode).Trim(), [ref]$parsed)) {
            if ($parsed -eq 2) {
                return [pscustomobject]@{ Enabled = $true; Explicit = $true; Source = 'registry'; StatusText = 'On' }
            }
            if ($parsed -eq 1 -or $parsed -eq 0) {
                return [pscustomobject]@{ Enabled = $false; Explicit = $true; Source = 'registry'; StatusText = 'Off: DLSS frame generation needs it (turn on, then restart Windows)' }
            }
        }
    }
    $build = if ($OsBuild -ge 0) { $OsBuild } else { Get-WindowsBuildNumber }
    if ($build -ge 22000) {
        return [pscustomobject]@{ Enabled = $true; Explicit = $false; Source = 'win11-default'; StatusText = 'On (Windows 11 default)' }
    }
    return [pscustomobject]@{ Enabled = $false; Explicit = $false; Source = 'default'; StatusText = 'Off: DLSS frame generation needs it (turn on, then restart Windows)' }
}

function Test-Hags {
    param(
        $HwSchMode = $null,
        [int]$OsBuild = -1
    )
    return [bool](Get-HagsStatus @PSBoundParameters).Enabled
}

# Read the Windows setting without elevation. An unavailable registry read leaves the state unknown.
function Get-WindowsDeveloperMode(
    [bool]$OnWindows = ([Environment]::OSVersion.Platform -eq [PlatformID]::Win32NT),
    [scriptblock]$ReadRegistry = {
        Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock' -ErrorAction Stop
    }
) {
    if (-not $OnWindows) { return }
    try { $settings = & $ReadRegistry } catch { return }
    if ($null -ne $settings) { $settings.AllowDevelopmentWithoutDevLicense -eq 1 }
}

function Get-DeveloperModeNotice([bool]$FrameGenerationEnabled) {
    if (-not $FrameGenerationEnabled) { return }
    $mode = Get-WindowsDeveloperMode
    if ($null -ne $mode -and -not $mode) {
        'Windows Developer Mode is off. Turn it on to let velo disable D3D12 background shader work.'
    }
}

# The NVIDIA steps of configure.cmd, asked one by one.
function Set-NvidiaFixes([switch]$Yes) {
    if (-not (Test-Nvidia)) { Write-Host 'NVIDIA driver settings: no NVIDIA card here, nothing to set.'; return }
    Write-Host ''
    Write-Host "NVIDIA driver settings for $((Get-Gpus | Where-Object { $_.Name -match 'NVIDIA' } | Select-Object -First 1).Name):"
    [void](Set-ShaderHeap -Yes:$Yes -ExePath (Get-ActiveVeloExe))
    [void](Set-GpuPreference -Yes:$Yes)
    $hags = Get-HagsStatus
    if ($hags.Enabled) {
        $suffix = if ($hags.Source -eq 'win11-default') { ' (Windows 11 default)' } else { '' }
        Write-Host "Hardware-accelerated GPU scheduling: on$suffix"
    } else {
        Write-Host 'Hardware-accelerated GPU scheduling: OFF. DLSS frame generation needs it: Settings > System > Display >'
        Write-Host 'Graphics > Change default graphics settings, turn it on, and restart Windows.'
    }
}

# --- Pagefile & commit readiness check (strictly read-only / warning-only) ---
function Get-PagefileStatus(
    [int64]$RamMb = -1,
    [int64]$CommitMb = -1,
    [int64]$PagefileMb = -1,
    $HasExistingPagefile = $null
) {
    $unknown = $false
    if ($RamMb -lt 0 -or $CommitMb -lt 0) {
        try {
            $os = Get-CimInstance Win32_OperatingSystem -ErrorAction Stop
            if ($os) {
                if ($RamMb -lt 0) { $RamMb = [int64]([Math]::Floor([double]$os.TotalVisibleMemorySize / 1024.0)) }
                if ($CommitMb -lt 0) { $CommitMb = [int64]([Math]::Floor([double]$os.TotalVirtualMemorySize / 1024.0)) }
            } else {
                $unknown = $true
            }
        } catch {
            $unknown = $true
        }
    }
    if (-not $unknown -and $PagefileMb -lt 0) {
        try {
            $usages = @(Get-CimInstance Win32_PageFileUsage -ErrorAction Stop)
            if ($usages.Count -gt 0) {
                $sum = [int64]0
                $sawAllocated = $false
                foreach ($u in $usages) {
                    if ($null -ne $u -and $null -ne $u.AllocatedBaseSize) {
                        $sum += [int64]$u.AllocatedBaseSize
                        $sawAllocated = $true
                    }
                }
                if ($sawAllocated) {
                    $PagefileMb = $sum
                    if ($null -eq $HasExistingPagefile) { $HasExistingPagefile = ($sum -gt 0) }
                } else {
                    # Malformed/unavailable Win32_PageFileUsage records: report Unknown rather than false Missing.
                    $unknown = $true
                }
            } else {
                $PagefileMb = 0
                if ($null -eq $HasExistingPagefile) { $HasExistingPagefile = $false }
            }
        } catch {
            $unknown = $true
        }
    }
    if ($unknown -or $RamMb -le 0 -or $CommitMb -le 0) {
        return [pscustomobject]@{
            Unknown    = $true
            Missing    = $false
            LowCommit  = $false
            RamMb      = [int64]([Math]::Max([int64]0, $RamMb))
            CommitMb   = [int64]([Math]::Max([int64]0, $CommitMb))
            PagefileMb = [int64]([Math]::Max([int64]0, $PagefileMb))
            Warning    = ''
        }
    }
    $hasExisting = if ($null -ne $HasExistingPagefile) {
        [bool]$HasExistingPagefile
    } else {
        $PagefileMb -gt 0
    }
    $missing = (-not $hasExisting) -or ($PagefileMb -lt 1024)
    # Aligned with README & warning text: <= 16 GB RAM (16384 MiB) recommends >= 28 GB total commit (>= 24 GB overall).
    $lowCommit = (-not $missing) -and ((($RamMb -le 16384) -and ($CommitMb -lt 28672)) -or ($CommitMb -lt 24576))
    $warning = ''
    if ($missing) {
        $warning = ('Windows page file is missing or below 1 GB ({0:N1} GB RAM, {1:N1} GB commit limit). Enable a system-managed page file (or >=16 GB on a drive with >=38 GB free) in Windows virtual memory settings to prevent mid-play PSO/commit crashes.' -f ($RamMb / 1024.0), ($CommitMb / 1024.0))
    } elseif ($lowCommit) {
        $warning = ('System commit limit is low ({0:N1} GB RAM, {1:N1} GB commit limit). Recommend >=28 GB total commit on <=16 GB RAM (>=24 GB overall) via Windows virtual memory settings.' -f ($RamMb / 1024.0), ($CommitMb / 1024.0))
    }
    [pscustomobject]@{
        Unknown    = $false
        Missing    = [bool]$missing
        LowCommit  = [bool]$lowCommit
        RamMb      = [int64]$RamMb
        CommitMb   = [int64]$CommitMb
        PagefileMb = [int64]$PagefileMb
        Warning    = $warning
    }
}
