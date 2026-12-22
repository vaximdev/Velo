# Starts the game with the program in this folder, in its window, and waits for it to end. Started by
# series-x.cmd (the game sees an Xbox Series X), series-s.cmd (which passes -SeriesS) and the launcher's
# Start buttons; -Intro keeps the game's intro video.
#
# The game's folder is read from game-dir.txt (the launcher's Setup tab or configure.cmd writes it), the
# options from options.ini, the keys from bindings.ini, all in the package's folder, at each launch. The
# shader cache, the game's saves and settings, and the log stay there too: cache\, data\, logs\play.log
# (written anew at each launch).
#
# The diagnostics tools in tools\ start the game through this script too, so a tool's run has every option
# of options.ini and the launcher, as play does, plus its own:
#   -Build bench|diag   bin\velo-bench.exe (the frame line) or bin\velo-diag.exe (diagnostics) in place of
#                       bin\velo.exe, which writes no periodic lines
#   -LogName <name>     logs\<name>.log in place of logs\play.log (play.log and its two before are kept)
#   -DataRoot <folder>  the game's saves and settings from <folder>\data (a tool's copy) in place of data\;
#                       options.ini is then only read, never changed
#   -ToolEnv <file>     KEY=VALUE lines of VELO_ switches set after the options' own (the tool's)
param(
    [switch]$Intro,
    [switch]$SeriesS,
    [switch]$NoAutoPreset,
    [ValidateSet('', 'High End PC', 'PS5 Pro', 'XSX', 'Series S', 'Low-End (6 GB)')][string]$Profile = '',
    [string]$CaptureDir,
    [int]$CaptureFrames = 30,
    [ValidateSet('release', 'bench', 'diag')][string]$Build = 'release',
    [string]$LogName = 'play',
    [string]$DataRoot = '',
    [string]$ToolEnv = '',
    # Set by the launcher's Play (which starts this with no window of its own): the file its build view
    # reads. This writes "check" at the start and "game" as the game starts; velo writes the shader build's
    # progress into it between (VELO_PRECOMPILE_PROGRESS).
    [string]$ProgressFile = '',
    [int64]$OverrideVramMb = -1,
    [int]$OverrideLogicalProcessors = -1,
    [int64]$OverrideRamMb = -1,
    [int64]$OverrideCommitMb = -1,
    [double]$OverrideFreeDiskGb = -1
)
$ErrorActionPreference = 'Stop'
function Write-StartState([string]$what) {
    if ($ProgressFile) { try { Set-Content -LiteralPath $ProgressFile -Value "$what`t0`t0`t0`t0`t0" -Encoding ascii } catch { } }
}
Write-StartState 'check'
# One start at a time (12 Dec: two launchers' Play started the game twice; the second's logs clashed with the
# first's). Held until this script ends, i.e. through the shader build and the game; a start that finds it held
# says so and stops. An abandoned one (a start killed) is taken over.
$script:oneStart = New-Object System.Threading.Mutex($false, 'Local\velo-start')
$held = $false
try { $held = $script:oneStart.WaitOne(0) } catch [System.Threading.AbandonedMutexException] { $held = $true }
if (-not $held) {
    Write-Host 'velo is already starting or running (another start holds it): this start stopped. Close the game first.'
    exit 1
}
# Linux (PowerShell 7 under linux/run.sh): velo.exe runs through Proton (umu-run), $env:VELO_LINUX_RUNNER.
$onLinux = [bool](Get-Variable IsLinux -ValueOnly -ErrorAction SilentlyContinue)
$bin = $PSScriptRoot
$here = Split-Path -Parent $bin
$exe = Join-Path $bin (@{ release = 'velo.exe'; bench = 'velo-bench.exe'; diag = 'velo-diag.exe' }[$Build])
function Test-AmdZen5Features(
    [string]$Manufacturer,
    [int]$Family,
    [int64]$Xcr0,
    [bool]$OsAvx512,
    [int64]$Leaf1Ecx,
    [int64]$Leaf7Ecx0Ebx,
    [int64]$Leaf7Ecx0Ecx,
    [int64]$Leaf7Ecx0Edx,
    [int64]$Leaf7Ecx1Eax,
    [int64]$Ext1Ecx
) {
    if ($Manufacturer -cne 'AuthenticAMD') { return $false }
    if ($Family -lt 26) { return $false }
    if (-not $OsAvx512) { return $false }
    # XCR0: XMM(1)|YMM(2)|opmask(5)|ZMM_Hi256(6)|Hi16_ZMM(7) = 0xE6 (PS 5.1 safe int64 masks).
    if (($Xcr0 -band 0xE6L) -ne 0xE6L) { return $false }
    # Leaf 1 ECX: FMA(12), MOVBE(22), POPCNT(23), OSXSAVE(27), AVX(28), F16C(29)
    $needL1 = (1L -shl 12) -bor (1L -shl 22) -bor (1L -shl 23) -bor (1L -shl 27) -bor (1L -shl 28) -bor (1L -shl 29)
    if (($Leaf1Ecx -band $needL1) -ne $needL1) { return $false }
    # Leaf 7.0 EBX: BMI1(3), AVX2(5), BMI2(8), AVX512F(16), AVX512DQ(17), AVX512BW(30), AVX512VL(31)
    $needL7b = (1L -shl 3) -bor (1L -shl 5) -bor (1L -shl 8) -bor (1L -shl 16) -bor (1L -shl 17) -bor (1L -shl 30) -bor (1L -shl 31)
    if (($Leaf7Ecx0Ebx -band $needL7b) -ne $needL7b) { return $false }
    # Leaf 7.0 ECX: VPCLMULQDQ(10), AVX512VNNI(11)
    $needL7c = (1L -shl 10) -bor (1L -shl 11)
    if (($Leaf7Ecx0Ecx -band $needL7c) -ne $needL7c) { return $false }
    # Leaf 7.0 EDX: AVX512_VP2INTERSECT(8)
    if (($Leaf7Ecx0Edx -band (1L -shl 8)) -eq 0) { return $false }
    # Leaf 7.1 EAX: AVX-VNNI(4)
    if (($Leaf7Ecx1Eax -band (1L -shl 4)) -eq 0) { return $false }
    # Extended Leaf 0x80000001 ECX: LZCNT(5)
    if (($Ext1Ecx -band (1L -shl 5)) -eq 0) { return $false }
    return $true
}

function Test-IntelAlderLakeFeatures([string]$Manufacturer, [uint32]$Leaf7Ecx0Ecx, [uint32]$Leaf7Ecx1Eax) {
    if ($Manufacturer -cne 'GenuineIntel') { return $false }
    # Windows PowerShell 5.1 compatible constants (no PS 6.2+ `u` suffix):
    # GFNI (ECX[8]=0x100), VAES (ECX[9]=0x200), VPCLMULQDQ (ECX[10]=0x400) on leaf 7.0
    # + AVX-VNNI (EAX[4]=0x10) on leaf 7.1
    $hasGfni = (($Leaf7Ecx0Ecx -band 0x100) -ne 0)
    $hasVaes = (($Leaf7Ecx0Ecx -band 0x200) -ne 0)
    $hasVpclmul = (($Leaf7Ecx0Ecx -band 0x400) -ne 0)
    $hasAvxVnni = (($Leaf7Ecx1Eax -band 0x10) -ne 0)
    return ($hasGfni -and $hasVaes -and $hasVpclmul -and $hasAvxVnni)
}

function Get-ProcessorEfficiencyClasses {
    if (-not ('VeloLaunch.ProcessorTopology' -as [type])) {
        Add-Type -Namespace VeloLaunch -Name ProcessorTopology -MemberDefinition @'
    [DllImport("kernel32.dll")]
    private static extern bool GetLogicalProcessorInformationEx(int relationship, [Out] byte[] buffer, ref int length);

    public static byte[] EfficiencyClasses()
    {
        const int RelationProcessorCore = 0;
        const int EfficiencyClassOffset = 9;
        int length = 0;
        GetLogicalProcessorInformationEx(RelationProcessorCore, null, ref length);
        if (length <= 0) return new byte[0];

        byte[] buffer = new byte[length];
        if (!GetLogicalProcessorInformationEx(RelationProcessorCore, buffer, ref length)) return new byte[0];

        var classes = new System.Collections.Generic.List<byte>();
        for (int offset = 0; offset < length;)
        {
            if (length - offset <= EfficiencyClassOffset) return new byte[0];
            int size = BitConverter.ToInt32(buffer, offset + sizeof(int));
            if (size <= EfficiencyClassOffset || size > length - offset) return new byte[0];
            classes.Add(buffer[offset + EfficiencyClassOffset]);
            offset += size;
        }
        return classes.ToArray();
    }

    public static long[] CoreClassAndLpCounts()
    {
        const int RelationProcessorCore = 0;
        const int EfficiencyClassOffset = 9;
        const int GroupCountOffset = 30;
        const int GroupMaskOffset = 32;
        const int MinCoreRecordSize = 48;
        int length = 0;
        GetLogicalProcessorInformationEx(RelationProcessorCore, null, ref length);
        if (length <= 0) return new long[0];

        byte[] buffer = new byte[length];
        if (!GetLogicalProcessorInformationEx(RelationProcessorCore, buffer, ref length)) return new long[0];

        var cores = new System.Collections.Generic.List<long>();
        for (int offset = 0; offset < length;)
        {
            if (length - offset < MinCoreRecordSize) return new long[0];
            int size = BitConverter.ToInt32(buffer, offset + sizeof(int));
            if (size < MinCoreRecordSize || size > length - offset) return new long[0];
            ushort groupCount = BitConverter.ToUInt16(buffer, offset + GroupCountOffset);
            if (groupCount != 1) return new long[0];
            byte effClass = buffer[offset + EfficiencyClassOffset];
            ulong mask = BitConverter.ToUInt64(buffer, offset + GroupMaskOffset);
            int lps = 0;
            while (mask != 0)
            {
                mask &= mask - 1;
                lps++;
            }
            if (lps > 0) cores.Add(((long)effClass << 32) | (uint)lps);
            offset += size;
        }
        return cores.ToArray();
    }
'@
    }
    [VeloLaunch.ProcessorTopology]::EfficiencyClasses()
}

function Get-ProcessorCoreDescriptors {
    [void](Get-ProcessorEfficiencyClasses)
    [VeloLaunch.ProcessorTopology]::CoreClassAndLpCounts()
}

function Resolve-ProcessorTopology([long[]]$CoreDescriptors) {
    if (-not $CoreDescriptors -or $CoreDescriptors.Count -eq 0) {
        return [pscustomobject]@{ IsHybrid = $false; PCores = 0; PLps = 0 }
    }
    $classes = @{}
    $maxClass = -1
    foreach ($d in $CoreDescriptors) {
        $cls = [int]($d -shr 32)
        $classes[$cls] = $true
        if ($cls -gt $maxClass) { $maxClass = $cls }
    }
    $pCores = 0
    $pLps = 0
    foreach ($d in $CoreDescriptors) {
        $cls = [int]($d -shr 32)
        if ($cls -eq $maxClass) {
            $pCores++
            $pLps += [int]($d -band 0xFFFFFFFFL)
        }
    }
    [pscustomobject]@{
        IsHybrid = ($classes.Count -gt 1)
        PCores   = $pCores
        PLps     = $pLps
    }
}

function Get-ProcessorTopologySummary {
    try { return (Resolve-ProcessorTopology (Get-ProcessorCoreDescriptors)) }
    catch { return [pscustomobject]@{ IsHybrid = $false; PCores = 0; PLps = 0 } }
}

function Test-IntelHybridCpu([string]$ProcessorIdentifier) {
    if ($ProcessorIdentifier -notmatch '\bGenuineIntel$') { return $false }
    try { return (@(Get-ProcessorEfficiencyClasses | Select-Object -Unique).Count -gt 1) }
    catch { return $false }
}

function Parse-CpuVariantOutput([string]$Output, [int]$ExitCode = 0) {
    if ($ExitCode -ne 0 -or -not $Output) { return 'x86-64-v3' }
    foreach ($line in ($Output -split '\r?\n')) {
        $t = $line.Trim().ToLowerInvariant()
        if ($t -in @('znver5', 'alderlake', 'x86-64-v3')) { return $t }
    }
    return 'x86-64-v3'
}

function Get-HostCpuVariant([string]$BinDir) {
    if ($onLinux) { return 'x86-64-v3' }
    $v3Exe = Join-Path $BinDir 'velo.exe'
    if (-not (Test-Path -LiteralPath $v3Exe -PathType Leaf)) { return 'x86-64-v3' }
    $was = $ErrorActionPreference
    $prevNoMsgBox = $env:VELO_NO_MESSAGEBOX
    $ErrorActionPreference = 'Continue'
    try {
        $env:VELO_NO_MESSAGEBOX = '1'
        $raw = (& $v3Exe 'cpu-variant' 2>$null | ForEach-Object { "$_" }) -join "`n"
        $code = if ($null -ne $LASTEXITCODE) { [int]$LASTEXITCODE } else { 1 }
        return (Parse-CpuVariantOutput $raw $code)
    } catch {
        return 'x86-64-v3'
    } finally {
        if ($null -eq $prevNoMsgBox) { Remove-Item Env:VELO_NO_MESSAGEBOX -ErrorAction SilentlyContinue } else { $env:VELO_NO_MESSAGEBOX = $prevNoMsgBox }
        $ErrorActionPreference = $was
    }
}

function Resolve-CpuBinary(
    [string]$BinDir,
    [string]$CpuVariant,
    [bool]$HasZen5Exe,
    [bool]$HasAlderLakeExe,
    [bool]$IsZen5,
    [bool]$IsAlderLake
) {
    $v3 = Join-Path $BinDir 'velo.exe'
    $z5 = Join-Path $BinDir 'velo-znver5.exe'
    $adl = Join-Path $BinDir 'velo-alderlake.exe'
    if ($CpuVariant -eq 'x86-64-v3') {
        return [pscustomobject]@{ Exe = $v3; Message = 'CPU auto-select: VELO_CPU_VARIANT=x86-64-v3 -> using universal x86-64-v3 bin\velo.exe' }
    }
    if ($CpuVariant -eq 'znver5') {
        if ($HasZen5Exe) {
            return [pscustomobject]@{ Exe = $z5; Message = 'CPU auto-select: VELO_CPU_VARIANT=znver5 -> bin\velo-znver5.exe' }
        }
        return [pscustomobject]@{ Exe = $v3; Message = 'CPU auto-select: using universal x86-64-v3 bin\velo.exe' }
    }
    if ($CpuVariant -eq 'alderlake') {
        if ($HasAlderLakeExe) {
            return [pscustomobject]@{ Exe = $adl; Message = 'CPU auto-select: VELO_CPU_VARIANT=alderlake -> bin\velo-alderlake.exe' }
        }
        return [pscustomobject]@{ Exe = $v3; Message = 'CPU auto-select: bin\velo-alderlake.exe not present -> falling back to universal x86-64-v3 bin\velo.exe' }
    }
    if ($HasZen5Exe -and $IsZen5) {
        return [pscustomobject]@{ Exe = $z5; Message = 'CPU auto-select: AMD Zen 5 detected -> bin\velo-znver5.exe' }
    }
    if ($HasAlderLakeExe -and $IsAlderLake) {
        return [pscustomobject]@{ Exe = $adl; Message = 'CPU auto-select: Intel hybrid (AVX-VNNI/GFNI/VAES/VPCLMULQDQ) detected -> bin\velo-alderlake.exe' }
    }
    return [pscustomobject]@{ Exe = $v3; Message = 'CPU auto-select: using universal x86-64-v3 bin\velo.exe' }
}

if ($Build -eq 'release') {
    $zen5Exe = Join-Path $bin 'velo-znver5.exe'
    $alderLakeExe = Join-Path $bin 'velo-alderlake.exe'
    $cpuVariant = if ($env:VELO_CPU_VARIANT) { $env:VELO_CPU_VARIANT.Trim().ToLowerInvariant() } else { '' }
    $envIniEarly = Join-Path $here 'env.ini'
    if (Test-Path -LiteralPath $envIniEarly) {
        try {
            foreach ($line in [IO.File]::ReadAllLines($envIniEarly)) {
                $t = ($line -split '#', 2)[0].Trim()
                if ($t -cmatch '^VELO_CPU_VARIANT\s*=\s*(.*)$') {
                    $cpuVariant = $Matches[1].Trim().ToLowerInvariant()
                }
            }
        } catch { }
    }
    $hasZen5Exe = [bool](Test-Path -LiteralPath $zen5Exe)
    $hasAlderLakeExe = [bool](Test-Path -LiteralPath $alderLakeExe)
    $isZen5 = $false
    $isAlderLake = $false
    if (-not $onLinux -and $cpuVariant -notin @('x86-64-v3', 'znver5', 'alderlake') -and ($hasZen5Exe -or $hasAlderLakeExe)) {
        $detectedVariant = Get-HostCpuVariant $bin
        if ($detectedVariant -eq 'znver5') { $isZen5 = $true }
        elseif ($detectedVariant -eq 'alderlake') { $isAlderLake = $true }
    }
    $pickedCpu = Resolve-CpuBinary $bin $cpuVariant $hasZen5Exe $hasAlderLakeExe $isZen5 $isAlderLake
    $exe = $pickedCpu.Exe
    Write-Host $pickedCpu.Message
}
if (-not (Test-Path -LiteralPath $exe)) { throw "no ${exe}: this package has no $Build build of velo (packages from 2026.12.08 on ship it)" }
$tool = [bool]$DataRoot
$dataRoot = if ($tool) { $DataRoot } else { $here }

$gameFile = Join-Path $here 'game-dir.txt'
if (-not (Test-Path -LiteralPath $gameFile)) { throw 'no game-dir.txt: open launcher.cmd and choose the game folder on its Setup tab (or run configure.cmd)' }
$gameDir = (Get-Content -LiteralPath $gameFile -TotalCount 1).Trim()
# [IO.Path]::Combine, not Join-Path: a game-dir.txt on a drive this PC does not have (removed, or copied from another
# PC) made Join-Path stop with "Cannot find drive" instead of the message below.
$title = if (Get-Command Find-TitleExe -ErrorAction SilentlyContinue) { Find-TitleExe $gameDir } else { $null }
if (-not $title) {
    $manifestPath = try { [IO.Path]::Combine($gameDir, 'MicrosoftGame.config') } catch { $null }
    if ($manifestPath -and (Test-Path -LiteralPath $manifestPath -PathType Leaf -ErrorAction SilentlyContinue)) {
        try {
            $mXml = [xml](Get-Content -LiteralPath $manifestPath -Raw)
            $exeName = @($mXml.SelectNodes('//Executable') | ForEach-Object { $_.GetAttribute('Name') } | Where-Object { $_ })[0]
            if ($exeName) { $title = [IO.Path]::Combine($gameDir, $exeName) }
        } catch { }
    }
    if (-not $title) {
        $firstExe = Get-ChildItem -LiteralPath $gameDir -Filter '*.exe' -File -ErrorAction SilentlyContinue | Select-Object -First 1
        $title = if ($firstExe) { $firstExe.FullName } else { $gameDir }
    }
}
if (-not (Test-Path -LiteralPath $title -ErrorAction SilentlyContinue)) { throw "no game at ${title}: choose the game folder again on the launcher's Setup tab" }

# options.ini: `key = value` lines, `;` starts a comment. A key left out keeps its default here.
# Each option: default, the values it takes (a regex), and what to say when it is not one of them.
$hex = '[0-9a-f]{16}'
$spec = [ordered]@{
    # 4.5's
    frame_rate      = @('menu', '^(menu|auto|unlimited|30|40|60|72|90|100|120|144|165|180|240|300)$', 'menu, auto, unlimited, 30, 40, 60, 72, 90, 100, 120, 144, 165, 180, 240 or 300')
    stream_budget   = @('default', '^(default|title|[1-9][0-9]{0,6})$', 'default (automatic), title or a number of MB (as 2000)')
    wave_lanes      = @('default', '^(default|32|64)$', 'default, 32 or 64')
    kbm_controls    = @('off', '^(off|on)$', 'off or on')
    input_mix       = @('off', '^(on|off)$', 'on or off')
    mixed_input     = @('on', '^(on|off)$', 'on or off')
    mouse_confine   = @('on', '^(on|off)$', 'on or off')
    updates         = @('off', '^(auto|stable|experimental|off)$', 'off')
    system_checks   = @('on', '^(on|off)$', 'on or off')
    fsr_fg_version  = @('default', '^(default|3\.1|4\.0)$', 'default, 3.1 or 4.0')
    gpu_debug       = @('off', '^(off|on)$', 'off or on')
    mesh_counts     = @('default', '^(default|exact)$', 'default or exact')
    heap_first_lane = @('default', '^(default|on|off)$', 'default, on or off')
    audio_gain      = @('default', '^(default|[0-4](\.[0-9]+)?)$', 'default or a number from 0 to 4 (as 0.5)')
    audio_reverb    = @('on', '^(on|off)$', 'on or off')
    byte_views      = @('default', '^(default|off)$', 'default or off')
    shader_replace  = @('auto', '^(auto|on|off)$', 'auto, on or off')
    pipeline_wait   = @('full', '^(full|[1-9][0-9]?)$', 'full or a number of milliseconds (as 8)')
    cpu_cores       = @('fast', '^(fast|no-lpe|free|title)$', 'fast, no-lpe, free or title')
    compile_threads = @('default', '^(default|low|medium|high|max|[1-9][0-9]?|1[0-9][0-9]|2[0-4][0-9]|25[0-6])$', 'default, max or a number from 1 to 256')
    leave_out       = @('none', "^(none|$hex(,$hex)*)$", 'none or shader hashes of 16 hex digits separated by commas')
    fg_hudless      = @('auto', '^(auto|off|on)$', 'auto, off or on')
    tiled_shadows   = @('default', '^(default|stripped|pairs|all)$', 'default, stripped, pairs or all')
    shadow_forms    = @('default', '^(default|alt)$', 'default or alt')
    shader_loop_limit = @('default', '^(default|4096|16384|65536)$', 'default, 4096, 16384 or 65536')
    heap_nonuniform = @('default', "^(default|off|on|(default,)?$hex(,$hex)*)$", 'default, on, off or shader hashes')
    no_live_quads   = @('default', "^(default|off|all|$hex(,$hex)*)$", 'default, off, all or shader hashes')
    intel_mesh_rest = @('default', '^(default|on|off|draw)$', 'default, on, off or draw')
    amd_leave_out   = @('default', "^(default|off|on|((default|on),)?$hex(,$hex)*)$", 'default, off, on or shader hashes')
    defer_discards  = @('off', '^(off|on)$', 'off or on')
    pipeline_hold   = @('all', '^(all|drawn)$', 'all or drawn')
    vram_priority   = @('default', '^(default|on|off)$', 'default, on or off')
    fg_proxy        = @('on', '^(off|on)$', 'off or on')
    antilag2        = @('menu', '^(menu|off|on)$', 'menu, off or on')
    xess_fg         = @('off', '^(off|2|3|4)$', 'off, 2, 3 or 4')
    # this package's
    resolution      = @('default', '^(default|monitor|[1-9][0-9]{2,4}x[1-9][0-9]{2,4})$', 'default, monitor or a size as 3440x1440')
    frame_pacing    = @('cap', '^(smooth|static|cap)$', 'cap, smooth or static')
    pacing_fps      = @('auto', '^(auto|[1-9][0-9]{1,2}(\.[0-9]+)?)$', 'auto or a number of frames a second')
    aim_vignette    = @('on', '^(on|off)$', 'on or off')
    movies          = @('off', '^(off|intro|once|all)$', 'off, intro, once or all')
    lens_flare      = @('on', '^(on|off)$', 'on or off')
    letterbox       = @('auto', '^(auto|on|off)$', 'auto, on or off')
    vignette        = @('on', '^(on|off)$', 'on or off')
    screen_overlay  = @('on', '^(on|off)$', 'on or off')
    dark_edges      = @('on', '^(on|off)$', 'on or off')
    depth_of_field  = @('on', '^(on|off)$', 'on or off')
    launcher_heatwave = @('on', '^(on|off)$', 'on or off')
    decoders        = @('fast', '^(fast|old)$', 'fast or old')
    cpu_qos         = @('high', '^(high|system)$', 'high or system')
    nvapi_cvv       = @('off', '^(on|off)$', 'on or off')
    audio_buffer    = @('default', '^(default|40|80|120|low|medium|high)$', 'default, 40, 80, 120, low, medium or high')
    rt_ultra        = @('off', '^(off|auto|crisp|max|raw|rr)$', 'off, auto, crisp, raw, max or rr')
    rt_gi_ultra     = @('off', '^(on|off)$', 'on or off')
    rt_q3_probes    = @('32', '^(32|16|8)$', '32, 16 or 8')
    rt_experimental = @('off', '^(default|on|off)$', 'off, on or default')
    rt_boot_cycle   = @('off', '^(on|off)$', 'on or off')
    pad_hides_cursor = @('on', '^(on|off)$', 'on or off')
    ds_triggers     = @('auto', '^(auto|off)$', 'auto or off')
    ds_haptics      = @('auto', '^(auto|off)$', 'auto or off')
    ds_haptics_gain = @('8', '^(0|4|6|8|10|12|14|16|18|20|22|24)$', '8, 12, 14, 16, 18, 20, 22 or 24 (dB)')
    ds_speaker      = @('on', '^(on|off)$', 'on or off')
    ds_speaker_gain = @('0', '^(-12|-6|-3|0|3|6)$', '-12, -6, -3, 0, 3 or 6 (dB)')
    ds_police_radio = @('on', '^(on|off)$', 'on or off')
    ds_speed_limiter = @('on', '^(on|off)$', 'on or off')
    ds_full_power   = @('on', '^(on|off)$', 'on or off')
    ds_trigger_rumble = @('vibration', '^(vibration|wall)$', 'vibration or wall')
    apu_workers     = @('off', '^(on|off)$', 'on or off')
    dsp_thread      = @('off', '^(on|off)$', 'on or off')
    xma_pool        = @('off', '^(on|off)$', 'on or off')
    mfg_unlocker    = @('auto', '^(auto|on|off)$', 'auto, on or off')
    ds_trigger_strength = @('strong', '^(strong|medium|weak|off)$', 'strong, medium, weak or off')
    ds_lightbar     = @('game', '^(game|off|red|amber|magenta|white|#?[0-9a-fA-F]{6})$', 'game, off, a colour name or RRGGBB')
    frame_warp      = @('off', '^(on|off)$', 'on or off')
    reflex2         = @('off', '^(off|native|ngx|on)$', 'off, native or ngx')
    # (Missing from this list until 11 Dec: the launcher's Windows HDR switch was passed over, always on.)
    hdr_auto        = @('on', '^(on|off)$', 'on or off')
    # The launcher's own (its language, the NVIDIA profile it writes): not used here, but listed, as the launcher
    # saves only the options this list names (Get-InstallOptionNames): before 11 Dec they were lost at every start.
    launcher_language = @('auto', '^(auto|en|de|fr|es|pt-BR|it|pl|tr|ru|ja|ko|zh-CN|zh-TW)$', 'auto or a language tag')
    nv_low_latency  = @('default', '^(default|0|1|2)$', 'default, 0, 1 or 2')
    nv_power        = @('default', '^(default|0x[0-9a-f]+)$', 'default or a driver value (0x...)')
    nv_shader_cache = @('default', '^(default|0x[0-9a-f]+)$', 'default or a driver value (0x...)')
    nv_smooth_motion = @('default', '^(default|0|1)$', 'default, 0 or 1')
    nv_vsync        = @('default', '^(default|0x[0-9a-f]+)$', 'default or a driver value (0x...)')
    ds_touchpad     = @('auto', '^(auto|on|map|split|off)$', 'auto, map, split or off')
    ds_pad          = @('auto', '^(auto|both|off)$', 'auto or both or off')
    ds_ps5_drive    = @('on', '^(on|off)$', 'on or off')
    ds_haptics_layers = @('on', '^(on|off)$', 'on or off')
    ds_haptics_band = @('on', '^(on|off)$', 'on or off')
    ds_lightbar_idle = @('off', '^(off|blue)$', 'off or blue')
    ds_create       = @('console', '^(console|view)$', 'console or view')
    guards          = @('on', '^(on|off)$', 'on or off')
    first_draw      = @('off', '^(on|off)$', 'on or off')
    lumasharpen     = @('off', '^(off|[0-2](\.[0-9]+)?|3)$', 'off or a strength from 0 to 3')
    vibrance        = @('off', '^(off|-?(0(\.[0-9]+)?|1))$', 'off or a number from -1 to 1')
    kept_auto_cap   = @('on', '^(on|off)$', 'on or off')
    audio_priority  = @('on', '^(on|off)$', 'on or off')
    plane_composite = @('on', '^(on|off)$', 'on or off')
    memory_saver    = @('on', '^(on|off)$', 'on or off')
    low_memory      = @('off', '^(on|off)$', 'on or off')
    rt_narrow_barriers = @('on', '^(on|off)$', 'on or off')
    interp_f16_fix  = @('on', '^(on|off)$', 'on or off')
    dynamic_depth_bias = @('on', '^(on|off)$', 'on or off')
    dlss_unlocked   = @('auto', '^(auto|off|[A-Za-z]:\\.+|/.+)$', 'auto, off or the folder DLSS Unlocked (or DLSSG for SM86) is in')
    monitor         = @('primary', '^(primary|[1-9]|\\\\\.\\display[0-9]+)$', 'primary, a number (1, 2, ...) or a device name as \\.\DISPLAY2')
    display_mode    = @('default', '^(default|borderless|windowed|fullscreen)$', 'default, borderless, windowed or fullscreen')
    borderless      = @('menu', '^(menu|on|off|borderless|windowed)$', 'menu, on or off')
    vsync           = @('default', '^(default|off|on)$', 'default, off or on')
    no_tearing      = @('default', '^(default|off|on)$', 'default, off or on')
    background_fps  = @('default', '^(default|off|0|[1-9][0-9]{0,2})$', 'default, off or a frame rate from 1 to 999')
    owned_addons    = @('none', '^(none|([A-Za-z0-9]+(,[A-Za-z0-9]+)*)?)$', 'none or comma-separated store product IDs (as 9EXAMPLE0001)')
    prompts         = @('auto', '^(auto|xbox|playstation|keys)$', 'auto, xbox, playstation or keys')
    vehicle_camera  = @('menu', '^(menu|on|auto|off)$', 'menu, on, auto or off')
    frame_cap       = @('auto', '^(auto|off|[1-9][0-9]{1,2}(\.[0-9]+)?)$', 'auto, off or a number of frames a second')
    max_refresh     = @('auto', '^(auto|[1-9][0-9]{1,3})$', 'auto or a refresh rate in Hz')
    view_distance   = @('1.00', '^[0-3](\.[0-9]{1,2})?$', 'a scale such as 1.00 (the game''s) or 1.25')
    fg_target       = @('off', '^(off|auto|[1-9][0-9]{1,3})$', 'off, auto or frames a second')
    fg_camera       = @('projection', '^(projection|synced|real)$', 'projection, synced or real')
    fg_min_fps      = @('off', '^(off|[2-9][0-9]|[1-4][0-9]{2})$', 'off or frames a second (20 to 499)')
    precompile      = @('off', '^(on|off)$', 'on or off')
    streamline      = @('auto', '^(auto|on|off)$', 'auto, on or off')
    rr_rt_blend     = @('off', '^off$', 'off')
    rr_raw          = @('off', '^(on|off)$', 'on or off')
    stream_pool_12g = @('default', '^(default|auto|on|off)$', 'default, auto, on or off')
    weather_fix     = @('on', '^(on|off)$', 'on or off')
    rain_fix        = @('on', '^(on|off)$', 'on or off')
    hair_tile_shadows = @('on', '^(on|off)$', 'on or off')
    aniso_16        = @('on', '^(on|off)$', 'on or off')
    compile_async   = @('on', '^(on|off)$', 'on or off')
    cull_first      = @('on', '^(on|off)$', 'on or off')
    threads_auto    = @('on', '^(on|off)$', 'on or off')
    opt_fast_heap_tables = @('on', '^(on|off)$', 'on or off')
    opt_copy_batch  = @('on', '^(on|off)$', 'on or off')
    exec_batch      = @('on', '^(on|off)$', 'on or off')
    copy_in_place   = @('on', '^(on|off)$', 'on or off')
    mesh_warm       = @('on', '^(on|off)$', 'on or off')
    defer_lists     = @('on', '^(on|off)$', 'on or off')
    host_dedupe     = @('on', '^(on|off)$', 'on or off')
    d3d12_background = @('off', '^(on|off)$', 'on or off')
    arena_keep      = @('on', '^(on|off)$', 'on or off')
    opt_view_mirror = @('on', '^(on|off)$', 'on or off')
    opt_list_reuse  = @('on', '^(on|off)$', 'on or off')
    opt_release_held = @('on', '^(on|off)$', 'on or off')
    opt_window_clip = @('on', '^(on|off)$', 'on or off')
    kept_textures   = @('default', '^(default|[1-9][0-9]{2,5})$', 'default or a number of MB (as 4096)')
    ui_half         = @('default', '^(default|off)$', 'default or off')
    dlss_preset     = @('default', '^(default|j|k|l|m)$', 'default, j, k, l or m')
    dlss_nr         = @('off', '^(off|on)$', 'off or on')
    dlss_nr_build   = @('standard', '^(standard|fp16)$', 'standard or fp16')
    dlss_nr_intensity = @('0.09', '^(0(\.[0-9]+)?|1(\.0+)?)$', 'a number from 0 to 1')
    dlss_nr_structure = @('0.26', '^(0(\.[0-9]+)?|1(\.0+)?)$', 'a number from 0 to 1')
    dlss_nr_tone    = @('0.16', '^(0(\.[0-9]+)?|1(\.0+)?)$', 'a number from 0 to 1')
    dlss_nr_skin    = @('0.18', '^(0(\.[0-9]+)?|1(\.0+)?)$', 'a number from 0 to 1')
    dlss_nr_model   = @('c', '^(a|b|c)$', 'a, b or c')
    dlss_nr_network = @('b', '^(a|b)$', 'a or b')
    dlss_nr_automask = @('on', '^(on|off)$', 'on or off')
    hdr             = @('off', '^(off|on)$', 'off or on')
    hdr_paper_white = @('150', '^([89][0-9]|[1-4][0-9]{2}|500)$', 'a number of nits from 80 to 500')
    hdr_tonemap     = @('game', '^(renodrt|renodx|psychov|aces|dice|reinhard|game|off)$', 'game, renodrt, renodx, psychov, aces, dice, reinhard or off')
    hdr_max_nits    = @('display', '^(display|[2-9][0-9]{2}|[1-9][0-9]{3}|10000)$', 'display or a number of nits from 200 to 10000')
    card_budget     = @('default', '^(default|[1-9][0-9]{3,5})$', 'default or a number of MB (as 16384)')
    vram_limit      = @('menu', '^(menu|off|90|85|80|75|70|65|60|55|50)$', 'menu, off or a share from 50 to 90 (as 80)')
}
# Options earlier packages wrote that no longer do anything: read and passed over.
$gone = @('opt_null_skip', 'weather')
$ini = Join-Path $here 'options.ini'
# Options the game's settings file (F10) now owns: moved there once, so F10 can change them again.
. (Join-Path $bin 'gamesettings.ps1')
. (Join-Path $bin 'setup.ps1')
if (-not $onLinux) {
    try { $memoryRead = Start-MemoryRead } catch { }
}
function Test-GameSettingsPristine([string]$Path) {
    if (-not $Path -or -not (Test-Path -LiteralPath $Path)) { return $true }
    $nonPresetKeys = @('borderless', 'language', 'vehicle_camera')
    foreach ($r in (Read-GameSettingsFile $Path)) {
        if ($r.Key -in $nonPresetKeys) { continue }
        if ($r.Value -and $r.Value.Trim().ToLowerInvariant() -ne 'default') { return $false }
    }
    return $true
}

$gameIniPath = Get-GameSettingsPath $dataRoot
# Snapshot true pre-launch settings/stamp state BEFORE one-time migrations create settings.ini.
# Note: options.ini ships in the bundle AND is written by GUI Save-Choices (and wizard display
# choice may write borderless=on/off), so freshness checks that no preset-owned game or launcher
# options were customized before launch.
$savedProfStampPath = Join-Path (Split-Path -Parent $gameIniPath) 'profile-applied.txt'
$autoProfStampPath = Join-Path (Split-Path -Parent $gameIniPath) 'auto-profile.txt'
$gameIniPristineBeforeLaunch = Test-GameSettingsPristine $gameIniPath
$savedProfileMarker = Get-ProfileMarker $gameIniPath
$hadProfStampBeforeLaunch = [bool]($savedProfileMarker -or (Test-Path -LiteralPath $savedProfStampPath))

# (A tool's run leaves options.ini as it is.)
if (-not $tool) {
    foreach ($m in Move-OptionsToGame $ini $gameIniPath) {
        Write-Host "options.ini: $m moved to the game's settings (data\<title_id>\settings.ini, F10)"
        if ($m -notmatch '^(borderless|vehicle_camera)\s*=') { $gameIniPristineBeforeLaunch = $false }
    }
}
# Legacy Frontier one-time migrations omitted so fresh installs keep explicit user/profile choices intact.
$opt = @{}
$cpuCoresSetting = ''
foreach ($k in $spec.Keys) { $opt[$k] = $spec[$k][0] }
$fromIni = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
if (Test-Path -LiteralPath $ini) {
    foreach ($line in Get-Content -LiteralPath $ini) {
        $t = ($line -replace '[;#].*$', '').Trim()
        if (-not $t) { continue }
        $k, $v = $t -split '=', 2 | ForEach-Object { $_.Trim().ToLowerInvariant() }
        if ($k -in $gone) { continue }
        # A line that is no option (one this version does not know, or a damaged one) is passed over with a
        # warning: it must not keep the game from starting.
        if ($null -eq $v -or -not $spec.Contains($k)) { Write-Warning "${ini}: not an option, passed over: $line"; continue }
        # A value it can't take (11 Dec: a translated launcher saved Shaders left out's "None" in its language, and
        # the game would not start at all): passed over with a warning, the option at its default.
        if ($k -eq 'cpu_cores') { $cpuCoresSetting = $v }
        if (-not [regex]::IsMatch($v, $spec[$k][1], [Text.RegularExpressions.RegexOptions]::IgnoreCase -bor [Text.RegularExpressions.RegexOptions]::CultureInvariant)) { Write-Warning "${ini}: $k is $($spec[$k][2]), not $v; its default ($($spec[$k][0])) is used"; continue }
        $opt[$k] = $v
        [void]$fromIni.Add($k)
    }
}

function Read-PresetSnapshot([string]$file) {
    $bytes = [IO.File]::ReadAllBytes($file)
    $sha = [Security.Cryptography.SHA256]::Create()
    try { $hash = -join ($sha.ComputeHash($bytes) | ForEach-Object { $_.ToString('X2') }) } finally { $sha.Dispose() }
    $reader = New-Object IO.StreamReader((New-Object IO.MemoryStream(, $bytes)), [Text.Encoding]::UTF8, $true)
    try { $text = $reader.ReadToEnd() } finally { $reader.Dispose() }
    [pscustomobject]@{ Hash = $hash; Lines = @($text -split '\r\n|\r|\n') }
}

function Resolve-AutoPreset([int64]$VramMb, [string]$SavedPreset) {
    if ($SavedPreset -and $SavedPreset.Trim().Length -gt 0) { return $SavedPreset.Trim() }
    if ($VramMb -gt 0 -and $VramMb -le 6656) { return 'Low-End (6 GB)' }
    if ($VramMb -gt 0 -and $VramMb -le 8704) { return 'Series S' }
    return ''
}

function Test-ProfileOptionsPristine($Options, $Spec) {
    $owned = @('resolution', 'stream_budget', 'kept_textures', 'ui_half', 'rt_experimental', 'rr_rt_blend', 'stream_pool_12g')
    foreach ($k in $owned) {
        if ($Options.ContainsKey($k) -and $Spec.Contains($k) -and $Options[$k] -ne $Spec[$k][0]) {
            return $false
        }
    }
    return $true
}

function Resolve-StartupProfile(
    [string]$ExplicitProfile,
    [bool]$ExplicitSeriesS,
    [bool]$IsTool,
    [bool]$IsFreshInstall,
    [string]$SavedAutoProfile,
    [string]$SavedAppliedProfile,
    [int64]$VramMb,
    [bool]$SuppressAuto = $false
) {
    if ($ExplicitProfile) {
        return [pscustomobject]@{ Profile = $ExplicitProfile; Source = 'explicit'; PersistAuto = $false; ClearAuto = $true }
    }
    if ($SuppressAuto) {
        return [pscustomobject]@{ Profile = ''; Source = 'explicit-console'; PersistAuto = $false; ClearAuto = $true }
    }
    if ($ExplicitSeriesS -or $IsTool) {
        return [pscustomobject]@{ Profile = ''; Source = 'explicit-console'; PersistAuto = $false; ClearAuto = $false }
    }
    # If a previous fresh-install auto-pick persisted its choice, restore it so
    # subsequent untouched GUI / no-flag launches retain `--console series-s` and
    # launcher overrides while `profile-applied.txt` keeps user F10/game edits intact.
    if ($SavedAutoProfile -and $SavedAutoProfile.Trim().Length -gt 0) {
        return [pscustomobject]@{ Profile = $SavedAutoProfile.Trim(); Source = 'persisted-auto'; PersistAuto = $false; ClearAuto = $false }
    }
    # NEVER overwrite pre-existing customized settings.ini or non-default profile options!
    if (-not $IsFreshInstall -or ($SavedAppliedProfile -and $SavedAppliedProfile.Trim().Length -gt 0)) {
        return [pscustomobject]@{ Profile = ''; Source = 'existing-user'; PersistAuto = $false; ClearAuto = $false }
    }
    $picked = Resolve-AutoPreset $VramMb ''
    if ($picked) {
        return [pscustomobject]@{ Profile = $picked; Source = 'first-run-auto'; PersistAuto = $true; ClearAuto = $false }
    }
    return [pscustomobject]@{ Profile = ''; Source = 'default'; PersistAuto = $false; ClearAuto = $false }
}

function Resolve-PresetFile([string]$BinDir, [string]$RootDir, [string]$Name) {
    $packaged = Join-Path (Join-Path (Join-Path $BinDir 'presets') 'launcher') "$Name.ini"
    if (Test-Path -LiteralPath $packaged) { return $packaged }
    $migrated = Join-Path (Join-Path $RootDir 'presets') "$Name.ini"
    if (Test-Path -LiteralPath $migrated) { return $migrated }
    return $packaged
}

function Apply-LaunchProfileOptions(
    [string]$ProfileName,
    [string]$BinDir,
    [string]$RootDir,
    [bool]$IsTool,
    [string]$StartupSource,
    $Opt,
    $Spec,
    $FromIni,
    [bool]$InitialSeriesS
) {
    $profFile = Resolve-PresetFile $BinDir $RootDir $ProfileName
    if (-not (Test-Path -LiteralPath $profFile)) { return $null }
    $bundledPresets = @('Default', 'High End PC', 'PS5 Pro', 'XSX', 'Series S', 'Low-End (6 GB)')
    $profileOwned = @('resolution', 'stream_budget', 'kept_textures', 'ui_half', 'rt_experimental', 'rr_rt_blend', 'stream_pool_12g')
    $presetLauncherKeys = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    if (-not $IsTool) { foreach ($po in $profileOwned) { [void]$presetLauncherKeys.Add($po) } }
    $presetGameKeys = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $launcherValues = @{}
    $bundledCount = 0
    $profSnap = $null
    foreach ($bn in $bundledPresets) {
        $pf = Resolve-PresetFile $BinDir $RootDir $bn
        if (-not (Test-Path -LiteralPath $pf)) { continue }
        $bundledCount++
        $snap = Read-PresetSnapshot $pf
        if ($bn -eq $ProfileName) { $profSnap = $snap }
        $seenInFile = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
        foreach ($l in $snap.Lines) {
            $t = ($l -replace '^\s*;.*$', '').Trim()
            if ($t -cnotmatch '^([A-Za-z0-9_.*]+)\s*=\s*(.*?)\s*$') { continue }
            $k = $Matches[1]; $lv = $Matches[2].ToLowerInvariant()
            if ($k -eq 'launcher.*' -or $k -eq 'game.*' -or $k -like 'bindings.*' -or $k -eq 'launcher._console') { continue }
            if ($k -like 'launcher.*') {
                $lk = $k.Substring(9)
                [void]$presetLauncherKeys.Add($lk)
                if (-not $launcherValues.ContainsKey($lk)) { $launcherValues[$lk] = [System.Collections.Generic.List[string]]::new() }
                if ($seenInFile.Add($lk)) { $launcherValues[$lk].Add($lv) } else { $launcherValues[$lk][$launcherValues[$lk].Count - 1] = $lv }
            }
            else { [void]$presetGameKeys.Add($k) }
        }
    }
    if (-not $profSnap) { $profSnap = Read-PresetSnapshot $profFile }
    $userKept = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($lk in $launcherValues.Keys) {
        $vals = $launcherValues[$lk]
        if (-not $IsTool -and $lk -notin $profileOwned -and $FromIni.Contains($lk) -and $bundledCount -ge 2 -and $vals.Count -eq $bundledCount -and @($vals | Select-Object -Unique).Count -eq 1) { [void]$userKept.Add($lk) }
    }
    # On a restored automatic profile, preserve any explicit non-default user
    # edit in options.ini (such as ui_half = default or kept_textures = 512) instead
    # of clobbering it back to the auto-selected profile's value.
    if (-not $IsTool -and $StartupSource -eq 'persisted-auto') {
        foreach ($po in $profileOwned) {
            if ($FromIni.Contains($po) -and $Opt.ContainsKey($po) -and $Spec.Contains($po) -and $Opt[$po] -ne $Spec[$po][0]) {
                [void]$userKept.Add($po)
            }
        }
    }
    $tmplPath = Join-Path $BinDir 'settings-template.ini'
    if (-not (Test-Path -LiteralPath $tmplPath)) { $tmplPath = Get-GameSettingsTemplate }
    $tmplDefaults = @{}
    foreach ($tr in (Read-GameSettingsFile $tmplPath)) { $tmplDefaults[$tr.Key] = $tr.Value }
    $profGame = [ordered]@{}
    foreach ($gk in $presetGameKeys) {
        if ($tmplDefaults.ContainsKey($gk)) { $profGame[$gk] = $tmplDefaults[$gk] }
    }
    $requestedResolution = $Opt['resolution']
    if ($FromIni.Contains('resolution') -and $requestedResolution -eq 'monitor') { [void]$userKept.Add('resolution') }
    foreach ($ok in $presetLauncherKeys) {
        if ($userKept.Contains($ok)) { continue }
        if ($Opt.ContainsKey($ok) -and $Spec.Contains($ok)) { $Opt[$ok] = $Spec[$ok][0] }
    }
    $seriesSOut = $InitialSeriesS
    $profResolution = $null
    $profLauncherVals = @{}
    foreach ($pline in $profSnap.Lines) {
        $pt = ($pline -replace '^\s*;.*$', '').Trim()
        if ($pt -cnotmatch '^([A-Za-z0-9_.*]+)\s*=\s*(.*?)\s*$') { continue }
        $pk = $Matches[1]; $pv = $Matches[2]
        if ($pk -eq 'launcher.*' -or $pk -eq 'game.*' -or $pk -like 'bindings.*') { continue }
        if ($pk -eq 'launcher._console') {
            if ($pv -eq 's') { $seriesSOut = $true } else { $seriesSOut = $false }
        } elseif ($pk -like 'launcher.*') {
            $ok = $pk.Substring(9)
            $profLauncherVals[$ok] = $pv
            if ($Opt.ContainsKey($ok) -and -not $userKept.Contains($ok)) { $Opt[$ok] = $pv }
            if ($ok -eq 'resolution') { $profResolution = $pv }
        } else {
            $profGame[$pk] = $pv
        }
    }
    if ($profResolution -eq 'monitor' -and $FromIni.Contains('resolution') -and $requestedResolution -match '^\d+x\d+$') {
        $Opt['resolution'] = $requestedResolution
        [void]$userKept.Add('resolution')
    }
    $keptMessages = [System.Collections.Generic.List[string]]::new()
    foreach ($ok in $userKept) {
        $profVal = if ($profLauncherVals.ContainsKey($ok)) { $profLauncherVals[$ok] }
            elseif ($launcherValues.ContainsKey($ok) -and $launcherValues[$ok].Count -gt 0) { $launcherValues[$ok][0] }
            elseif ($Spec.Contains($ok)) { $Spec[$ok][0] }
            else { $null }
        if ($null -ne $profVal -and $Opt.ContainsKey($ok) -and $Opt[$ok] -ne $profVal) {
            $keptMessages.Add("options.ini: $ok = $($Opt[$ok]) kept over the profile's $profVal")
        }
    }
    [pscustomobject]@{
        ProfileFile       = $profFile
        ProfileSnap       = $profSnap
        SeriesS           = $seriesSOut
        ProfileGame       = $profGame
        ProfileResolution = $profResolution
        UserKept          = $userKept
        KeptMessages      = [string[]]$keptMessages.ToArray()
    }
}

function Get-PrimaryRenderAdapter([int64]$OverrideVram = -1) {
    $bestName = ''
    $bestVram = [int64]0
    $bestDeviceId = ''
    try {
        foreach ($k in @(Get-ChildItem 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}' -ErrorAction SilentlyContinue)) {
            $gp = Get-ItemProperty -LiteralPath $k.PSPath -ErrorAction SilentlyContinue
            if (-not $gp) { continue }
            $desc = if ($gp.DriverDesc) { [string]$gp.DriverDesc } else { '' }
            if ($desc -and $desc -match 'Basic|Virtual|Remote') { continue }
            $mb = if ($gp.'HardwareInformation.qwMemorySize') { [int64]($gp.'HardwareInformation.qwMemorySize' / 1MB) } else { [int64]0 }
            $devId = if ($gp.MatchingDeviceId) { [string]$gp.MatchingDeviceId } else { '' }
            if ($mb -gt $bestVram -or ($mb -eq $bestVram -and -not $bestName -and $desc)) {
                $bestVram = $mb
                $bestName = $desc
                $bestDeviceId = $devId
            }
        }
    } catch { }
    if (-not $bestName -and -not $onLinux -and (Get-Command Get-Gpus -ErrorAction SilentlyContinue)) {
        try {
            $gpus = @(Get-Gpus)
            $nv = @($gpus | Where-Object { $_.Name -match 'NVIDIA' } | Select-Object -First 1)
            if ($nv.Count -gt 0) {
                $bestName = [string]$nv[0].Name
                $bestDeviceId = if ($nv[0].PNPDeviceID) { [string]$nv[0].PNPDeviceID } else { '' }
            } elseif ($gpus.Count -gt 0) {
                $bestName = [string]$gpus[0].Name
                $bestDeviceId = if ($gpus[0].PNPDeviceID) { [string]$gpus[0].PNPDeviceID } else { '' }
            }
        } catch { }
    }
    if ($OverrideVram -ge 0) { $bestVram = $OverrideVram }
    [pscustomobject]@{ Name = $bestName; VramMb = [int64]$bestVram; DeviceId = $bestDeviceId }
}

function Test-AmdAdapter([string]$AdapterName, [string]$DeviceId = '') {
    if ($DeviceId -and $DeviceId -imatch '\bVEN_1002\b') { return $true }
    if ($AdapterName -and $AdapterName -imatch '\b(AMD|ATI)\b|\bRadeon\b') { return $true }
    return $false
}

function Apply-AdapterRuntimeDefaults($Defaults, $Adapter) {
    if (-not $Defaults) { return }
    if ($Adapter -and (Test-AmdAdapter ([string]$Adapter.Name) ([string]$Adapter.DeviceId))) {
        $Defaults['VELO_RT_OWN_COMPACTION'] = '0'
    } elseif (-not $Adapter -or ($Adapter.DeviceId -notmatch '\bVEN_[0-9A-F]{4}\b' -and $Adapter.Name -notmatch '\b(NVIDIA|Intel)\b')) {
        $Defaults['VELO_RT_OWN_COMPACTION'] = $null
    }
}

function Get-DetectedVramMb([int64]$Override = -1) {
    return (Get-PrimaryRenderAdapter $Override).VramMb
}

function Get-HostRamMb([int64]$Override, [bool]$OnLinux) {
    if ($Override -ge 0) { return $Override }
    if (-not $OnLinux) {
        try {
            $osMem = Get-CimInstance Win32_OperatingSystem -Property TotalVisibleMemorySize -ErrorAction Stop
            if ($osMem) { return [int64][Math]::Floor($osMem.TotalVisibleMemorySize / 1024.0) }
        } catch { }
    }
    return 0
}

function Apply-MemoryRuntimeDefaults($Defaults, $Options, [int64]$RamMb) {
    if ($Options['low_memory'] -eq 'on') {
        $Defaults['VELO_PREWARM_TIER'] = 'essential'
        $Defaults['VELO_KEEP_DRAWN_PIPELINES'] = '1'
        $Defaults['VELO_KEEP_LASTING_PIPELINES'] = '0'
        $Defaults['VELO_SHED_DXIL'] = '1'
        $Defaults['VELO_INFLATE_CACHE_MB'] = '0'
        $Defaults['VELO_TEX_UPLOAD_BOUND_MB'] = '64'
        $Defaults['VELO_COPY_SLABS_MB'] = '64'
        $Defaults['VELO_WC_KEEP'] = '16'
        return
    }
    if (($RamMb -gt 0 -and $RamMb -le 32768) -or $Options['pipeline_hold'] -eq 'drawn') {
        $Defaults['VELO_KEEP_LASTING_PIPELINES'] = '0'
    }
    if ($RamMb -ge 22528 -and $RamMb -le 32768) {
        $Defaults['VELO_INFLATE_CACHE_MB'] = '192'
    }
}

function Get-MemoryModeSummary($Options) {
    $mode = if ($Options['low_memory'] -eq 'on') { 'Low RAM' } else { 'Auto' }
    $names = @('VELO_PREWARM_TIER', 'VELO_KEEP_DRAWN_PIPELINES', 'VELO_KEEP_LASTING_PIPELINES', 'VELO_SHED_DXIL',
        'VELO_INFLATE_CACHE_MB', 'VELO_TEX_UPLOAD_BOUND_MB', 'VELO_COPY_SLABS_MB', 'VELO_WC_KEEP', 'MIMALLOC_PURGE_DELAY')
    $values = foreach ($name in $names) {
        $value = [Environment]::GetEnvironmentVariable($name)
        "$name=$(if ($value) { $value } else { 'engine default' })"
    }
    "memory mode: $mode ($($values -join ', '))"
}

$primaryAdapter = Get-PrimaryRenderAdapter $OverrideVramMb
$gpuVramMb = $primaryAdapter.VramMb
$savedPresetName = ''
if (Test-Path -LiteralPath $savedProfStampPath) {
    try {
        $line0 = ([string](Get-Content -LiteralPath $savedProfStampPath -TotalCount 1)).Trim()
        if ($line0) { $savedPresetName = ($line0 -split "`t", 2)[0].Trim() }
    } catch { }
}
$savedAutoPresetName = ''
if (Test-Path -LiteralPath $autoProfStampPath) {
    try {
        $savedAutoPresetName = ([string](Get-Content -LiteralPath $autoProfStampPath -TotalCount 1)).Trim()
    } catch { }
}
$optionsPristine = Test-ProfileOptionsPristine $opt $spec
$isFreshInstall = $gameIniPristineBeforeLaunch -and (-not $hadProfStampBeforeLaunch) -and $optionsPristine
$startupProfile = Resolve-StartupProfile $Profile ([bool]$SeriesS) ([bool]$tool) $isFreshInstall $savedAutoPresetName $savedPresetName $gpuVramMb ([bool]$NoAutoPreset)
if ($startupProfile.ClearAuto -and (Test-Path -LiteralPath $autoProfStampPath)) {
    try { Remove-Item -LiteralPath $autoProfStampPath -Force -ErrorAction SilentlyContinue } catch { }
}
if ($startupProfile.Source -eq 'first-run-auto') {
    $Profile = $startupProfile.Profile
    Write-Host "First-run preset auto-pick: $gpuVramMb MiB VRAM -> $Profile"
} elseif ($startupProfile.Source -eq 'persisted-auto') {
    $Profile = $startupProfile.Profile
    Write-Host "Persisted auto-pick profile active: $Profile"
}

if ($Profile) {
    $appliedProf = Apply-LaunchProfileOptions $Profile $bin $here ([bool]$tool) $startupProfile.Source $opt $spec $fromIni ([bool]$SeriesS)
    if ($appliedProf) {
        $profFile = $appliedProf.ProfileFile
        $profSnap = $appliedProf.ProfileSnap
        $SeriesS = $appliedProf.SeriesS
        $profGame = $appliedProf.ProfileGame
        $profResolution = $appliedProf.ProfileResolution
        foreach ($km in $appliedProf.KeptMessages) { Write-Host $km }
        $profileApplied = $false
        if ($profGame.Count -gt 0) {
            try {
                if ($tool) {
                    Write-GameSettings $gameIniPath $profGame
                } else {
                    if ($startupProfile.Source -ne 'persisted-auto') {
                        Apply-ProfileGameSettings $gameIniPath $profGame "$Profile $($profSnap.Hash)"
                    }
                    $profileApplied = $true
                    if (-not $appliedProf.UserKept.Contains('resolution') -and $profResolution -and $opt['resolution'] -eq $profResolution) {
                        $savedResolution = Get-GameSettingValue (Read-GameSettingsFile $gameIniPath) 'resolution'
                        if ($profResolution -ne 'monitor' -or $savedResolution -match '^\d+x\d+$') { $opt['resolution'] = 'default' }
                    }
                }
            } catch { Write-Warning "Could not apply profile settings ($($_.Exception.Message))" }
        }
        if ($startupProfile.PersistAuto -and $profileApplied) {
            try {
                New-Item -ItemType Directory -Force (Split-Path -Parent $autoProfStampPath) | Out-Null
                Set-Content -LiteralPath $autoProfStampPath -Value $Profile -Encoding ascii
            } catch { }
        }
        Write-Host "Profile selected: $Profile (console: $(if ($SeriesS) { 'series-s' } else { 'series-x' }))"
    }
}
if (-not $tool -and -not $Profile) {
    # The setup wizard can write a pristine settings file before Play.
    $replaceDefaultKeys = if ($isFreshInstall) { @('frame_rate') }
    Seed-GameSettings $gameIniPath ([ordered]@{ frame_rate = 'unlimited'; desired_fps = '30'; upscaler_mode = 'balanced' }) -ReplaceDefaultKeys $replaceDefaultKeys
}

# Intel XeSS frame generation: Intel's own SDK release, fetched once into bin\xess when xess_fg asks for it
# (pinned and checked against its SHA-256) where the package has no bin\xess (release packages ship it). Only
# its two DLLs and the licence.
$XessUrl = 'https://github.com/intel/xess/releases/download/v3.0.2/XeSS_SDK_3.0.2.zip'
$XessSha = '88B8A373F30E33F3558A77A93E634F11B8132FC3047EA1A8EDEEAD32B8471990'
function Get-Xess {
    $dir = Join-Path $bin 'xess'
    if ((Test-Path (Join-Path $dir 'libxess_fg.dll')) -and (Test-Path (Join-Path $dir 'libxell.dll'))) { return $true }
    $tmp = Join-Path $env:TEMP "velo-xess-$(Get-Random)"
    try {
        New-Item -ItemType Directory -Force $tmp, $dir | Out-Null
        $zip = Join-Path $tmp 'xess.zip'
        Write-Host "Intel XeSS: downloading Intel's SDK once (77 MB) from github.com/intel/xess ..."
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        $ProgressPreference = 'SilentlyContinue'
        Invoke-WebRequest $XessUrl -OutFile $zip -UseBasicParsing -TimeoutSec 900
        if ((Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash -ne $XessSha) { throw 'the download is not Intel''s file (hash mismatch)' }
        Expand-Archive -LiteralPath $zip -DestinationPath (Join-Path $tmp 'x')
        foreach ($f in 'libxess_fg.dll', 'libxell.dll') { Copy-Item -LiteralPath (Join-Path $tmp "x\bin\$f") $dir -Force }
        Copy-Item -LiteralPath (Join-Path $tmp 'x\LICENSE.txt') (Join-Path $dir 'LICENSE-XeSS.txt') -Force
        $true
    } catch {
        Write-Host "Intel XeSS: not downloaded ($($_.Exception.Message)); this run uses the frame generation of F10."
        $false
    } finally { if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue } }
}
$xess = $opt['xess_fg'] -ne 'off' -and (Get-Xess)

# The output size. "monitor": the primary monitor's own size, in real pixels (not scaled by Windows' text size).
$resolution = $opt['resolution']
if ($resolution -eq 'monitor' -and $onLinux) {
    # linux/run.sh measures the screen (xrandr / wlr-randr) into VELO_LINUX_SCREEN.
    $resolution = if ($env:VELO_LINUX_SCREEN -match '^\d+x\d+$') { $env:VELO_LINUX_SCREEN } else { 'default' }
    Write-Host "resolution: $resolution (the screen, as linux/run.sh measured it)"
} elseif ($resolution -eq 'monitor') {
    try {
        Add-Type -Namespace VeloLaunch -Name Dpi -MemberDefinition '[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();'
        [void][VeloLaunch.Dpi]::SetProcessDPIAware()
        Add-Type -AssemblyName System.Windows.Forms
        # The monitor chosen in the launcher (Display tab), else the primary one.
        $screen = [System.Windows.Forms.Screen]::PrimaryScreen
        $all = [System.Windows.Forms.Screen]::AllScreens
        if ($opt['monitor'] -match '^[1-9]$' -and [int]$opt['monitor'] -le $all.Count) { $screen = $all[[int]$opt['monitor'] - 1] }
        elseif ($opt['monitor'] -ne 'primary') { $found = $all | Where-Object { $_.DeviceName -ieq $opt['monitor'] } | Select-Object -First 1; if ($found) { $screen = $found } }
        $b = $screen.Bounds
        $resolution = "$($b.Width)x$($b.Height)"
        Write-Host "resolution: $resolution, the monitor's own (launcher: Output resolution from = This monitor)"
    } catch { $resolution = 'default' }
}
# Clamp 16:10 monitor sizes to their largest inscribed 16:9 mode so the engine accepts them cleanly.
$clamp16x10 = @{
    '1920x1200' = '1920x1080'
    '2560x1600' = '2560x1440'
    '2880x1800' = '2560x1440'
    '3840x2400' = '3840x2160'
}
if ($clamp16x10.ContainsKey($resolution)) {
    $clamped = $clamp16x10[$resolution]
    Write-Host "resolution: 16:10 $resolution clamped to inscribed 16:9 $clamped"
    $resolution = $clamped
}
# The title's own sizes; supported ultrawides (including 2560x1080) run on Series X only.
$listed = @('3840x2160', '2560x1440', '1920x1080', '1664x936', '1280x720')
if ($resolution -in $listed) {
    try { Seed-GameSettings $gameIniPath ([ordered]@{ resolution = $resolution }) -ReplaceDefaultKeys @('resolution') }
    catch { Write-Verbose "Could not seed resolution ($($_.Exception.Message))" }
    $opt['resolution'] = 'default'
    $resolution = 'default'
} elseif ($resolution -ne 'default') {
    if ($SeriesS) {
        Write-Host "resolution: $resolution needs the Xbox Series X (series-x.cmd); this run keeps the game's setting"
        $resolution = 'default'
    } else {
        $w, $h = $resolution -split 'x' | ForEach-Object { [double]$_ }
        Write-Host ("resolution: {0} ({1:N2}:1); the interface stays 16:9 in the middle" -f $resolution, ($w / $h))
    }
}

# Preserve explicit runtime overrides across the shell reset. Diagnostics also
# keeps its timing, device-removed data and shader names switches.
$runtimeDefaults = [ordered]@{
    VELO_RT_OWN_COMPACTION = '1'
    VELO_TABLE_MEMO = '1'
    VELO_BUDGET_ZERO_AT_CLOSE = '1'
    VELO_DEEP_BARRIERS = '0'
    VELO_DISCARD_ZERO = 'auto'
    VELO_GUEST_LARGE_PAGES = 'auto'
    VELO_PLANE_MAIN_HEAP = '1'
    VELO_W4_GUEST_READ_FAST = '1'
    VELO_W4_STAGE_ELIDE = '1'
    VELO_W4_PLACED_SRV_CACHE = '1'
    VELO_COPY_MEMO = '0'
    VELO_SENDPREP = '0'
    VELO_PACKFILE_CACHE = '1'
    VELO_CARD_CLOCK = '0'
    VELO_XMEM_LAZY_COMMIT = '1'
    VELO_DEFERRED_DRAIN = '1'
    VELO_PREWARM_TIER = 'full'
    VELO_KEEP_DRAWN_PIPELINES = '1'
    VELO_KEEP_LASTING_PIPELINES = '1'
    VELO_SHADER_DENSE_USER_DATA = '1'
    # Rust finds the optional JSON beside the game and enables compiled-in tuning when unset.
    VELO_SHADER_TUNE_JSON = $null
    VELO_S3_FAST_CLEAR = '1'
    VELO_V2_DESC_FAST = '1'
    VELO_V2_BIND_DEDUP = '1'
    VELO_V2_NARROW_RT_BARRIERS = '1'
    VELO_V2_ALLOC_RECYCLE = '1'
    VELO_JOINWAKE_5DF640 = '1'
    VELO_JOIN_WAKE = '1'
    VELO_MAIN_PRIO = '1'
    VELO_SMT_POLICY = 'prio'
    VELO_SUBRENDER_UNLOCK_WAKE = '1'
    VELO_BOOST_CAP = '1'
    VELO_PHASE_AWARE_SPIN = '1'
    VELO_SYSDEP_EXACT_WAKE = '1'
    VELO_SYSDEP_LINKED_RECHECK = '1'
    VELO_FIX_BOUND_SPLIT_RENDER_RES = '0'
    VELO_BUFFER_SEQ_ISOLATE = '1'
    VELO_TEXEVENTS_OURS_ASYNC = '1'
    VELO_MIPS_FAST_EMPTY_DRAIN = '1'
    VELO_GPU_UNTILE_SW4KB = '0'
    VELO_HOST_BOUNDED_REAP = '1'
    VELO_REGIONS_SEQLOCK = '1'
    VELO_WCDEMAND_FAST = '1'
    VELO_HOST_OFFLOCK_PREP = '0'
    VELO_SUBMIT_PHASE_CLOCKS = '0'
    VELO_RECOMP_TUPDATE_OPT = '0'
    VELO_TUPDATE_JOB_TRACE = '0'
    VELO_SLOW_SUBMIT_MS = $null
    VELO_CS_SPIN_FLOOR = $null
    VELO_SUBRENDER_WORKERS = $null
    VELO_RECORDER_WORKERS = $null
    VELO_SUBRENDER_CAP = $null
    VELO_DSTORAGE_FAST_EMPTY_PROBE = '1'
    VELO_DSTORAGE_SKIP_EMPTY_WAKE = '1'
    VELO_DRAW_BORROW_FED = '1'
    VELO_READONLY_EXTENT_CACHE = '0'
    VELO_DSTORAGE_LOW_IO_PRIO = '1'
    VELO_NATIVE_FENCE_WAIT = '0'
    VELO_FILL_AT_CLOSE = '0'
    VELO_PSO_IDLE_HYDRATE = '1'
    VELO_LIGHTING_SPLIT_4WAY = $null
    VELO_INFLATE_CACHE_MB = $null
    VELO_SHED_DXIL = $null
    VELO_TEX_UPLOAD_BOUND_MB = $null
    VELO_COPY_SLABS_MB = $null
    VELO_WC_KEEP = $null
    VELO_ASYNC_RESIDENT = $null
    VELO_RAM_TRIM = $null
    VELO_STACKS_AT_KILL = $null
    VELO_TITLE_WATCHDOG = $null
    VELO_FIXUP_MISS_REPORT = $null
}
$hostRamMb = Get-HostRamMb $OverrideRamMb $onLinux
Apply-MemoryRuntimeDefaults $runtimeDefaults $opt $hostRamMb
$keptForDiag = @{}
if ($Build -eq 'diag') {
    # (and the pass recorder's: record-run.cmd)
    # (VELO_RT_SUN_ABOVE_LOW: the launcher's denoiser recording lets the ray-traced sun shadows above Low.)
    $names = @('VELO_GPU_TIMING', 'VELO_GPU_TIMING_TOP', 'VELO_D3D12_DRED', 'VELO_SHADER_NAMES', 'VELO_RT_SUN_ABOVE_LOW', 'VELO_RT_LOCAL_SHADOWS_ABOVE_RETAIL', 'VELO_SOFT_SHADOWS_ABOVE_LOW', 'VELO_CAPTURE', 'VELO_DUMP_TARGETS', 'VELO_CAPTURE_FRAMES') + @(Get-ChildItem env:VELO_RECORD* | ForEach-Object Name)
    foreach ($k in $names) {
        $v = [Environment]::GetEnvironmentVariable($k)
        if ($v) { $keptForDiag[$k] = $v }
    }
}
$presetCacheDir = [string]$env:VELO_CACHE_DIR
$coresFromShell = $env:VELO_CORES
Get-ChildItem env:VELO_* | Where-Object {
    $_.Name -notin $runtimeDefaults.Keys -and $_.Name -notin @(
        'VELO_HDR_VIGNETTE', 'VELO_CONTROLS', 'VELO_OWNED', 'VELO_FRAME_PACING', 'VELO_FRAME_PACING_FPS', 'VELO_FRAME_CAP', 'VELO_CORES',
        'VELO_MIXED_INPUT', 'VELO_DOF', 'VELO_SKIP_PIPELINES', 'VELO_RECOMP', 'VELO_TTAS_SPINFIX', 'VELO_TTAS_SPIN_CAP', 'VELO_TEXTURE_BIAS', 'VELO_HDR_SHOTS', 'VELO_HDR',
        'VELO_HDR_AUTO', 'VELO_HDR_PAPER_WHITE', 'VELO_HDR_MAX_NITS', 'VELO_HDR_TONEMAP',
        'VELO_MFG_UNLOCKER', 'VELO_MFG_UNLOCKER_DLL', 'VELO_FRAME_GENERATOR', 'VELO_FG_BACKEND', 'VELO_FG_CAMERA',
        'VELO_RESOLUTION', 'VELO_DLSS_RR_SCALE',
        'VELO_AUDIO_LOGICAL_CAP', 'VELO_AUDIO_MIXER_DEMOTE', 'VELO_AUDIO_PACER_HIRES', 'VELO_AUDIO_PRIO',
        'VELO_AUDIO_SPATIAL_PCM', 'VELO_AUDIO_TIMING', 'VELO_AUDIO_TELEMETRY', 'VELO_PAD_PARTIAL_TRIGGER',
        'VELO_SHADER_REPLACE',
        'VELO_RR_DENOISER', 'VELO_DLSS_JITTER_32', 'VELO_SECONDARY_MIP_BIAS', 'VELO_ALLOW_TREE_TESSELLATION',
        'VELO_BIND_PLAN', 'VELO_FRAME_RING_PAGES', 'VELO_FRAME_RING_PAGE_KB', 'VELO_DSP_SILENCE_SKIP',
        'VELO_DSP_FAST', 'VELO_SAFECOPY_VEX128',
        'VELO_DESC_BATCH_32', 'VELO_CONST_RAW_SRV_CACHE', 'VELO_PLACED_WORDS_FAST', 'VELO_DSTORAGE_ZLIB_PERSIST',
        'VELO_ASYNC_PRELUDE_SPLIT', 'VELO_DSTORAGE_ZLIB_CAP_MB', 'VELO_KEEP_MIN_FREE_MB', 'VELO_DESC_WAIT_ON_ADDR',
        'VELO_RT_NVAPI_NATIVE', 'VELO_RT_NVAPI_ELIDE_COPIES', 'VELO_RR_RT_BLEND',
        'VELO_DXCACHE_PROBE', 'VELO_OWNED_SLAB', 'VELO_BATCH_REMAKE', 'VELO_PLACED_BUFFER_FAST',
        'VELO_STORE_PROVENANCE', 'VELO_TUPDATE_HLE', 'VELO_SYSDEP_WAIT_MODE', 'VELO_SYSDEP_SPIN_ITERS', 'VELO_ACHIEVEMENTS', 'VELO_OPT_FENCE_WAIT',
        'VELO_DSTORAGE_STAGING_MB', 'VELO_TABLE_REUSE_V3', 'VELO_ASYNC_GAMESAVE',
        'VELO_CARD_SUBHEAPS', 'VELO_OWNED_SLAB_BUDGET', 'VELO_TEXEVENT_THREADS', 'VELO_REBAR_UPLOADED',
        'VELO_BIND_SPARE_TRIM',
        'VELO_RR_HIT_FILTER', 'VELO_RR_HIT_SOURCE', 'VELO_DLSS_RR_MASK', 'VELO_RR_SANITIZE_COLOR',
        'VELO_RR_PRESET', 'VELO_DLSS_RR_PRESET', 'VELO_RR_CAMERA_RH', 'VELO_AIM_VIGNETTE', 'VELO_WEATHER_FIX', 'VELO_WEATHER', 'VELO_WEATHER_VARIANCE', 'VELO_RAIN_FIX',
        'VELO_ALLOW_LOW_NV_HEAP', 'VELO_SKIP_NV_PROFILE_PROMPT', 'VELO_PIPELINE_CACHE_DIR', 'VELO_SHADER_CERT'
    )
} | ForEach-Object { Remove-Item "env:$($_.Name)" }
foreach ($k in $keptForDiag.Keys) { Set-Item -LiteralPath "env:$k" -Value $keptForDiag[$k]; Write-Host "diagnostics: $k = $($keptForDiag[$k]) (from the shell)" }
# Keep a preset cache directory, otherwise select the shared v0.6.0 cache or this install's fallback.
$env:VELO_CACHE_DIR = Join-Path $here 'cache-v06'
if ($presetCacheDir) { $env:VELO_CACHE_DIR = $presetCacheDir }
if (Test-Path -LiteralPath (Join-Path $bin 'tracks.ps1')) {
    try {
        . (Join-Path $bin 'tracks.ps1')
        $cacheDir, $cacheWhy = Get-SharedCache $here $presetCacheDir
        if (-not $presetCacheDir) { $cacheDir, $cacheWhy = Select-RunCache (Join-Path $here 'cache-v06') $cacheDir $cacheWhy }
        $env:VELO_CACHE_DIR = $cacheDir
        Write-Host "shader cache: $cacheWhy"
        # Pipeline lists asked for once (cache\pipelines\seed-from.txt: another install's cache\pipelines folder):
        # its creations of earlier runs taken over where this one has fewer (Copy-PipelineLists), then forgotten.
        $seed = Join-Path $cacheDir 'pipelines\seed-from.txt'
        if (Test-Path -LiteralPath $seed) {
            $from = (Get-Content -LiteralPath $seed -TotalCount 1).Trim()
            if ($from -and (Test-Path -LiteralPath $from)) { foreach ($l in @(Copy-PipelineLists $from (Join-Path $cacheDir 'pipelines'))) { Write-Host $l } }
            Remove-Item -LiteralPath $seed -Force -ErrorAction SilentlyContinue
        }
    } catch { Write-Host "shader cache: its own (tracks not read: $($_.Exception.Message))" }
}
$env:VELO_DATA_DIR = Join-Path $dataRoot 'data'
$env:VELO_DLSS_PATH = Join-Path $bin 'dlss'
$env:VELO_FSR_PATH = Join-Path $bin 'fsr'
$env:VELO_SDL_PATH = $bin
$slDir = Join-Path $bin 'streamline'
if (Test-Path -LiteralPath (Join-Path $slDir 'sl.interposer.dll') -PathType Leaf) { $env:VELO_STREAMLINE_DIR = $slDir }

# Runtime defaults
# env.ini takes precedence.
# VELO_GFX_UNIFIED_ROOT, VELO_GFX_STATIC_SAMPLER_ROOT, VELO_GFX_ULDC_S3, VELO_CS_S23_SINGLE_BANK,
# VELO_CS_SINGLE_ROOT, VELO_FLM3, VELO_SHADER_D2 and VELO_W32_PRESSURE_HOIST use the engine ON defaults.
# The engine also defaults VELO_SMT_POLICY to prio and VELO_HEAPFEED_FAST_COPY to 0.
$env:VELO_DXCACHE_WS_TRIM = 'once'
$env:VELO_DXCACHE_MAX_AGE_S = '95'
$env:VELO_REPLACE_SIG_GUARD = '1'
$env:VELO_PROMO_FAST_USE_AT = '1'
$env:VELO_DESC_READ_YIELD = '1'
# VELO_TTAS_SPIN_CAP defaults in the engine (1024 AMD/non-hybrid, 512 Intel hybrid/12th+ gen).
Apply-AdapterRuntimeDefaults $runtimeDefaults $primaryAdapter
$mainPrioFromShell = [bool]$env:VELO_MAIN_PRIO
foreach ($key in $runtimeDefaults.Keys) {
    if ($null -ne $runtimeDefaults[$key] -and -not [Environment]::GetEnvironmentVariable($key)) {
        Set-Item -LiteralPath "env:$key" -Value $runtimeDefaults[$key]
    }
}
$env:VELO_SWAPCHAIN_BUFFERS = '3'
$env:VELO_HELD_LATELY_64 = '1'
$env:VELO_SINGLE_READ_STAND = '1'
$env:VELO_XMA_SIMD = '1'
# Subrender worker scaling: on hybrid CPUs, size from physical P-cores / P-LPs so
# HIGHEST-priority recording workers do not spill onto slower E-cores or LP-E cores:
# <=6P -> 5, 8P no-HT (Arrow Lake 265/275HX/285K) -> 6, >=8P with HT (16+ P-LPs) -> 8.
# Uniform non-hybrid CPUs keep the exact logical-CPU rule (<=12 -> 5, 13-15 -> 6, 16+ -> 8).
function Resolve-SubrenderWorkers([int]$logicalProcessors, [string]$threadsAuto, [int]$pCores = 0, [int]$pLogicalProcessors = 0, [bool]$isHybrid = $false) {
    if ($threadsAuto -eq 'off') { return '8' }
    if ($isHybrid -and $pCores -gt 0) {
        if ($pCores -le 6) { return '5' }
        if ($pCores -ge 10 -or ($pCores -ge 8 -and $pLogicalProcessors -ge 16)) { return '8' }
        return '6'
    }
    if ($logicalProcessors -le 12) { return '5' }
    if ($logicalProcessors -lt 16) { return '6' }
    return '8'
}

function Resolve-MimallocPurgeDelay([int64]$RamMb, [string]$Existing, [bool]$LowMemory = $false) {
    if ($Existing -and $Existing.Trim().Length -gt 0) { return $Existing.Trim() }
    if ($LowMemory -or ($RamMb -gt 0 -and $RamMb -le 16384)) { return '10' }
    return ''
}

function Resolve-DstorageCacheGb([double]$FreeDiskGb, [string]$Existing, [int]$TightThresholdGb = 64) {
    if ($Existing -and $Existing.Trim().Length -gt 0) { return $Existing.Trim() }
    # Only apply a disk-space cap when free space on the cache drive is actually tight (<64 GiB).
    if ($FreeDiskGb -lt 0 -or $FreeDiskGb -ge $TightThresholdGb) { return '' }
    return [string]([Math]::Max(0, [int][Math]::Floor($FreeDiskGb - 10)))
}

function Resolve-FrameGeneratorGuard([string]$GpuName, [string]$FrameGen, [string]$FrameGenerator, [string]$ExistingEnv, [bool]$MfgUnlocked = $false) {
    if ($ExistingEnv -and $ExistingEnv.Trim().Length -gt 0) { return $ExistingEnv.Trim() }
    $fg = if ($FrameGen) { $FrameGen.Trim().ToLowerInvariant() } else { '' }
    $gen = if ($FrameGenerator) { $FrameGenerator.Trim().ToLowerInvariant() } else { '' }
    # Only the automatic generator can fall back to MVFG on RTX 20/30 (#101).
    if ($MfgUnlocked -or $gen -notin '', 'default') { return '' }
    if ($GpuName -match 'GeForce RTX\s*(20|30)\d\d' -and $fg -match '^[3-6]x$') {
        return 'mvfg'
    }
    return ''
}
function Get-MenuMfgUnlocker([string]$SettingsPath) {
    if (-not $SettingsPath) { return '' }
    $value = ''
    try {
        foreach ($line in [IO.File]::ReadAllLines((Join-Path (Split-Path -Parent $SettingsPath) 'menu_style.ini'))) {
            if ($line -cmatch '^\s*mfg_unlocker\s*=\s*(.*?)\s*$' -and $Matches[1]) { $value = $Matches[1] }
        }
    } catch { }
    if ($value -in '0', '1') { return $value }
    return ''
}
function Get-GameFrameGenSettings([string]$SettingsPath) {
    $fg = ''
    $gen = ''
    try {
        foreach ($row in (Read-GameSettingsFile $SettingsPath)) {
            if ($row.Key -eq 'frame_generation') { $fg = ([string]$row.Value -replace '[;#].*$', '').Trim() }
            if ($row.Key -eq 'frame_generator') { $gen = ([string]$row.Value -replace '[;#].*$', '').Trim() }
        }
    } catch { }
    [pscustomobject]@{ FrameGeneration = $fg; FrameGenerator = $gen }
}
function Get-ChosenFrameGenerator([string]$SettingsPath) {
    $named = ([string]$env:VELO_FRAME_GENERATOR).Trim()
    if ($named) { return $named }
    (Get-GameFrameGenSettings $SettingsPath).FrameGenerator
}
# Shared-mode WASAPI audio buffer floor (VELO_AUDIO_DEVICE_MS).
function Resolve-AudioDeviceMs([string]$setting) {
    if (-not $setting) { return '' }
    switch ($setting.Trim().ToLowerInvariant()) {
        'default' { return '' }
        'off'     { return '' }
        '0'       { return '' }
        'low'     { return '40' }
        'medium'  { return '80' }
        'high'    { return '120' }
        default {
            if ($setting.Trim() -match '^\d+$') {
                $ms = [Math]::Min([int]$setting.Trim(), 200)
                if ($ms -gt 0) { return [string]$ms }
            }
            return ''
        }
    }
}
$logicalCpus = if ($OverrideLogicalProcessors -gt 0) { $OverrideLogicalProcessors } else { [Environment]::ProcessorCount }
$audioDeviceMs = Resolve-AudioDeviceMs $opt['audio_buffer']
if ($audioDeviceMs -and -not $env:VELO_AUDIO_DEVICE_MS) { $env:VELO_AUDIO_DEVICE_MS = $audioDeviceMs }
if ($opt['audio_priority'] -eq 'off' -and -not $env:VELO_AUDIO_PRIORITY) { $env:VELO_AUDIO_PRIORITY = '0' }
$env:VELO_INPLACE = '0'
$env:VELO_HEAP_AHEAD = '0'
# Deliberate default: Mode-1 detour bridge regressed +0.39 ms on 8-worker builds and
# VELO_RECOMP_TABLES conflicts with descriptor_tables hooks (docs/rea-cpu-handoff.md).
# Preserve pre-set shell VELO_RECOMP and env.ini overrides for power users.
if (-not $env:VELO_RECOMP) { $env:VELO_RECOMP = '0' }

# Frontier visual stack defaults (DLSS reactive/transparency mask on, 16x AF, auto mip bias, weather & hair shadows on)
$env:VELO_ANISO_16 = $(if ($opt['aniso_16'] -eq 'off') { '0' } else { '1' })
if ($opt['depth_of_field'] -eq 'off') {
    if (-not $env:VELO_DOF) { $env:VELO_DOF = '0' }
}
if ($opt['vignette'] -eq 'off') {
    $env:VELO_VIGNETTE = '0'
    if (-not $env:VELO_HDR_VIGNETTE) { $env:VELO_HDR_VIGNETTE = '0' }
}
if ($opt['aim_vignette'] -eq 'off') {
    if (-not $env:VELO_AIM_VIGNETTE) { $env:VELO_AIM_VIGNETTE = '0' }
}
if ($opt['weather_fix'] -eq 'off') {
    if (-not $env:VELO_WEATHER_FIX) { $env:VELO_WEATHER_FIX = '0' }
}
if ($opt['rain_fix'] -eq 'off') {
    if (-not $env:VELO_RAIN_FIX) { $env:VELO_RAIN_FIX = '0' }
}
$env:VELO_HAIR_TILE_SHADOWS = $(if ($opt['hair_tile_shadows'] -eq 'off') { '0' } else { '1' })
if (-not $env:VELO_TEXTURE_BIAS) { $env:VELO_TEXTURE_BIAS = 'auto' }


# Streaming pool 12G: fails closed ('0') when VRAM is undetected (0 MB) or <11000 MB (<=8-10 GB cards)
# or Series S; '1' only when detected VRAM >= 11000 MB or explicitly 'on'.
function Resolve-StreamPool12G([bool]$isSeriesS, [string]$setting, [int64]$vramMb) {
    if ($isSeriesS -or $setting -eq 'off') { return '0' }
    if ($setting -eq 'on') { return '1' }
    if ($vramMb -ge 11000) { return '1' }
    return '0'
}
# $gpuVramMb already detected via Get-DetectedVramMb above.
$env:VELO_STREAM_POOL_12G = Resolve-StreamPool12G ([bool]$SeriesS) $opt['stream_pool_12g'] $gpuVramMb
if ($opt['wave_lanes'] -ne 'default') { $env:VELO_HOST_MAX_WAVE = $opt['wave_lanes'] }
# Keyboard/mouse controls are read directly by the engine from controls.ini; kbm_controls = on forces VELO_CONTROLS=mnk.
function Set-DisplayAndInputEnvironment($Options) {
    if ($Options['kbm_controls'] -eq 'on' -and -not $env:VELO_CONTROLS) { $env:VELO_CONTROLS = 'mnk' }
    # Leave VELO_MIXED_INPUT unset at default ('on') so the F10 Mixed input toggle stays mutable and persists.
    if ($Options['mixed_input'] -eq 'off' -and -not $env:VELO_MIXED_INPUT) { $env:VELO_MIXED_INPUT = '0' }
    if ($Options['vsync'] -eq 'on') { $env:VELO_VSYNC = '1' }
    elseif ($Options['vsync'] -eq 'off') { $env:VELO_VSYNC = '0' }
    if ($Options['no_tearing'] -eq 'on') { $env:VELO_NO_TEARING = '1' }
    elseif ($Options['no_tearing'] -eq 'off') { $env:VELO_NO_TEARING = '0' }
    if ($Options['background_fps'] -in @('off', '0')) { $env:VELO_UNFOCUSED_FPS = '0' }
    elseif ($Options['background_fps'] -and $Options['background_fps'] -ne 'default') { $env:VELO_UNFOCUSED_FPS = $Options['background_fps'] }
}
function Set-FramePacingEnvironment($Options) {
    $mode = [string]$Options['frame_pacing']
    if ($mode -eq 'smooth') {
        if (-not $env:VELO_FRAME_PACING) { $env:VELO_FRAME_PACING = 'smooth' }
    } elseif ($mode -eq 'static') {
        if (-not $env:VELO_FRAME_PACING) { $env:VELO_FRAME_PACING = 'static' }
        $fps = [string]$Options['pacing_fps']
        if ($fps -and $fps -ne 'auto' -and $fps -match '^[1-9][0-9]{1,2}(\.[0-9]+)?$' -and -not $env:VELO_FRAME_PACING_FPS) {
            $env:VELO_FRAME_PACING_FPS = $fps
        }
    }
}
Set-DisplayAndInputEnvironment $opt
Set-FramePacingEnvironment $opt
# Owned add-ons / DLC (opt-in, default off): only activates content already present in the user's game files.
function Resolve-OwnedAddons($Options) {
    $ids = [System.Collections.Generic.List[string]]::new()
    $seen = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $addId = {
        param([string]$raw)
        if (-not $raw) { return }
        $norm = $raw.Trim().ToUpperInvariant()
        if (-not $norm -or $norm -eq 'NONE') { return }
        if ($seen.Add($norm)) { [void]$ids.Add($norm) }
    }
    $extra = [string]$Options['owned_addons']
    if ($extra -and $extra.Trim() -ne '' -and $extra.Trim().ToLowerInvariant() -ne 'none') {
        foreach ($part in ($extra -split ',')) {
            & $addId $part
        }
    }
    return ($ids -join ',')
}
function Set-OwnedAddonsEnvironment($Options) {
    if ($env:VELO_OWNED) { return }
    $owned = Resolve-OwnedAddons $Options
    if ($owned) { $env:VELO_OWNED = $owned }
}
Set-OwnedAddonsEnvironment $opt
if ($opt['gpu_debug'] -eq 'on') { $env:VELO_D3D12_DRED = '1' }
if ($opt['pipeline_wait'] -ne 'full') { $env:VELO_PIPELINE_WAIT_MS = $opt['pipeline_wait'] }
if ($opt['cpu_cores'] -ne 'fast') { $env:VELO_CORES = $opt['cpu_cores'] }
if ($opt['compile_threads'] -ne 'default') { $env:VELO_PRELOAD_THREADS = $opt['compile_threads'] }
if ($opt['leave_out'] -ne 'none') { $env:VELO_LEAVE_OUT = $opt['leave_out'] }
if ($opt['shader_loop_limit'] -ne 'default') { $env:VELO_SHADER_LOOP_LIMIT = $opt['shader_loop_limit'] }
if ($opt['tiled_shadows'] -ne 'default') { $env:VELO_TILED_SHADOWS = $opt['tiled_shadows'] }
if (-not $env:VELO_SHADER_REPLACE) {
    $srBin = Join-Path $bin 'shader-replace'
    if ($opt['shadow_forms'] -eq 'alt') {
        $altSet = Join-Path $PSScriptRoot 'shader-replace-alt'
        if (Test-Path -LiteralPath $altSet) { $env:VELO_SHADER_REPLACE = $altSet } else { Write-Warning "shadow_forms = alt: no $altSet; translated shaders are used"; $env:VELO_SHADER_REPLACE = 'off' }
    } elseif ($opt['shader_replace'] -eq 'on' -and (Test-Path -LiteralPath $srBin)) {
        $env:VELO_SHADER_REPLACE = $srBin
    } elseif ($opt['shader_replace'] -eq 'auto' -and (Get-ChildItem -LiteralPath $srBin -Filter '*.dxil' -File -ErrorAction SilentlyContinue | Select-Object -First 1)) {
        $env:VELO_SHADER_REPLACE = $srBin
    } else {
        $env:VELO_SHADER_REPLACE = 'off'
    }
}
$env:VELO_FG_TARGET = $opt['fg_target']
if (-not $env:VELO_FG_CAMERA -and $opt['fg_camera'] -ne 'projection') { $env:VELO_FG_CAMERA = $opt['fg_camera'] }
$env:VELO_FG_MIN_FPS = $opt['fg_min_fps']
if ($opt['fg_hudless'] -eq 'off') { $env:VELO_FG_HUDLESS = '0' } elseif ($opt['fg_hudless'] -eq 'on') { $env:VELO_FG_HUDLESS = '1' }
if ($opt['amd_leave_out'] -ne 'default') { $env:VELO_AMD_LEAVE_OUT = $opt['amd_leave_out'] }
if ($opt['no_live_quads'] -ne 'default') { $env:VELO_NO_LIVE_QUADS = $opt['no_live_quads'] }
if ($xess) { $env:VELO_XESS_FG = $opt['xess_fg']; $env:VELO_XESS_PATH = Join-Path $bin 'xess' }
if ($opt['heap_first_lane'] -eq 'on') { $env:VELO_HEAP_FIRST_LANE = '1' }
if ($opt['heap_first_lane'] -eq 'off') { $env:VELO_HEAP_FIRST_LANE = '0' }
if ($opt['byte_views'] -eq 'off') { $env:VELO_BYTE_VIEWS = '0' }

if ($resolution -ne 'default' -and -not $env:VELO_RESOLUTION) { $env:VELO_RESOLUTION = $resolution }
$displayMode = Get-LaunchDisplayMode $gameIniPath $opt
if ($displayMode) { $env:VELO_DISPLAY_MODE = $displayMode }
if ($opt['prompts'] -ne 'auto') { $env:VELO_PROMPTS = $opt['prompts'] }
# The most the screen is given (below the monitor's refresh), and DLSS frame generation's dynamic target.
# View distance: the world's object detail distance scale (1.00 the game's); F10's Object detail distance overrides it.
$env:VELO_LOD_SCALE_DEFAULT = $opt['view_distance']
# Movie skip switches (C-GDev Bink skip).
switch ($opt['movies']) {
    'intro' { $env:VELO_SKIP_INTRO = '1' }
    'once' { $env:VELO_SKIP_BINK = '1' }
    'all' { $env:VELO_SKIP_BINK = 'all' }
}
if ($opt['decoders'] -eq 'old') { $env:VELO_INFLATE = 'zlib' }
# bandaid: NVAPI's CPU-visible card memory where D3D12 has no GPU upload heaps (RTX 20, Windows 10).
if ($opt['nvapi_cvv'] -eq 'on') { $env:VELO_CVV = '1' }
# RT Ultra: auto (Crisp), crisp, max, raw, rr, or off (leave unset at default 'off' so F10 stays unlocked).
if ($opt['rt_ultra'] -ne 'off' -and -not $env:VELO_RT_ULTRA) { $env:VELO_RT_ULTRA = $opt['rt_ultra'] }
if ($opt['rt_gi_ultra'] -eq 'on' -and -not $env:VELO_RT_GI_ULTRA) { $env:VELO_RT_GI_ULTRA = '1' }
$env:VELO_RT_Q3_PROBES = $opt['rt_q3_probes']
# Experimental RT (Q2+ / full-res Q3): strictly opt-in ('off' by default); explicit 'default' lets rtultra.rs auto-enable on >8 GB NVIDIA and stay OFF on <=8 GB.
$env:VELO_RT_EXPERIMENTAL = $(if ($SeriesS -and $opt['rt_experimental'] -eq 'default') { 'off' } else { $opt['rt_experimental'] })

$curUpscaler = ''
try {
    $uRow = (Read-GameSettings $gameIniPath) | Where-Object { $_.Key -eq 'upscaler' } | Select-Object -First 1
    if ($uRow) { $curUpscaler = $uRow.Value.Trim().ToLowerInvariant() }
} catch { }
if ($curUpscaler -eq 'dlss-rr') { $env:VELO_RR_HIT_DISTANCE = '1' }
if ($opt['rr_rt_blend'] -eq 'off' -and -not $env:VELO_RR_RT_BLEND) { $env:VELO_RR_RT_BLEND = 'off' }
if ($opt['rr_raw'] -eq 'on') {
    if (-not $env:VELO_RR_RAW) { $env:VELO_RR_RAW = '1' }
    if ($curUpscaler -eq 'dlss-rr' -and -not $env:VELO_RR_RAW_TITLE) { $env:VELO_RR_RAW_TITLE = 'beer' }
}
# Screen surfaces kept in video memory first (WDDM priorities; default: cards over 12 GB, crates\velo-gpu\src\residency.rs).
if ($opt['vram_priority'] -ne 'default' -and -not $env:VELO_RESIDENCY_PRIORITY) { $env:VELO_RESIDENCY_PRIORITY = $(if ($opt['vram_priority'] -eq 'on') { '1' } else { '0' }) }
function Set-ControllerAndMfgEnvironment($Options) {
    if ($Options['ds_triggers'] -eq 'off') { $env:VELO_DS_TRIGGERS = '0' }
    if ($Options['ds_haptics'] -eq 'off') { $env:VELO_DS_HAPTICS = '0' }
    $env:VELO_HAPTICS_GAIN_DB = $Options['ds_haptics_gain']
    $env:VELO_DS_TRIGGER_STRENGTH = $Options['ds_trigger_strength']
    if ($Options['ds_trigger_rumble'] -eq 'wall') { $env:VELO_DS_TRIGGER_RUMBLE = 'wall' }
    if ($Options['ds_lightbar'] -ne 'game') { $env:VELO_DS_LIGHTBAR = $Options['ds_lightbar'] }
    if ($Options['ds_speaker'] -eq 'off') { $env:VELO_DS_SPEAKER = '0' }
    if ($Options['ds_speaker_gain'] -and $Options['ds_speaker_gain'] -ne '0') { $env:VELO_DS_SPEAKER_GAIN_DB = $Options['ds_speaker_gain'] }
    if ($Options['ds_police_radio'] -eq 'off') { $env:VELO_DS_POLICE_RADIO = '0' }
    if ($Options['mfg_unlocker'] -eq 'on') { $env:VELO_MFG_UNLOCKER = '1' }
    elseif ($Options['mfg_unlocker'] -eq 'off') { $env:VELO_MFG_UNLOCKER = '0' }
}
Set-ControllerAndMfgEnvironment $opt
$warp = if ($fromIni.Contains('frame_warp')) {
    if ($opt['frame_warp'] -eq 'on') { 'native' } else { 'off' }
} elseif ($opt['frame_warp'] -eq 'on' -or $opt['reflex2'] -eq 'on') {
    'native'
} else {
    $opt['reflex2']
}
if ($warp -ne 'off') {
    $env:VELO_FRAME_WARP = 'on'
    $env:VELO_FRAME_WARP_BACKEND = $warp
}
if ($opt['cull_first'] -eq 'off') { $env:VELO_CULL_FIRST = '0' }
if ($opt['opt_fast_heap_tables'] -eq 'off') { $env:VELO_FAST_HEAP_TABLES = '0' }
if ($opt['opt_copy_batch'] -eq 'off') { $env:VELO_OPT_COPY_BATCH = '0' }
# From bandaid (dasidk/bandaid): submissions batched, the heap feed's copies read in place, mesh pipelines warmed.
# From bandaid: the game's list calls written down on its threads and translated by velo's own (VELO_DEFER),
# replayed with the state's lock held over runs (VELO_REPLAY=lean).
# From bandaid: the runtime's background shader recompiles off, and up to 256 MB of the arena's freed pages kept.
# From bandaid: viewports, scissors, targets and the like not sent again when the card's list has them.
if ($opt['opt_view_mirror'] -eq 'off') { $env:VELO_OPT_VIEW_MIRROR = '0' }
if ($opt['opt_list_reuse'] -eq 'off') { $env:VELO_OPT_LIST_REUSE = '0' }
if ($opt['opt_release_held'] -eq 'off') { $env:VELO_OPT_RELEASE_HELD = '0' }
if ($opt['kept_textures'] -ne 'default') { $env:VELO_KEPT_MIPS_MB = $opt['kept_textures'] }
if ($opt['ui_half'] -eq 'off' -and -not $env:VELO_UI_HALF) { $env:VELO_UI_HALF = '0' }
if ($opt['dlss_preset'] -and $opt['dlss_preset'] -ne 'default' -and -not $env:VELO_DLSS_PRESET) { $env:VELO_DLSS_PRESET = $opt['dlss_preset'] }

$miPurge = Resolve-MimallocPurgeDelay $hostRamMb ([string]$env:MIMALLOC_PURGE_DELAY) ($opt['low_memory'] -eq 'on')
if ($miPurge) { $env:MIMALLOC_PURGE_DELAY = $miPurge }

# Disk-aware DirectStorage cache cap when free disk space on the cache drive is tight.
$cacheFreeGb = $OverrideFreeDiskGb
if ($cacheFreeGb -lt 0 -and -not $onLinux) {
    try {
        $cacheRoot = [IO.Path]::GetPathRoot([IO.Path]::GetFullPath($env:VELO_CACHE_DIR))
        if ($cacheRoot) {
            $di = [IO.DriveInfo]::new($cacheRoot)
            $cacheFreeGb = [double]$di.AvailableFreeSpace / 1GB
        }
    } catch { $cacheFreeGb = -1 }
}
$dsCacheGb = Resolve-DstorageCacheGb $cacheFreeGb ([string]$env:VELO_DSTORAGE_CACHE_GB)
if ($dsCacheGb) { $env:VELO_DSTORAGE_CACHE_GB = $dsCacheGb }

# Select defaults after tool and env.ini overrides so the guard sees the same MFG request as velo.exe.
function Set-FrameGenerationEnvironment($Options, [string]$SettingsPath, [string]$BinDir, [string]$GpuName, [bool]$XessOn, $EnvironmentOverrides) {
    $fg = Get-GameFrameGenSettings $SettingsPath
    $multiplier = if ($env:VELO_FRAME_GENERATION) { $env:VELO_FRAME_GENERATION } else { $fg.FrameGeneration }
    $menuMfg = Get-MenuMfgUnlocker $SettingsPath
    $warpOn = ([string]$env:VELO_FRAME_WARP).Trim() -in @('1', 'on', 'true', 'native', 'ngx')
    $hasDropIn = Test-MfgUnlockerDll $BinDir
    if ($Options['mfg_unlocker'] -eq 'auto' -and -not $env:VELO_MFG_UNLOCKER -and
        -not $EnvironmentOverrides.Contains('VELO_MFG_UNLOCKER') -and -not $menuMfg) {
        $generator = Get-ChosenFrameGenerator $SettingsPath
        $backend = ([string]$env:VELO_FG_BACKEND).Trim()
        if ($hasDropIn -and $GpuName -notmatch 'GeForce RTX\s*50\d\d' -and
            $fg.FrameGeneration -match '^[2-6]x$' -and ([string]$multiplier).Trim() -match '^[2-6]x$' -and
            $generator -in '', 'default', 'auto', 'dlss' -and
            $backend -in '', 'auto', 'default', 'streamline', 'sl', 'dlss_streamline' -and
            -not $warpOn -and -not $XessOn -and
            (Test-Streamline $BinDir $env:VELO_STREAMLINE_DIR $env:VELO_DLSS_PATH)) {
            $env:VELO_MFG_UNLOCKER = '1'
        } elseif (-not $hasDropIn -and $generator -ne 'skodar' -and
            ([string]$multiplier).Trim() -match '^[3-6]x$' -and $GpuName -match 'GeForce RTX\s+40\d\d') {
            $env:VELO_MFG_UNLOCKER = '1'
        }
    }
    $mfgSwitch = if ($env:VELO_MFG_UNLOCKER) { [string]$env:VELO_MFG_UNLOCKER } elseif ($hasDropIn) { $menuMfg } else { '' }
    $mfgRequested = $mfgSwitch.Trim() -in @('1', 'true', 'on') -or [bool]$env:VELO_MFG_UNLOCKER_DLL
    if ($mfgRequested) {
        $mfgDll = Find-MfgUnlockerDll $BinDir $env:VELO_MFG_UNLOCKER_DLL
        $mfgConflict = Get-MfgUnlockerConflict $BinDir $mfgDll
        if ($mfgConflict) { Write-Warning $mfgConflict -WarningAction Continue }
    }
    if (-not $env:VELO_FRAME_GENERATOR -and -not $EnvironmentOverrides.Contains('VELO_FRAME_GENERATOR')) {
        $mfgUnlocked = $mfgRequested -or
            ($Options['dlss_unlocked'] -ne 'off' -and (Test-Path -LiteralPath (Join-Path $BinDir 'dlss-unlocked') -PathType Container))
        $guarded = Resolve-FrameGeneratorGuard $GpuName $multiplier $fg.FrameGenerator '' $mfgUnlocked
        if ($guarded) {
            $env:VELO_FRAME_GENERATOR = $guarded
            Write-Host "Frame generation guard: $GpuName at $multiplier -> VELO_FRAME_GENERATOR=$guarded"
        }
    }
    if ($warpOn -and $XessOn -and -not $EnvironmentOverrides.Contains('VELO_XESS_FG')) {
        $env:VELO_XESS_FG = 'off'
    }
    if ($env:VELO_FG_BACKEND -or $EnvironmentOverrides.Contains('VELO_FG_BACKEND')) { return }
    $generator = ([string]$env:VELO_FRAME_GENERATOR).Trim()
    if (-not $generator) { $generator = $fg.FrameGenerator }
    if ($warpOn) {
        $env:VELO_FG_BACKEND = 'native'
    } elseif ($generator -eq 'skodar') {
        # Skodar initializes its own Streamline backend. Stop the MFG DLL loader from also
        # selecting regular Streamline, while preserving its missing-runtime check.
        if ($mfgRequested -and (Test-Streamline $BinDir $env:VELO_STREAMLINE_DIR $env:VELO_DLSS_PATH)) {
            $env:VELO_FG_BACKEND = 'native'
        }
    } elseif ($Options['streamline'] -eq 'on' -and -not $XessOn -and ([string]$multiplier).Trim() -notin @('', 'off', '0')) {
        $env:VELO_FG_BACKEND = 'streamline'
    }
}
# F11 in play: a screenshot (in HDR a .jxr and an SDR .png) in the install's screenshots folder,
# and an .lhdr capture in hdrcalibration for the launcher's HDR calibration (hdrshot.rs gates on HDR active).
$env:VELO_SCREENSHOTS = Join-Path $here 'screenshots'
if (-not $env:VELO_HDR_SHOTS) { $env:VELO_HDR_SHOTS = Join-Path $here 'hdrcalibration' }
# HDR10: the game's HDR mode and its HDR menu show only with it (Windows' HDR must be on too).
function Set-HdrEnvironment($Options) {
    if (-not $env:VELO_HDR -and $Options['hdr'] -eq 'on') { $env:VELO_HDR = '1' }
    if (([string]$env:VELO_HDR).Trim() -notin @('1', 'true', 'on')) { return }
    # Windows HDR switched on for the game and off after it, unless asked to leave it as it is.
    if (-not $env:VELO_HDR_AUTO -and $Options['hdr_auto'] -eq 'off') { $env:VELO_HDR_AUTO = '0' }
    if (-not $env:VELO_HDR_PAPER_WHITE) { $env:VELO_HDR_PAPER_WHITE = $Options['hdr_paper_white'] }
    if (-not $env:VELO_HDR_MAX_NITS -and $Options['hdr_max_nits'] -ne 'display') { $env:VELO_HDR_MAX_NITS = $Options['hdr_max_nits'] }
    if (-not $env:VELO_HDR_TONEMAP) { $env:VELO_HDR_TONEMAP = $Options['hdr_tonemap'] }
}
function Set-DlssNrEnvironment([hashtable]$Options, [string]$BinDir) {
    if ($Options['dlss_nr'] -eq 'on' -and -not $env:VELO_DLSS_NR) { $env:VELO_DLSS_NR = '1' }
    if (([string]$env:VELO_DLSS_NR).Trim().ToLowerInvariant() -notin @('1', 'on', 'true', 'yes')) { return }
    $build = if ($Options['dlss_nr_build'] -eq 'fp16') { 'fp16' } else { 'standard' }
    if (-not $env:VELO_DLSS_NR_BUILD) { $env:VELO_DLSS_NR_BUILD = $build }
    if (-not $env:VELO_DLSS_NR_INTENSITY) { $env:VELO_DLSS_NR_INTENSITY = $Options['dlss_nr_intensity'] }
    if (-not $env:VELO_DLSS_NR_STRUCTURE) { $env:VELO_DLSS_NR_STRUCTURE = $Options['dlss_nr_structure'] }
    if (-not $env:VELO_DLSS_NR_TONE) { $env:VELO_DLSS_NR_TONE = $Options['dlss_nr_tone'] }
    if (-not $env:VELO_DLSS_NR_SKIN) { $env:VELO_DLSS_NR_SKIN = $Options['dlss_nr_skin'] }
    if (-not $env:VELO_DLSS_NR_MODEL) {
        $env:VELO_DLSS_NR_MODEL = switch ($Options['dlss_nr_model']) { 'a' { '0' } 'b' { '1' } default { '2' } }
    }
    if (-not $env:VELO_DLSS_NR_PRESET) { $env:VELO_DLSS_NR_PRESET = $Options['dlss_nr_network'] }
    if (-not $env:VELO_DLSS_NR_AUTOMASK) { $env:VELO_DLSS_NR_AUTOMASK = if ($Options['dlss_nr_automask'] -eq 'off') { '0' } else { '1' } }
    if ($BinDir -and -not $env:VELO_DLSS_NR_PATH) {
        $buildDir = Join-Path (Join-Path $BinDir 'dlssnr') $build
        $flatDir = Join-Path $BinDir 'dlssnr'
        $dlssDir = Join-Path $BinDir 'dlss'
        if (Test-Path -LiteralPath (Join-Path $buildDir 'nvngx_dlssnr.dll')) {
            $env:VELO_DLSS_NR_PATH = $buildDir
        } elseif (Test-Path -LiteralPath (Join-Path $flatDir 'nvngx_dlssnr.dll')) {
            $env:VELO_DLSS_NR_PATH = $flatDir
        } elseif (-not (Test-Path -LiteralPath (Join-Path $dlssDir 'nvngx_dlssnr.dll'))) {
            Write-Warning "DLSS 5 neural rendering is on, but nvngx_dlssnr.dll was not found in bin\dlssnr\$build or bin\dlss; the game will fall back cleanly."
        }
    }
}
# A tool's own switches, after the options' (they win).
$environmentOverrides = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
if ($ToolEnv) {
    foreach ($line in Get-Content -LiteralPath $ToolEnv) {
        if ($line -cmatch '^\s*(VELO_[A-Z0-9_]+)\s*=(.*)$') {
            Set-Item "env:$($Matches[1])" $Matches[2].Trim()
            [void]$environmentOverrides.Add($Matches[1])
        }
    }
}

$logs = Join-Path $here 'logs'
New-Item -ItemType Directory -Force $env:VELO_CACHE_DIR, $env:VELO_DATA_DIR, $logs | Out-Null
$log = Join-Path $logs "$LogName.log"
# The two runs before this one are kept: play-1.log (the last) and play-2.log. A tool's log is written anew.
if ($LogName -ne 'play') { foreach ($f in $log, "$log.err") { if (Test-Path -LiteralPath $f) { Remove-Item -LiteralPath $f -Force } } }
elseif (Test-Path -LiteralPath $log) {
    $one = Join-Path $logs 'play-1.log'
    if (Test-Path -LiteralPath $one) { Move-Item -LiteralPath $one (Join-Path $logs 'play-2.log') -Force }
    Move-Item -LiteralPath $log $one -Force
}

# logs\system.log: the hardware and Windows of this PC, for bug reports (no user or machine names).
if ($onLinux) {
    try {
        $sys = @(
            "graphics: " + ((& lspci 2>$null | Select-String -Pattern 'VGA|3D|Display') -join '; ')
            "cpu:      " + ((Get-Content /proc/cpuinfo | Select-String -Pattern '^model name' | Select-Object -First 1) -replace '^model name\s*:\s*', '')
            "linux:    " + (& uname -sr) + ", runner $env:VELO_LINUX_RUNNER, Proton $env:PROTONPATH"
            "console:  Xbox Series $(if ($SeriesS) { 'S' } else { 'X' })"
            "options:  " + (($opt.Keys | Sort-Object | ForEach-Object { "$_=$($opt[$_])" }) -join ' ')
        )
        Set-Content -LiteralPath (Join-Path $logs 'system.log') -Value $sys -Encoding utf8
    } catch { }
} else { try {
    $gpu = try { @(Get-Gpus) } catch { @() }
    $cpu = try { (Get-CimInstance Win32_Processor | Select-Object -First 1).Name } catch { 'unknown' }
    $os = try { Get-CimInstance Win32_OperatingSystem } catch { $null }
    $modules = @(Receive-MemoryRead $memoryRead 200)
    $health = Get-SystemStatus $gpu $modules $opt['system_checks']
    $speed = if ($health.Speed) { " ($($health.Speed) MT/s)" }
    $ram = if ($os) {
        "ram:      {0:N1} GB{1}, commit limit (RAM + page file) {2:N1} GB" -f ($os.TotalVisibleMemorySize / 1MB), $speed, ($os.TotalVirtualMemorySize / 1MB)
    } else { "ram:      unknown capacity$speed" }
    $sys = @(
        "graphics: " + (($gpu | ForEach-Object { "$($_.Name) (driver $($_.DriverVersion))" }) -join '; ')
        "cpu:      $cpu"
        $ram
        "windows:  $($os.Caption) $($os.Version) (build $($os.BuildNumber))"
        "console:  Xbox Series $(if ($SeriesS) { 'S' } else { 'X' })"
        "build:    $(Split-Path -Leaf $exe)"
        "options:  " + (($opt.Keys | Sort-Object | ForEach-Object { "$_=$($opt[$_])" }) -join ' ')
    )
    $allWarnings = @($health.Warnings)
    if ($opt['system_checks'] -ne 'off' -and (Get-Command Get-PagefileStatus -ErrorAction SilentlyContinue)) {
        $pfRamMb = if ($hostRamMb -gt 0 -or $OverrideRamMb -ge 0) { $hostRamMb } elseif ($os) { [int64]([Math]::Floor([double]$os.TotalVisibleMemorySize / 1024.0)) } else { -1 }
        $pfCommitMb = if ($null -ne $OverrideCommitMb -and $OverrideCommitMb -ge 0) { $OverrideCommitMb } elseif ($os) { [int64]([Math]::Floor([double]$os.TotalVirtualMemorySize / 1024.0)) } else { -1 }
        $pfStatus = Get-PagefileStatus -RamMb $pfRamMb -CommitMb $pfCommitMb
        if ($pfStatus.Warning) { $allWarnings += $pfStatus.Warning }
    }
    foreach ($notice in $allWarnings) {
        $sys += "WARNING: $notice"
        Write-Host "WARNING: $notice" -ForegroundColor Yellow
    }
    Set-Content -LiteralPath (Join-Path $logs 'system.log') -Value $sys -Encoding utf8
} catch { } }
Set-Location -LiteralPath $here

# The timing run (the diagnostics build with VELO_GPU_TIMING, timing-run.cmd): each list is timed only on the
# path that sends a submission's lists one at a time, so the paths that send them otherwise are left out for it:
# sent as prepared, batched, deferred. (Their speed is not what a timing run measures.)
function Test-GpuTimingEnabled([string]$Value) {
    if ([string]::IsNullOrWhiteSpace($Value)) { return $false }
    return $Value.Trim().ToLowerInvariant() -notin @('0', 'off', 'false', 'no')
}
if ($Build -eq 'diag' -and (Test-GpuTimingEnabled $env:VELO_GPU_TIMING)) {
    Remove-Item env:VELO_EXEC_BATCH, env:VELO_EXEC_HELP -ErrorAction SilentlyContinue
    Write-Host 'timing run: lists sent one at a time'
}
# env.ini (the launcher's Diagnostics tab): NAME = value lines set last, so one there wins over the
# options above; an empty value takes the variable away. For tests and switches from a changelog.
function Set-EnvIni([string]$Path, $Overrides = $null) {
    if (-not (Test-Path -LiteralPath $Path)) { return }
    $n = 0
    foreach ($line in [IO.File]::ReadAllLines($Path)) {
        $n++
        $t = ($line -split '[#;]', 2)[0].Trim()
        if (-not $t) { continue }
        if ($t -cnotmatch '^([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)$') { Write-Host "env.ini line ${n}: not NAME = value, passed over: $t"; continue }
        $name = $Matches[1]; $value = $Matches[2].Trim()
        if ($value.Length -ge 2 -and (($value.StartsWith('"') -and $value.EndsWith('"')) -or ($value.StartsWith("'") -and $value.EndsWith("'")))) {
            $value = $value.Substring(1, $value.Length - 2)
        }
        if ($null -ne $Overrides) { [void]$Overrides.Add($name) }
        if ($value) { Set-Item -LiteralPath "env:$name" -Value $value; Write-Host "env.ini: $name = $value" }
        else { Remove-Item -LiteralPath "env:$name" -ErrorAction SilentlyContinue; Write-Host "env.ini: $name taken away" }
    }
}
function Add-SkipPipelines([string]$Current, [string[]]$Hashes) {
    $kept = @(([string]$Current -split ',') | ForEach-Object { $_.Trim().ToLowerInvariant() } | Where-Object { $_ } | Select-Object -Unique)
    (@($kept) + @($Hashes | Where-Object { $kept -notcontains $_ })) -join ','
}


function Clear-ReportMainPrio([string]$EnvIni, [bool]$FromShell, $Overrides = $null) {
    if (($null -ne $Overrides -and $Overrides.Contains('VELO_MAIN_PRIO')) -or $FromShell -or
        ([string]$env:VELO_JOIN_WAKE).Trim() -cne 'report' -or (Get-EnvIniValue $EnvIni 'VELO_MAIN_PRIO')) { return }
    Remove-Item -LiteralPath 'env:VELO_MAIN_PRIO' -ErrorAction SilentlyContinue
    Write-Host 'join wake report: VELO_MAIN_PRIO left unset, so the title-main priority is only observed'
}

Set-EnvIni (Join-Path $here 'env.ini') $environmentOverrides
Set-HdrEnvironment $opt
Set-DlssNrEnvironment $opt $bin
if ($opt['launcher_heatwave'] -eq 'off' -and -not ($environmentOverrides.Contains('VELO_SKIP_PIPELINES') -and -not $env:VELO_SKIP_PIPELINES)) {
    $env:VELO_SKIP_PIPELINES = Add-SkipPipelines $env:VELO_SKIP_PIPELINES @('0ae87df57872cddb', 'a9f81cb27f8acf70', '731a39171b568298')
}
# Preserve the explicit recorder count or alias before supplying the CPU-based default.
if (-not $env:VELO_SUBRENDER_WORKERS -and -not $env:VELO_RECORDER_WORKERS -and
    -not $environmentOverrides.Contains('VELO_SUBRENDER_WORKERS')) {
    $cpuTopo = if (-not $onLinux -and $OverrideLogicalProcessors -le 0) { Get-ProcessorTopologySummary } else { $null }
    if ($null -ne $cpuTopo) {
        $env:VELO_SUBRENDER_WORKERS = Resolve-SubrenderWorkers $logicalCpus $opt['threads_auto'] $cpuTopo.PCores $cpuTopo.PLps $cpuTopo.IsHybrid
    } else {
        $env:VELO_SUBRENDER_WORKERS = Resolve-SubrenderWorkers $logicalCpus $opt['threads_auto']
    }
}
# When cpu_cores is at its default ('fast') and neither shell nor env.ini set VELO_CORES,
# leave VELO_CORES unset so the Rust engine applies its unified default across all launch paths:
# soft no-lpe on 3-tier Core Ultra (LP-E > 0), free on 2-tier Intel hybrids, and fast on AMD/non-hybrid.
if (-not $tool) {
    try { Seed-GameSettings $gameIniPath ([ordered]@{}) -SeedRrMode -RrUpscalerOverride ([string]$env:VELO_UPSCALER).Trim() }
    catch { Write-Verbose "Could not seed RR mode ($($_.Exception.Message))" }
}
Clear-ReportMainPrio (Join-Path $here 'env.ini') $mainPrioFromShell $environmentOverrides
Write-Host (Get-MemoryModeSummary $opt)
$primaryGpuName = if ($primaryAdapter) { [string]$primaryAdapter.Name } else { '' }
Set-FrameGenerationEnvironment $opt $gameIniPath $bin $primaryGpuName ([bool]$xess) $environmentOverrides
if (-not $tool -and -not $onLinux -and $env:VELO_D3D_BG_WORK -ne '1') {
    $multiplier = if ($env:VELO_FRAME_GENERATION) { $env:VELO_FRAME_GENERATION } else { (Get-GameFrameGenSettings $gameIniPath).FrameGeneration }
    $developerModeNotice = Get-DeveloperModeNotice (Test-FrameGenerationEnabled $multiplier $env:VELO_XESS_FG)
    if ($developerModeNotice) { Write-Warning "$developerModeNotice Open ms-settings:developers." -WarningAction Continue }
}

# capture-shadows.cmd (bin\shadow-capture.ps1): pictures of what reaches the screen saved into
# $CaptureDir, a run of $CaptureFrames frames in a row each time a file named `now` appears there.
if ($CaptureDir) {
    New-Item -ItemType Directory -Force $CaptureDir | Out-Null
    $env:VELO_CAPTURE = $CaptureDir
    $env:VELO_CAPTURE_FRAMES = [string]$CaptureFrames
    Write-Host "capture: F12 saves $CaptureFrames frames in a row into $CaptureDir"
}

# Pipelines earlier runs made, compiled before play into the caches the game loads (only when the
# translator, the cache folder or the list changed since the last precompile). Same switches as the
# game, so it fills the cache the game reads; Streamline is not needed for it.
function Resolve-PrecompileArgs([string]$CacheDir, [string]$Tier, [string]$TitleDir) {
    $cacheArg = if ($null -ne $CacheDir) { if ($CacheDir.Length -gt 3) { $CacheDir.TrimEnd('\') } else { $CacheDir } } else { '' }
    $pcArgs = @('precompile', '--cache-dir', "`"$cacheArg`"", '--tier', $Tier, '--skip-missing-catalog')
    $titleArg = if ($null -ne $TitleDir) { if ($TitleDir.Length -gt 3) { $TitleDir.TrimEnd('\') } else { $TitleDir } } else { '' }
    if ($titleArg) {
        $pcArgs += @('--title-dir', "`"$titleArg`"")
    }
    return , $pcArgs
}
$args_ = @('run', "`"$title`"", '--execute')
if ($SeriesS) { $args_ += @('--console', 'series-s') } else { $args_ += @('--console', 'series-x') }
if ($opt['stream_budget'] -notin 'default', 'title') { $args_ += @('--stream-budget', $opt['stream_budget']) }
if ($opt['card_budget'] -ne 'default') { $args_ += @('--card-budget', $opt['card_budget']) }
$args_ += '--'
# Pass title-specific startup flags via env.ini or launcher arguments when needed.
Write-Host "game: $title, as an Xbox Series $(if ($SeriesS) { 'S' } else { 'X' })"
Write-Host "options.ini: stream budget $($opt['stream_budget'])"
Write-Host "log:  $log"

# NVIDIA's shader heap for the active executable at every start until 2048 MiB is applied: below 2048 MiB the build
# is unstable (0x887A0005 Device Lost, broken rendering, pipeline failures). First attempt requests one Windows admin
# prompt automatically. If declined or failed, show an unmistakable 3-choice guard (Retry Admin / Acknowledge Risk &
# Continue Anyway / Cancel with the exact dynamic manual PowerShell command) instead of silently launching broken.
if ($presetCacheDir -and -not $tool -and -not $onLinux) {
    Write-Host 'NVIDIA shader heap: not checked (VELO_CACHE_DIR set before the launch: the driver profile is left as it is)'
} elseif (-not $tool -and -not $onLinux) {
    $heapCancelled = $false
    try {
        if (Test-Nvidia) {
            $heapWant = Get-WantedShaderHeapMb
            $heapHave = Get-ShaderHeapMb -ExePath $exe
            if ($heapHave -lt $heapWant -and (Test-ShaderHeapPromptBypass)) {
                $null = Invoke-ShaderHeapMissingGuard -ExePath $exe -HaveMb $heapHave -WantMb $heapWant
            } elseif ($heapHave -lt $heapWant) {
                Write-Host "NVIDIA shader heap: $(if ($heapHave) { "$heapHave MiB" } else { 'the driver''s 512 MiB' }), below the required $heapWant MiB for $(Split-Path -Leaf $exe): asking Windows for administrator rights to set it"
                $runCacheDir = $env:VELO_CACHE_DIR
                Remove-Item env:VELO_CACHE_DIR -ErrorAction SilentlyContinue
                try { $heapSet = Set-ShaderHeap -Yes -ExePath $exe } finally { $env:VELO_CACHE_DIR = $runCacheDir }
                if ($heapSet) {
                    Write-Host "NVIDIA shader heap: set to $heapWant MiB"
                } else {
                    $heapDecision = Invoke-ShaderHeapMissingGuard -ExePath $exe -HaveMb $heapHave -WantMb $heapWant -RetryAction {
                        $savedCacheDir = $env:VELO_CACHE_DIR
                        Remove-Item env:VELO_CACHE_DIR -ErrorAction SilentlyContinue
                        try { Set-ShaderHeap -Yes -ExePath $exe } finally { $env:VELO_CACHE_DIR = $savedCacheDir }
                    }
                    if ($heapDecision -eq 'Applied') {
                        Write-Host "NVIDIA shader heap: set to $heapWant MiB"
                    } elseif ($heapDecision -eq 'ContinueAnyway') {
                        $env:VELO_ALLOW_LOW_NV_HEAP = '1'
                    } elseif ($heapDecision -eq 'Cancel') {
                        $heapCancelled = $true
                    }
                }
            }
        }
    } catch { Write-Host "NVIDIA shader heap: not checked ($($_.Exception.Message))" }
    if ($heapCancelled) { exit 1 }
}

if (-not $tool -and -not $onLinux -and $opt['precompile'] -eq 'on') {
    try {
        $pcTier = if ($opt['pipeline_hold'] -eq 'drawn') { 'essential' } else { 'full' }
        $pcTitleDir = $gameDir
        if ($title) {
            try {
                if (Test-Path -LiteralPath $title -PathType Leaf -ErrorAction SilentlyContinue) {
                    $pcTitleDir = [IO.Path]::GetDirectoryName($title)
                }
            } catch { }
        }
        $pcArgs = Resolve-PrecompileArgs $env:VELO_CACHE_DIR $pcTier $pcTitleDir
        Write-Host "precompile: checking/warming pipelines ($pcTier)"
        $pcProc = Start-Process -FilePath $exe -ArgumentList $pcArgs -NoNewWindow -Wait -PassThru
        if ($pcProc.ExitCode -ne 0) {
            Write-Warning "precompile: exited with code $($pcProc.ExitCode); continuing to normal launch"
        }
    } catch {
        Write-Warning "precompile: failed ($($_.Exception.Message)); continuing to normal launch"
    }
}


# The pipelines being made, kept in a mapped file that outlives a driver compiler's abort (Intel's
# ends the process with no line of ours): appended to the log below when the run ends badly.
$inflight = Join-Path $logs 'pipelines-in-flight.txt'
Write-StartState 'game'
Write-Host "velo: $exe"
if ($onLinux) {
    # velo.exe runs in Wine: every VELO_ path and the game's path as Wine sees them (Z: is /).
    $wine = { param($p) if ($p -is [string] -and $p.StartsWith('/')) { 'Z:' + $p.Replace('/', '\') } else { $p } }
    foreach ($v in Get-ChildItem env: | Where-Object { $_.Name -like 'VELO_*' -and $_.Name -ne 'VELO_LINUX_RUNNER' -and $_.Value.StartsWith('/') }) {
        Set-Item -LiteralPath "env:$($v.Name)" -Value (& $wine $v.Value)
    }
    $args_ = @($args_ | ForEach-Object { if ($_ -like '"/*"') { '"' + (& $wine $_.Trim('"')) + '"' } else { $_ } })
    # Set by linux/run.sh; a launcher started another way (a shortcut, pwsh by hand) comes without it: umu-run as
    # PATH or the usual places have it.
    if (-not $env:VELO_LINUX_RUNNER) {
        $umu = Get-Command umu-run -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        $env:VELO_LINUX_RUNNER = if ($umu) { $umu.Source } else { @('/usr/bin/umu-run', '/usr/local/bin/umu-run', "$HOME/.local/bin/umu-run") | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1 }
        if ($env:VELO_LINUX_RUNNER) { Write-Host "Linux: VELO_LINUX_RUNNER not set (not started through linux/run.sh): $env:VELO_LINUX_RUNNER" }
    }
    if (-not $env:VELO_LINUX_RUNNER) { throw 'no VELO_LINUX_RUNNER and no umu-run found: start the game with linux/run.sh, or set it in env.ini' }
    # DLSS Unlocked (DLSSG for SM86) under Proton: NVIDIA's API and CUDA passed through, as its own Linux
    # notes ask (its frame generation backend runs CUDA kernels). Set where it is asked for or installed.
    $dlssUnlocked = ($opt['dlss_unlocked'] -ne 'off') -and (($opt['dlss_unlocked'] -ne 'auto') -or (Test-Path -LiteralPath (Join-Path $bin 'dlss-unlocked')))
    if ($dlssUnlocked) {
        if (-not $env:PROTON_ENABLE_NVAPI) { $env:PROTON_ENABLE_NVAPI = '1' }
        if (-not $env:PROTON_NVIDIA_NVCUDA) { $env:PROTON_NVIDIA_NVCUDA = '1' }
        Write-Host 'Linux: DLSS Unlocked: PROTON_ENABLE_NVAPI=1 PROTON_NVIDIA_NVCUDA=1'
    }
    $p = Start-Process -FilePath $env:VELO_LINUX_RUNNER -ArgumentList (@("`"$exe`"") + $args_) -NoNewWindow -PassThru `
        -RedirectStandardOutput $log -RedirectStandardError "$log.err"
} else {
# Xbox Game Bar: velo.exe remembered as a game (its "Remember this is a game", which Windows keeps per
# program path, so each version folder needs it): an entry in HKCU\System\GameConfigStore\Children as Game Bar
# writes one (Type 1, Flags 17, Parent the program's name sealed for this user). VELO_GAMEBAR=0 leaves it.
if (-not $tool -and $env:VELO_GAMEBAR -ne '0') {
    try {
        $gbRoot = 'HKCU:\System\GameConfigStore\Children'
        $gbKnown = @(Get-ChildItem $gbRoot -ErrorAction SilentlyContinue | Where-Object { (Get-ItemProperty -LiteralPath $_.PSPath -ErrorAction SilentlyContinue).MatchedExeFullPath -eq $exe })
        if (-not $gbKnown.Count -and (Test-Path $gbRoot)) {
            Add-Type -AssemblyName System.Security
            $gbKey = Join-Path $gbRoot ([guid]::NewGuid().ToString())
            New-Item -Path $gbKey -Force | Out-Null
            $gbParent = [Security.Cryptography.ProtectedData]::Protect([Text.Encoding]::Unicode.GetBytes([IO.Path]::GetFileName($exe)), $null, 'CurrentUser')
            New-ItemProperty -LiteralPath $gbKey -Name Type -PropertyType DWord -Value 1 | Out-Null
            New-ItemProperty -LiteralPath $gbKey -Name Revision -PropertyType DWord -Value 1 | Out-Null
            New-ItemProperty -LiteralPath $gbKey -Name Flags -PropertyType DWord -Value 17 | Out-Null
            New-ItemProperty -LiteralPath $gbKey -Name Parent -PropertyType Binary -Value $gbParent | Out-Null
            New-ItemProperty -LiteralPath $gbKey -Name ExeParentDirectory -PropertyType String -Value (Split-Path -Parent $exe) | Out-Null
            New-ItemProperty -LiteralPath $gbKey -Name MatchedExeFullPath -PropertyType String -Value $exe | Out-Null
            Write-Host "Xbox Game Bar: $exe remembered as a game"
        }
    } catch { Write-Warning "Xbox Game Bar: not remembered as a game ($($_.Exception.Message))" }
}
$p = Start-Process -FilePath $exe -ArgumentList $args_ -NoNewWindow -PassThru `
    -RedirectStandardOutput $log -RedirectStandardError "$log.err"
}
$null = $p.Handle
$p.WaitForExit()
Get-Content -LiteralPath "$log.err" | Add-Content -LiteralPath $log
Remove-Item -LiteralPath "$log.err"
# velo.exe checks CPUID and OS state before starting the title; also catch STATUS_ILLEGAL_INSTRUCTION (0xC000001D) from any binary.
if ($p.ExitCode -eq 0x4E4F4350 -or $p.ExitCode -eq -1073741795 -or $p.ExitCode -eq 0xC000001D) {
    $exeLeaf = ($exe -split '[/\\]')[-1]
    if ($exeLeaf.Equals('velo-znver5.exe', [StringComparison]::OrdinalIgnoreCase)) {
        if ($p.ExitCode -eq 0x4E4F4350) {
            Write-Host 'This Zen 5 binary requires CPU features unavailable on this processor. See logs\play.log, or use bin\velo.exe (x86-64-v3) / set VELO_CPU_VARIANT = x86-64-v3 in env.ini.'
        } else {
            Write-Host "Exit 0xC000001D (STATUS_ILLEGAL_INSTRUCTION) in ${exeLeaf}: if it exited immediately on startup, this CPU may lack required Zen 5 features; use bin\velo.exe (x86-64-v3) or set VELO_CPU_VARIANT = x86-64-v3 in env.ini. If this happened after launch, the title hit an illegal-instruction trap. Check logs\play.log and data\<title_id>\crashes.log."
        }
    } elseif ($exeLeaf.Equals('velo-alderlake.exe', [StringComparison]::OrdinalIgnoreCase)) {
        if ($p.ExitCode -eq 0x4E4F4350) {
            Write-Host 'This Intel hybrid (alderlake) binary requires CPU features unavailable on this processor. See logs\play.log, or use bin\velo.exe (x86-64-v3) / set VELO_CPU_VARIANT = x86-64-v3 in env.ini.'
        } else {
            Write-Host "Exit 0xC000001D (STATUS_ILLEGAL_INSTRUCTION) in ${exeLeaf}: if it exited immediately on startup, this CPU may lack required Intel hybrid features; use bin\velo.exe (x86-64-v3) or set VELO_CPU_VARIANT = x86-64-v3 in env.ini. If this happened after launch, the title hit an illegal-instruction trap. Check logs\play.log and data\<title_id>\crashes.log."
        }
    } elseif ($p.ExitCode -eq 0x4E4F4350) {
        Write-Host 'This x86-64-v3 binary requires CPU features (AVX2/FMA/BMI2/F16C) unavailable on this processor. See the startup error in logs\play.log.'
    } else {
        Write-Host "Exit 0xC000001D (STATUS_ILLEGAL_INSTRUCTION) in ${exeLeaf}: if the game exited immediately on startup, this CPU may lack required x86-64-v3 instructions (AVX2/FMA/BMI2/F16C). If this happened after launch, the title hit an illegal-instruction trap. Check logs\play.log and data\<title_id>\crashes.log."
    }
}
if ($p.ExitCode -ne 0 -and (Test-Path -LiteralPath $inflight)) {
    $held = ([System.IO.File]::ReadAllText($inflight)).TrimEnd([char]0).Trim()
    if ($held -and $held -notmatch '(?m)^none$') {
        Add-Content $log ''
        Add-Content $log $held
        Add-Content $log 'velo: one of the pipelines above was being compiled when the game ended. Their shader hashes can go in the launcher''s Diagnostics > Shaders left out (one at a time to find it); send this log.'
        Write-Host 'The game ended while pipelines were being made: they are named at the end of logs\play.log.'
    }
}
Write-Host "exit $($p.ExitCode)"
exit $p.ExitCode
