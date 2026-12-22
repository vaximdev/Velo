using namespace System.Management.Automation.Language

param([string]$LauncherRoot = (Split-Path -Parent $PSScriptRoot))

$ErrorActionPreference = 'Stop'

function Read-ScriptAst([string]$Name) {
    $tokens = $null
    $errors = $null
    $ast = [Parser]::ParseFile((Join-Path (Join-Path $LauncherRoot 'bin') $Name), [ref]$tokens, [ref]$errors)
    if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
    $ast
}

function Get-TestFunction($Ast, [string]$Name) {
    $definition = $Ast.Find({ param($node) $node -is [FunctionDefinitionAst] -and $node.Name -eq $Name }, $false)
    if (-not $definition) { throw "Missing launcher function $Name" }
    [scriptblock]::Create($definition.Extent.Text)
}

function Assert-Equal($Expected, $Actual) {
    if ($null -eq $Expected -and $Actual -eq '') { return }  # .NET may expose an unset variable as an empty string.
    if ($Expected -cne $Actual) { throw "Expected [$Expected], got [$Actual]" }
}

function Test-Case([string]$Name, [scriptblock]$Body) {
    & $Body
    Write-Host "PASS $Name"
    $script:passed++
}

function Get-TestStatement($Ast, [string]$Pattern) {
    $found = @($Ast.EndBlock.Statements | Where-Object { $_.Extent.Text -cmatch $Pattern })
    if ($found.Count -ne 1) { throw "Expected one statement matching [$Pattern], found $($found.Count)" }
    [scriptblock]::Create($found[0].Extent.Text)
}

$launch = Read-ScriptAst 'launch.ps1'
$launcher = Read-ScriptAst 'launcher.ps1'
$setup = Read-ScriptAst 'setup.ps1'
$Bin = Join-Path $LauncherRoot 'bin'
. (Join-Path $Bin 'gamesettings.ps1')
. (Get-TestFunction $setup 'Get-SystemStatus')
foreach ($name in 'Find-MfgUnlockerDll', 'Test-MfgUnlockerDll', 'Get-MfgUnlockerConflict', 'Get-WindowsDeveloperMode', 'Get-DeveloperModeNotice') {
    . (Get-TestFunction $setup $name)
}
. (Get-TestFunction $launch 'Get-GameFrameGenSettings')
. (Get-TestFunction $launch 'Get-ChosenFrameGenerator')
. (Get-TestFunction $launch 'Resolve-FrameGeneratorGuard')
. (Get-TestFunction $setup 'Test-Streamline')
. (Get-TestFunction $launch 'Set-FrameGenerationEnvironment')
. (Get-TestFunction $launch 'Set-HdrEnvironment')
. (Get-TestFunction $setup 'Get-PagefileStatus')
. (Get-TestFunction $setup 'Start-MemoryRead')
. (Get-TestFunction $setup 'Receive-MemoryRead')
. (Get-TestFunction $launch 'Set-ControllerAndMfgEnvironment')
. (Get-TestFunction $launch 'Get-MenuMfgUnlocker')
. (Get-TestFunction $launch 'Set-EnvIni')
. (Get-TestFunction $launcher 'Get-EnvLines')
. (Get-TestFunction $launcher 'Test-MfgUnlockerAvailable')
. (Get-TestFunction $launcher 'Test-WizardMfgOn')

# Evaluate the launcher's option schema and parsing statements without starting the game.
$script:readOptions = [scriptblock]::Create(($launch.Extent.Text -creplace '(?s)^.*?(\$opt = @\{\}.*?)(?=\r?\nfunction Read-PresetSnapshot).*$', '$1'))
$script:schema = $launch.FindAll({
    param($node)
    $node -is [AssignmentStatementAst] -and $node.Left -is [VariableExpressionAst] -and
    $node.Left.VariablePath.UserPath -in 'spec', 'gone'
}, $false) | ForEach-Object { [scriptblock]::Create($_.Extent.Text) }

function Read-TestOptions([string]$ini) {
    foreach ($define in $script:schema) { . $define }
    . $script:readOptions
    @{ Values = $opt; Explicit = $fromIni; CpuCoresSetting = $cpuCoresSetting }
}

$script:passed = 0
$runtimeOn = @('VELO_RT_OWN_COMPACTION', 'VELO_TABLE_MEMO', 'VELO_BUDGET_ZERO_AT_CLOSE',
    'VELO_PLANE_MAIN_HEAP', 'VELO_W4_GUEST_READ_FAST', 'VELO_W4_STAGE_ELIDE', 'VELO_W4_PLACED_SRV_CACHE',
    'VELO_KEEP_DRAWN_PIPELINES', 'VELO_KEEP_LASTING_PIPELINES', 'VELO_SHADER_DENSE_USER_DATA', 'VELO_JOIN_WAKE',
    'VELO_S3_FAST_CLEAR', 'VELO_V2_DESC_FAST', 'VELO_V2_BIND_DEDUP', 'VELO_V2_NARROW_RT_BARRIERS',
    'VELO_V2_ALLOC_RECYCLE', 'VELO_JOINWAKE_5DF640', 'VELO_MAIN_PRIO', 'VELO_SUBRENDER_UNLOCK_WAKE',
    'VELO_BOOST_CAP', 'VELO_PHASE_AWARE_SPIN', 'VELO_SYSDEP_EXACT_WAKE', 'VELO_SYSDEP_LINKED_RECHECK',
    'VELO_BUFFER_SEQ_ISOLATE',
    'VELO_TEXEVENTS_OURS_ASYNC', 'VELO_MIPS_FAST_EMPTY_DRAIN',
    'VELO_DSTORAGE_FAST_EMPTY_PROBE', 'VELO_DSTORAGE_SKIP_EMPTY_WAKE',
    'VELO_DRAW_BORROW_FED',
    'VELO_DSTORAGE_LOW_IO_PRIO', 'VELO_PSO_IDLE_HYDRATE',
    'VELO_HOST_BOUNDED_REAP', 'VELO_REGIONS_SEQLOCK', 'VELO_WCDEMAND_FAST',
    'VELO_PACKFILE_CACHE', 'VELO_DEFERRED_DRAIN', 'VELO_XMEM_LAZY_COMMIT')
$runtimeOff = @('VELO_DEEP_BARRIERS', 'VELO_CARD_CLOCK', 'VELO_COPY_MEMO', 'VELO_SENDPREP',
    'VELO_FIX_BOUND_SPLIT_RENDER_RES', 'VELO_READONLY_EXTENT_CACHE', 'VELO_GPU_UNTILE_SW4KB',
    'VELO_NATIVE_FENCE_WAIT', 'VELO_FILL_AT_CLOSE',
    'VELO_HOST_OFFLOCK_PREP', 'VELO_SUBMIT_PHASE_CLOCKS', 'VELO_RECOMP_TUPDATE_OPT', 'VELO_TUPDATE_JOB_TRACE')
$runtimeNull = [ordered]@{
    VELO_DESC_WAIT_ON_ADDR = '0'
    VELO_SLOW_SUBMIT_MS = '25'
    VELO_CS_SPIN_FLOOR = '400'
    VELO_SUBRENDER_WORKERS = '5'
    VELO_RECORDER_WORKERS = '6'
    VELO_SUBRENDER_CAP = '4'
    VELO_LIGHTING_SPLIT_4WAY = '1'
}
$runtimeKeys = $runtimeOn + $runtimeOff + @($runtimeNull.Keys) + @('VELO_DISCARD_ZERO', 'VELO_PREWARM_TIER', 'VELO_SHADER_TUNE_JSON', 'VELO_SMT_POLICY',
    'VELO_GUEST_LARGE_PAGES', 'VELO_INFLATE_CACHE_MB', 'VELO_ASYNC_RESIDENT', 'VELO_RAM_TRIM', 'VELO_STACKS_AT_KILL', 'VELO_TITLE_WATCHDOG',
    'VELO_FIXUP_MISS_REPORT', 'VELO_SHED_DXIL', 'VELO_TEX_UPLOAD_BOUND_MB', 'VELO_COPY_SLABS_MB', 'VELO_WC_KEEP')
$memoryModeKeys = @('VELO_PREWARM_TIER', 'VELO_KEEP_DRAWN_PIPELINES', 'VELO_KEEP_LASTING_PIPELINES', 'VELO_SHED_DXIL',
    'VELO_INFLATE_CACHE_MB', 'VELO_TEX_UPLOAD_BOUND_MB', 'VELO_COPY_SLABS_MB', 'VELO_WC_KEEP', 'MIMALLOC_PURGE_DELAY')
$audioInputKeys = @('VELO_AUDIO_LOGICAL_CAP', 'VELO_AUDIO_MIXER_DEMOTE', 'VELO_AUDIO_PACER_HIRES',
    'VELO_AUDIO_PRIO', 'VELO_AUDIO_SPATIAL_PCM', 'VELO_AUDIO_TIMING', 'VELO_AUDIO_TELEMETRY', 'VELO_PAD_PARTIAL_TRIGGER')
$envNames = @(
    'VELO_W6_INPUT', 'VELO_W6_lower', 'VELO_W6_REMOVE', 'VELO_HAPTICS_GAIN_DB',
    'VELO_DS_TRIGGER_STRENGTH', 'VELO_DS_TRIGGERS', 'VELO_DS_HAPTICS',
    'VELO_DS_TRIGGER_RUMBLE', 'VELO_DS_LIGHTBAR', 'VELO_MFG_UNLOCKER',
    'VELO_DS_SPEAKER', 'VELO_DS_SPEAKER_GAIN_DB', 'VELO_DS_POLICE_RADIO',
    'VELO_FLM3', 'VELO_SL_BUFFERS', 'VELO_FG_BACKEND', 'VELO_FG_CAMERA', 'VELO_FRAME_WARP', 'VELO_FRAME_WARP_BACKEND',
    'VELO_DISPLAY_MODE', 'VELO_RESOLUTION',
    'VELO_RR_RT_BLEND', 'VELO_RR_HIT_DISTANCE', 'VELO_UPSCALER', 'VELO_DLSS_RR_SCALE', 'VELO_AUDIO_DEVICE_MS',
    'VELO_AUDIO_PRIORITY', 'VELO_SKIP_PIPELINES',
    'VELO_VIGNETTE', 'VELO_HDR_VIGNETTE', 'VELO_AIM_VIGNETTE',
    'VELO_CONTROLS', 'VELO_VSYNC', 'VELO_NO_TEARING', 'VELO_UNFOCUSED_FPS', 'VELO_OWNED',
    'VELO_FRAME_PACING', 'VELO_FRAME_PACING_FPS', 'VELO_FRAME_CAP', 'VELO_CORES', 'VELO_MIXED_INPUT', 'VELO_DOF',
    'VELO_RECOMP', 'VELO_TTAS_SPINFIX', 'VELO_TTAS_SPIN_CAP', 'VELO_TEXTURE_BIAS', 'VELO_HDR_SHOTS', 'VELO_FRAME_GENERATOR', 'VELO_XESS_FG', 'VELO_MFG_UNLOCKER_DLL',
    'VELO_HDR', 'VELO_HDR_AUTO', 'VELO_HDR_PAPER_WHITE', 'VELO_HDR_MAX_NITS', 'VELO_HDR_TONEMAP',
    'VELO_STREAMLINE_DIR', 'VELO_DLSS_PATH',
    'VELO_RR_DENOISER', 'VELO_DLSS_JITTER_32', 'VELO_SECONDARY_MIP_BIAS', 'VELO_ALLOW_TREE_TESSELLATION',
    'VELO_BIND_PLAN', 'VELO_FRAME_RING_PAGES', 'VELO_FRAME_RING_PAGE_KB', 'VELO_DSP_SILENCE_SKIP',
    'VELO_DSP_FAST', 'VELO_SAFECOPY_VEX128',
    'VELO_DESC_BATCH_32', 'VELO_CONST_RAW_SRV_CACHE', 'VELO_PLACED_WORDS_FAST', 'VELO_DSTORAGE_ZLIB_PERSIST',
    'VELO_ASYNC_PRELUDE_SPLIT', 'VELO_DSTORAGE_ZLIB_CAP_MB', 'VELO_KEEP_MIN_FREE_MB', 'VELO_DESC_WAIT_ON_ADDR',
    'VELO_RT_NVAPI_NATIVE', 'VELO_RT_NVAPI_ELIDE_COPIES',
    'VELO_DXCACHE_PROBE', 'VELO_OWNED_SLAB', 'VELO_BATCH_REMAKE', 'VELO_PLACED_BUFFER_FAST',
    'VELO_STORE_PROVENANCE', 'VELO_TUPDATE_HLE', 'VELO_SYSDEP_WAIT_MODE', 'VELO_SYSDEP_SPIN_ITERS', 'VELO_ACHIEVEMENTS', 'VELO_OPT_FENCE_WAIT',
    'VELO_DSTORAGE_STAGING_MB', 'VELO_TABLE_REUSE_V3', 'VELO_ASYNC_GAMESAVE',
    'VELO_CARD_SUBHEAPS', 'VELO_OWNED_SLAB_BUDGET', 'VELO_TEXEVENT_THREADS', 'VELO_REBAR_UPLOADED',
    'VELO_BIND_SPARE_TRIM',
    'VELO_RR_HIT_FILTER', 'VELO_RR_HIT_SOURCE', 'VELO_DLSS_RR_MASK', 'VELO_RR_SANITIZE_COLOR',
    'VELO_RR_PRESET', 'VELO_DLSS_RR_PRESET', 'VELO_RR_CAMERA_RH', 'VELO_PIPELINE_CACHE_DIR', 'VELO_SHADER_CERT'
) + $runtimeKeys + $audioInputKeys
function Read-TestRuntime(
    [int64]$RamMb,
    [string[]]$OptionLines = @(),
    [hashtable]$Inherited = @{},
    [string[]]$EnvLines = @(),
    [switch]$OnLinux
) {
    $here = Join-Path $temp 'runtime-options'
    $null = New-Item -ItemType Directory -Path $here -Force
    $optionsPath = Join-Path $here 'options.ini'
    [IO.File]::WriteAllLines($optionsPath, $OptionLines)
    [IO.File]::WriteAllLines((Join-Path $here 'env.ini'), $EnvLines)
    $opt = (Read-TestOptions $optionsPath).Values
    $OverrideRamMb = $RamMb
    $onLinux = $OnLinux.IsPresent

    . (Get-TestFunction $launch 'Get-HostRamMb')
    . (Get-TestFunction $launch 'Apply-MemoryRuntimeDefaults')
    . (Get-TestFunction $launch 'Resolve-MimallocPurgeDelay')
    $names = $runtimeKeys + @('VELO_LIGHTING_SPLIT', 'VELO_LIGHTING_SPLIT_3WAY', 'MIMALLOC_PURGE_DELAY')
    $previous = @{}
    foreach ($name in $names) {
        $previous[$name] = [Environment]::GetEnvironmentVariable($name)
        [Environment]::SetEnvironmentVariable($name, $Inherited[$name])
    }
    function Get-ChildItem { $names -like 'VELO_*' | ForEach-Object { Get-Item "env:$_" -ErrorAction SilentlyContinue } }

    try {
        foreach ($pattern in @(
            '^\$runtimeDefaults =', '^\$hostRamMb =', '^Apply-MemoryRuntimeDefaults ',
            '^Get-ChildItem env:VELO_\*', '^foreach \(\$key in \$runtimeDefaults\.Keys\)',
            '^\$miPurge =', '^if \(\$miPurge\)',
            '^Set-EnvIni \(Join-Path \$here'
        )) {
            . (Get-TestStatement $launch $pattern)
        }
        $result = @{}
        foreach ($name in $names) { $result[$name] = [Environment]::GetEnvironmentVariable($name) }
        $result
    } finally {
        foreach ($name in $names) { [Environment]::SetEnvironmentVariable($name, $previous[$name]) }
    }
}

$saved = @{}
$temp = Join-Path ([IO.Path]::GetTempPath()) ('velo-launch-' + [guid]::NewGuid())
$null = New-Item -ItemType Directory -Path $temp
try {
    foreach ($name in $envNames) {
        $saved[$name] = [Environment]::GetEnvironmentVariable($name)
        [Environment]::SetEnvironmentVariable($name, $null)
    }
    $envIni = Join-Path $temp 'env.ini'
    $optsIni = Join-Path $temp 'options.ini'
    $bundled = Join-Path $LauncherRoot 'options.ini'

    Test-Case 'env.ini accepts ASCII I under tr-TR and rejects non-ASCII names' {
        $thread = [Threading.Thread]::CurrentThread
        $culture = $thread.CurrentCulture
        $uiCulture = $thread.CurrentUICulture
        try {
            $thread.CurrentCulture = [Globalization.CultureInfo]::GetCultureInfo('tr-TR')
            $thread.CurrentUICulture = $thread.CurrentCulture
            $env:VELO_W6_REMOVE = 'old'
            $nonAscii = 'VELO_W6_' + [char]0x0131
            [IO.File]::WriteAllLines($envIni, @(
                'VELO_W6_INPUT = on # comment', 'VELO_W6_lower = kept',
                'VELO_W6_REMOVE =', "$nonAscii = rejected"
            ))
            Set-EnvIni $envIni
            Assert-Equal 'on' $env:VELO_W6_INPUT
            Assert-Equal 'kept' $env:VELO_W6_lower
            Assert-Equal $null $env:VELO_W6_REMOVE
            Assert-Equal $null ([Environment]::GetEnvironmentVariable($nonAscii))
            $envBox = @{ Text = 'VELO_W6_INPUT = on # comment' }
            $preview = Get-EnvLines
            Assert-Equal 'VELO_W6_INPUT' $preview[0][0]
            Assert-Equal 'on' $preview[0][1]
        } finally {
            $thread.CurrentCulture = $culture
            $thread.CurrentUICulture = $uiCulture
        }
    }

    Test-Case 'system checks default on, off keeps the logged speed without warnings' {
        Assert-Equal 'on' (Read-TestOptions $bundled).Values.system_checks
        [IO.File]::WriteAllText($optsIni, '')
        Assert-Equal 'on' (Read-TestOptions $optsIni).Values.system_checks
        [IO.File]::WriteAllText($optsIni, 'system_checks = off')
        $checks = (Read-TestOptions $optsIni).Values.system_checks
        Assert-Equal 'off' $checks
        $card = @{ Name = 'NVIDIA GeForce'; DriverVersion = '31.0.15.5186' }
        $dimm = @{ FormFactor = 8; SMBIOSMemoryType = 34; ConfiguredClockSpeed = 4800; Speed = 6000 }
        $result = Get-SystemStatus $card $dimm $checks
        Assert-Equal 0 $result.Warnings.Count
        Assert-Equal 4800 $result.Speed
        Assert-Equal 2 (Get-SystemStatus $card $dimm 'on').Warnings.Count
        Assert-Equal $true ($launcher.Extent.Text.Contains("Add-Choice 'system_checks' 'Driver & XMP/EXPO check'"))
    }

    Test-Case 'NVIDIA driver branch uses the last five WDDM digits' {
        $card = @{ Name = 'NVIDIA GeForce'; DriverDate = [datetime]::Today }
        foreach ($pair in @(@('551.86', '551.86'), @('31.0.15.5186', '551.86'), @('572.00', '572.00'), @('576.52', '576.52'),
                @('32.0.15.7216', '572.16'), @('32.0.15.7652', '576.52'), @('621.00', '621.00'), @('32.0.16.2100', '621.00'))) {
            $card.DriverVersion = $pair[0]
            $result = Get-SystemStatus $card @() 'on'
            Assert-Equal 1 $result.Warnings.Count
            Assert-Equal $true $result.Warnings[0].Contains("($($pair[1]) is below 621.01)")
        }
        foreach ($v in '621.01', '621.47', '32.0.16.2101', '32.0.16.2147') {
            $card.DriverVersion = $v
            Assert-Equal 0 (Get-SystemStatus $card @() 'on').Warnings.Count
        }
    }

    Test-Case 'driver age applies to discrete adapters only after 180 days' {
        foreach ($name in 'NVIDIA GeForce', 'AMD Radeon RX 7900 XT', 'Intel(R) Arc(TM) A770 Graphics') {
            $card = @{ Name = $name; DriverVersion = '621.47'; DriverDate = [datetime]::Today.AddDays(-180) }
            Assert-Equal 0 (Get-SystemStatus $card @() 'on').Warnings.Count
            $card.DriverDate = [datetime]::Today.AddDays(-181)
            Assert-Equal 1 (Get-SystemStatus $card @() 'on').Warnings.Count
            $card.DriverDate = $card.DriverDate.ToString('yyyyMMddHHmmss') + '.000000+000'
            Assert-Equal 1 (Get-SystemStatus $card @() 'on').Warnings.Count
            $card.DriverDate = 'unknown'
            Assert-Equal 0 (Get-SystemStatus $card @() 'on').Warnings.Count
        }
        foreach ($name in 'Intel(R) UHD Graphics', 'Intel(R) Arc(TM) Graphics', 'AMD Radeon 780M Graphics') {
            $card = @{ Name = $name; DriverDate = [datetime]::Today.AddDays(-500) }
            Assert-Equal 0 (Get-SystemStatus $card @() 'on').Warnings.Count
        }
    }

    Test-Case 'desktop DDR thresholds, rated SODIMM and soldered or unknown memory' {
        foreach ($row in @(
            @(8,34,4800,4800,1), @(8,34,6000,6000,0), @(8,26,2400,2400,1), @(8,26,3600,3600,0),
            @(8,0,4800,4800,1), @(8,0,2133,2133,1), @(8,34,5200,6000,1), @(8,34,0,6000,0),
            @(12,34,4800,6000,1), @(12,34,4800,4800,0), @(8,35,4800,6400,0), @(12,30,2133,3200,0),
            @(13,34,4800,6000,0), @(0,0,4800,6000,0)
        )) {
            $dimm = @{ FormFactor = $row[0]; SMBIOSMemoryType = $row[1]; ConfiguredClockSpeed = $row[2]; Speed = $row[3] }
            $result = Get-SystemStatus @() @($dimm, $dimm) 'on'
            Assert-Equal $row[4] $result.Warnings.Count
            if ($row[4]) { Assert-Equal $true $result.Warnings[0].Contains('XMP/EXPO/DOCP') }
        }
    }

    Test-Case 'startup console and system.log warn together, speed logged even with checks off' {
        $logBlock = Get-TestStatement $launch '(?s)^if \(\$onLinux\).*?Receive-MemoryRead'
        $onLinux = $false
        $logs = $temp
        $exe = Join-Path $temp 'velo.exe'
        function Get-Gpus { [pscustomobject]@{ Name = 'NVIDIA GeForce'; DriverVersion = '31.0.15.5186' } }
        function Get-CimInstance($ClassName) {
            if ($ClassName -eq 'Win32_Processor') { return @{ Name = 'CPU' } }
            @{ TotalVisibleMemorySize = 32MB; TotalVirtualMemorySize = 48MB }
        }
        function Receive-MemoryRead { @{ ConfiguredClockSpeed = 4800; Speed = 6000; FormFactor = 8; SMBIOSMemoryType = 34 } }
        foreach ($checks in 'on','off') {
            $opt = @{ system_checks = $checks }
            $console = @(& $logBlock 6>&1 | ForEach-Object { "$_" })
            $lines = Get-Content (Join-Path $temp 'system.log')
            $count = if ($checks -eq 'on') { 2 } else { 0 }
            Assert-Equal $count @($console -match '^WARNING:').Count
            Assert-Equal $count @($lines -match '^WARNING:').Count
            Assert-Equal 1 @($lines -match '^ram:.*GB \(4800 MT/s\)').Count
        }
    }

    Test-Case 'Diagnostics starts disabled without a query, toggles warnings and clears the Setup notice' {
        . (Get-TestFunction $launcher 'Update-SystemNotice')
        function Get-Choice { $selected }
        function Start-MemoryRead { $script:reads++ }
        $script:reads = 0
        $script:setupText = 'Setup'
        $systemAdapters = @(@{ Name = 'NVIDIA GeForce'; DriverVersion = '31.0.15.5186' })
        $systemNotice = @{}
        $setupHint = @{}
        $selected = 'off'
        Update-SystemNotice
        Assert-Equal 0 $script:reads
        Assert-Equal '' $systemNotice.Text
        $selected = 'on'
        Update-SystemNotice
        Assert-Equal 1 $script:reads
        Assert-Equal $true $systemNotice.Text.Contains('551.86')
        Assert-Equal $systemNotice.Text $setupHint.Text
        $selected = 'off'
        Update-SystemNotice
        Assert-Equal '' $systemNotice.Text
        Assert-Equal 'Setup' $setupHint.Text
    }

    Test-Case 'missing memory provider cannot stop launch' {
        $result = Get-SystemStatus @() @() 'on'
        Assert-Equal 0 $result.Warnings.Count
        Assert-Equal $null $result.Speed
        if (-not (Get-Command Get-CimInstance -ErrorAction SilentlyContinue)) {
            $read = Start-MemoryRead
            Assert-Equal $true ([bool]$read)
            Assert-Equal 0 @(Receive-MemoryRead $read 2000).Count
        }
    }

    Test-Case 'haptics defaults and packaged options both launch at +8 dB and explicit +20 dB works (#17)' {
        foreach ($file in @($optsIni, $bundled)) {
            $options = Read-TestOptions $file
            Set-ControllerAndMfgEnvironment $options.Values
            Assert-Equal '8' $env:VELO_HAPTICS_GAIN_DB
        }
        [IO.File]::WriteAllText($optsIni, 'ds_haptics_gain = 20')
        $explicit20 = Read-TestOptions $optsIni
        Set-ControllerAndMfgEnvironment $explicit20.Values
        Assert-Equal '20' $env:VELO_HAPTICS_GAIN_DB
        Assert-Equal $true ($launcher.Extent.Text.Contains("+8 dB (default)"))
    }

    Test-Case 'explicit controller options reach the engine' {
        [IO.File]::WriteAllLines($optsIni, @(
            'ds_haptics_gain = 8', 'ds_trigger_strength = WEAK', 'ds_triggers = off',
            'ds_haptics = off', 'ds_lightbar = red', 'ds_trigger_rumble = wall'
        ))
        $options = Read-TestOptions $optsIni
        Set-ControllerAndMfgEnvironment $options.Values
        Assert-Equal '8' $env:VELO_HAPTICS_GAIN_DB
        Assert-Equal 'weak' $env:VELO_DS_TRIGGER_STRENGTH
        Assert-Equal '0' $env:VELO_DS_TRIGGERS
        Assert-Equal '0' $env:VELO_DS_HAPTICS
        Assert-Equal 'red' $env:VELO_DS_LIGHTBAR
        Assert-Equal 'wall' $env:VELO_DS_TRIGGER_RUMBLE
    }

    Test-Case 'DualSense speaker, speaker gain and police radio options reach the engine' {
        $options = Read-TestOptions $bundled
        Set-ControllerAndMfgEnvironment $options.Values
        Assert-Equal $null $env:VELO_DS_SPEAKER
        Assert-Equal $null $env:VELO_DS_SPEAKER_GAIN_DB
        Assert-Equal $null $env:VELO_DS_POLICE_RADIO
        [IO.File]::WriteAllLines($optsIni, @('ds_speaker = off', 'ds_speaker_gain = -6', 'ds_police_radio = off'))
        $options = Read-TestOptions $optsIni
        Set-ControllerAndMfgEnvironment $options.Values
        Assert-Equal '0' $env:VELO_DS_SPEAKER
        Assert-Equal '-6' $env:VELO_DS_SPEAKER_GAIN_DB
        Assert-Equal '0' $env:VELO_DS_POLICE_RADIO
        [IO.File]::WriteAllLines($envIni, @('VELO_DS_SPEAKER = 1', 'VELO_DS_SPEAKER_GAIN_DB = 3'))
        Set-EnvIni $envIni
        Assert-Equal '1' $env:VELO_DS_SPEAKER
        Assert-Equal '3' $env:VELO_DS_SPEAKER_GAIN_DB
    }

    Test-Case 'MFG on and explicit off set the child environment' {
        foreach ($setting in @(@('on', '1'), @('off', '0'))) {
            [IO.File]::WriteAllText($optsIni, ('mfg_unlocker = ' + $setting[0]))
            $options = Read-TestOptions $optsIni
            Set-ControllerAndMfgEnvironment $options.Values
            Assert-Equal $setting[1] $env:VELO_MFG_UNLOCKER
        }
        $env:VELO_MFG_UNLOCKER = '1'
        $options = Read-TestOptions $bundled
        Set-ControllerAndMfgEnvironment $options.Values
        Assert-Equal '1' $env:VELO_MFG_UNLOCKER
    }

    Test-Case 'RTX 40 auto requests MFG at 3x to 6x, RTX 50 auto skips a drop-in, and on, off, env.ini and RTX 30 keep their rules' {
        $binDir = Join-Path $temp 'mfg-ada-auto\bin'
        $fgIni = Join-Path $temp 'mfg-ada-auto.ini'
        $null = New-Item -ItemType Directory -Force -Path $binDir
        $options = (Read-TestOptions $bundled).Values
        Assert-Equal 'auto' $options['mfg_unlocker']
        $emptyOverrides = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
        $clear = { Remove-Item Env:VELO_MFG_UNLOCKER, Env:VELO_MFG_UNLOCKER_DLL, Env:VELO_FRAME_GENERATOR, Env:VELO_FRAME_GENERATION, Env:VELO_FG_BACKEND, Env:VELO_FRAME_WARP, Env:VELO_STREAMLINE_DIR, Env:VELO_DLSS_PATH -ErrorAction SilentlyContinue }
        $launchWith = {
            param($setting, $multiplier, $generator, $gpuName, $overrides)
            & $clear
            $options['mfg_unlocker'] = $setting
            [IO.File]::WriteAllLines($fgIni, @("frame_generation = $multiplier", "frame_generator = $generator"))
            Set-ControllerAndMfgEnvironment $options
            Set-FrameGenerationEnvironment $options $fgIni $binDir $gpuName $false $overrides
        }
        try {
            Assert-Equal $false (Test-MfgUnlockerDll $binDir)
            foreach ($gpuName in 'NVIDIA GeForce RTX 4070', 'NVIDIA GeForce RTX 4080 SUPER', 'NVIDIA GeForce RTX 4090') {
                foreach ($multiplier in 'off', '2x', '3x', '4x', '5x', '6x') {
                    $multi = $multiplier -in '3x', '4x', '5x', '6x'
                    & $launchWith 'auto' $multiplier 'default' $gpuName $emptyOverrides
                    Assert-Equal $(if ($multi) { '1' } else { $null }) $env:VELO_MFG_UNLOCKER
                    Assert-Equal $null $env:VELO_FRAME_GENERATOR
                    & $launchWith 'on' $multiplier 'default' $gpuName $emptyOverrides
                    Assert-Equal '1' $env:VELO_MFG_UNLOCKER
                    & $launchWith 'off' $multiplier 'default' $gpuName $emptyOverrides
                    Assert-Equal '0' $env:VELO_MFG_UNLOCKER
                    Assert-Equal $null $env:VELO_FRAME_GENERATOR
                }
                & $clear
                $env:VELO_FRAME_GENERATION = '4X'
                $options['mfg_unlocker'] = 'auto'
                [IO.File]::WriteAllLines($fgIni, @('frame_generation = 2x', 'frame_generator = default'))
                Set-FrameGenerationEnvironment $options $fgIni $binDir $gpuName $false $emptyOverrides
                Assert-Equal '1' $env:VELO_MFG_UNLOCKER
                Assert-Equal $true (Test-MfgUnlockerAvailable $gpuName $binDir)
            }

            & $clear
            $env:VELO_MFG_UNLOCKER = '0'
            $options['mfg_unlocker'] = 'auto'
            [IO.File]::WriteAllLines($fgIni, @('frame_generation = 4x', 'frame_generator = default'))
            Set-ControllerAndMfgEnvironment $options
            Set-FrameGenerationEnvironment $options $fgIni $binDir 'NVIDIA GeForce RTX 4090' $false $emptyOverrides
            Assert-Equal '0' $env:VELO_MFG_UNLOCKER

            $envIniOverrides = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
            [void]$envIniOverrides.Add('VELO_MFG_UNLOCKER')
            & $launchWith 'auto' '4x' 'default' 'NVIDIA GeForce RTX 4090' $envIniOverrides
            Assert-Equal $null $env:VELO_MFG_UNLOCKER

            foreach ($multiplier in '3x', '4x') {
                & $launchWith 'auto' $multiplier 'default' 'NVIDIA GeForce RTX 3080' $emptyOverrides
                Assert-Equal $null $env:VELO_MFG_UNLOCKER
                Assert-Equal 'mvfg' $env:VELO_FRAME_GENERATOR
                & $launchWith 'auto' $multiplier 'default' 'NVIDIA GeForce RTX 5090' $emptyOverrides
                Assert-Equal $null $env:VELO_MFG_UNLOCKER
                Assert-Equal $null $env:VELO_FRAME_GENERATOR
            }
            Assert-Equal $false (Test-MfgUnlockerAvailable 'NVIDIA GeForce RTX 3080' $binDir)

            $streamlineDir = Join-Path $binDir 'streamline'
            $null = New-Item -ItemType Directory -Force -Path $streamlineDir
            foreach ($file in 'sl.interposer.dll', 'sl.common.dll', 'sl.dlss_g.dll', 'sl.reflex.dll', 'sl.pcl.dll') {
                [IO.File]::WriteAllText((Join-Path $streamlineDir $file), '')
            }
            & $launchWith 'auto' '3x' 'skodar' 'NVIDIA GeForce RTX 4070' $emptyOverrides
            Assert-Equal $null $env:VELO_MFG_UNLOCKER
            Assert-Equal $null $env:VELO_FG_BACKEND
            & $launchWith 'on' '3x' 'skodar' 'NVIDIA GeForce RTX 4070' $emptyOverrides
            Assert-Equal '1' $env:VELO_MFG_UNLOCKER
            Assert-Equal 'native' $env:VELO_FG_BACKEND
            & $launchWith 'auto' '2x' 'skodar' 'NVIDIA GeForce RTX 4070' $emptyOverrides
            Assert-Equal $null $env:VELO_MFG_UNLOCKER
            Assert-Equal $null $env:VELO_FG_BACKEND
            Remove-Item -LiteralPath $streamlineDir -Recurse -Force

            $menuStyle = Join-Path (Split-Path -Parent $fgIni) 'menu_style.ini'
            foreach ($menu in @(@('mfg_unlocker = 0', '0'), @('mfg_unlocker=1', '1'), @("mfg_unlocker = 1`nmfg_unlocker = 0", '0'), @('mfg_unlocker = auto', ''), @('mfg_unlocker =', ''))) {
                [IO.File]::WriteAllText($menuStyle, $menu[0])
                Assert-Equal $menu[1] (Get-MenuMfgUnlocker $fgIni)
                & $launchWith 'auto' '4x' 'default' 'NVIDIA GeForce RTX 4090' $emptyOverrides
                Assert-Equal $(if ($menu[1]) { $null } else { '1' }) $env:VELO_MFG_UNLOCKER
            }
            [IO.File]::WriteAllText($menuStyle, 'MFG_UNLOCKER = 0')
            Assert-Equal '' (Get-MenuMfgUnlocker $fgIni)
            [IO.File]::WriteAllText($menuStyle, 'mfg_unlocker = 1')
            & $launchWith 'auto' '3x' 'default' 'NVIDIA GeForce RTX 3080' $emptyOverrides
            Assert-Equal $null $env:VELO_MFG_UNLOCKER
            Assert-Equal 'mvfg' $env:VELO_FRAME_GENERATOR
            Remove-Item -LiteralPath $menuStyle -Force
            Assert-Equal '' (Get-MenuMfgUnlocker $fgIni)

            [IO.File]::WriteAllText((Join-Path $binDir 'winmm.dll'), '')
            Assert-Equal $true (Test-MfgUnlockerDll $binDir)
            & $launchWith 'auto' '4x' 'default' 'NVIDIA GeForce RTX 5090' $emptyOverrides
            Assert-Equal $null $env:VELO_MFG_UNLOCKER
            & $launchWith 'on' '4x' 'default' 'NVIDIA GeForce RTX 5090' $emptyOverrides
            Assert-Equal '1' $env:VELO_MFG_UNLOCKER
            foreach ($gpuName in 'NVIDIA GeForce RTX 3080', 'NVIDIA GeForce RTX 4070') {
                & $launchWith 'auto' '2x' 'default' $gpuName $emptyOverrides
                Assert-Equal $null $env:VELO_MFG_UNLOCKER   # No Streamline runtime.
            }

            $null = New-Item -ItemType Directory -Force -Path $streamlineDir
            foreach ($file in 'sl.interposer.dll', 'sl.common.dll', 'sl.dlss_g.dll', 'sl.reflex.dll', 'sl.pcl.dll') {
                [IO.File]::WriteAllText((Join-Path $streamlineDir $file), '')
            }
            foreach ($menu in @(@('1', $null, 'native'), @('0', 'mvfg', $null))) {
                [IO.File]::WriteAllText($menuStyle, "mfg_unlocker = $($menu[0])")
                & $launchWith 'auto' '3x' 'default' 'NVIDIA GeForce RTX 3080' $emptyOverrides
                Assert-Equal $null $env:VELO_MFG_UNLOCKER
                Assert-Equal $menu[1] $env:VELO_FRAME_GENERATOR
                & $launchWith 'auto' '2x' 'skodar' 'NVIDIA GeForce RTX 4070' $emptyOverrides
                Assert-Equal $null $env:VELO_MFG_UNLOCKER
                Assert-Equal $menu[2] $env:VELO_FG_BACKEND
            }
        } finally {
            & $clear
            Remove-Item -LiteralPath (Join-Path $binDir 'winmm.dll') -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath (Join-Path (Split-Path -Parent $fgIni) 'menu_style.ini') -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath (Join-Path $binDir 'streamline') -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

    Test-Case 'External MFG auto requires saved 2x or higher Streamline DLSS' {
        $binDir = Join-Path $temp 'mfg-streamline-gate'
        $runtime = Join-Path $binDir 'streamline'
        $null = New-Item -ItemType Directory -Force -Path $runtime
        [IO.File]::WriteAllText((Join-Path $binDir 'winmm.dll'), '')
        foreach ($file in 'sl.interposer.dll', 'sl.common.dll', 'sl.dlss_g.dll', 'sl.reflex.dll', 'sl.pcl.dll') {
            [IO.File]::WriteAllText((Join-Path $runtime $file), '')
        }
        $settings = Join-Path $temp 'mfg-streamline-gate.ini'
        $options = (Read-TestOptions $bundled).Values
        $overrides = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
        $names = 'VELO_FRAME_GENERATION', 'VELO_FRAME_GENERATOR', 'VELO_FG_BACKEND', 'VELO_MFG_UNLOCKER',
            'VELO_MFG_UNLOCKER_DLL', 'VELO_STREAMLINE_DIR', 'VELO_DLSS_PATH', 'VELO_FRAME_WARP', 'VELO_XESS_FG'
        $before = @{}
        try {
            foreach ($name in $names) {
                $before[$name] = [Environment]::GetEnvironmentVariable($name)
                [Environment]::SetEnvironmentVariable($name, $null)
            }
            foreach ($case in @(
                @('off', 'dlss', 'streamline', $null),
                @('1x', 'dlss', 'streamline', $null),
                @('2x', 'fsr', 'streamline', $null),
                @('2x', 'xess', 'streamline', $null),
                @('2x', 'mvfg', 'streamline', $null),
                @('2x', 'dlss', 'dlss_ngx', $null),
                @('2x', 'dlss', 'streamline', '1'),
                @('4x', 'default', '', '1')
            )) {
                $env:VELO_MFG_UNLOCKER = $null
                $env:VELO_FRAME_GENERATOR = $null
                $env:VELO_FG_BACKEND = $case[2]
                [IO.File]::WriteAllLines($settings, @("frame_generation = $($case[0])", "frame_generator = $($case[1])"))
                Set-FrameGenerationEnvironment $options $settings $binDir 'NVIDIA GeForce RTX 3080' $false $overrides
                Assert-Equal $case[3] $env:VELO_MFG_UNLOCKER
                Assert-Equal $null $env:VELO_FRAME_GENERATOR
            }
            $env:VELO_MFG_UNLOCKER = $null
            $env:VELO_FRAME_GENERATION = 'off'
            Set-FrameGenerationEnvironment $options $settings $binDir 'NVIDIA GeForce RTX 3080' $false $overrides
            Assert-Equal $null $env:VELO_MFG_UNLOCKER
        } finally {
            foreach ($name in $names) { [Environment]::SetEnvironmentVariable($name, $before[$name]) }
        }
    }

    Test-Case 'MFG Unlocker auto leaves the unlocker off when Skodar is the frame generator, and on still turns it on' {
        $binDir = Join-Path $temp 'mfg-skodar-auto\bin'
        $fgIni = Join-Path $temp 'mfg-skodar-auto.ini'
        $null = New-Item -ItemType Directory -Force -Path $binDir
        [IO.File]::WriteAllText((Join-Path $binDir 'winmm.dll'), '')
        $options = (Read-TestOptions $bundled).Values
        $clear = { Remove-Item Env:VELO_MFG_UNLOCKER, Env:VELO_MFG_UNLOCKER_DLL, Env:VELO_FRAME_GENERATOR, Env:VELO_FRAME_GENERATION, Env:VELO_FG_BACKEND, Env:VELO_FRAME_WARP -ErrorAction SilentlyContinue }
        $emptyOverrides = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
        $launchWith = {
            param($setting, $multiplier, $generator, $gpuName)
            & $clear
            $options['mfg_unlocker'] = $setting
            [IO.File]::WriteAllLines($fgIni, @("frame_generation = $multiplier", "frame_generator = $generator"))
            Set-ControllerAndMfgEnvironment $options
            Set-FrameGenerationEnvironment $options $fgIni $binDir $gpuName $false $emptyOverrides
        }
        try {
            Assert-Equal $true (Test-MfgUnlockerDll $binDir)
            foreach ($gpuName in 'NVIDIA GeForce RTX 2080', 'NVIDIA GeForce RTX 3080', 'NVIDIA GeForce RTX 4070', 'NVIDIA GeForce RTX 4090') {
                foreach ($multiplier in '2x', '3x', '4x') {
                    & $launchWith 'auto' $multiplier 'Skodar ; user choice' $gpuName
                    Assert-Equal $null $env:VELO_MFG_UNLOCKER
                    Assert-Equal $null $env:VELO_FG_BACKEND
                    & $launchWith 'on' $multiplier 'skodar' $gpuName
                    Assert-Equal '1' $env:VELO_MFG_UNLOCKER
                    & $launchWith 'off' $multiplier 'skodar' $gpuName
                    Assert-Equal '0' $env:VELO_MFG_UNLOCKER
                }
            }
            & $clear
            $env:VELO_FRAME_GENERATOR = 'skodar'
            $options['mfg_unlocker'] = 'auto'
            [IO.File]::WriteAllLines($fgIni, @('frame_generation = 4x', 'frame_generator = default'))
            Assert-Equal 'skodar' (Get-ChosenFrameGenerator $fgIni)
            Set-ControllerAndMfgEnvironment $options
            Set-FrameGenerationEnvironment $options $fgIni $binDir 'NVIDIA GeForce RTX 4070' $false $emptyOverrides
            Assert-Equal $null $env:VELO_MFG_UNLOCKER
            & $clear
            Assert-Equal 'default' (Get-ChosenFrameGenerator $fgIni)
        } finally {
            & $clear
            Remove-Item -LiteralPath (Split-Path -Parent $binDir) -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

    Test-Case 'env.ini has final precedence over launcher choices' {
        [IO.File]::WriteAllLines($envIni, @('VELO_HAPTICS_GAIN_DB = 12', 'VELO_DS_TRIGGER_STRENGTH =', 'VELO_MFG_UNLOCKER = 0'))
        Set-EnvIni $envIni
        Assert-Equal '12' $env:VELO_HAPTICS_GAIN_DB
        Assert-Equal $null $env:VELO_DS_TRIGGER_STRENGTH
        Assert-Equal '0' $env:VELO_MFG_UNLOCKER
    }

    Test-Case 'depth of field defaults to on and off sets VELO_DOF=0 without clobbering VELO_SKIP_PIPELINES (#108)' {
        $applyDof = Get-TestStatement $launch '^if \(\$opt\[''depth_of_field''\]'
        $env:VELO_SKIP_PIPELINES = 'deadbeef00000001'
        try {
            foreach ($line in @('', 'depth_of_field = on', 'depth_of_field = off')) {
                [Environment]::SetEnvironmentVariable('VELO_DOF', $null)
                [IO.File]::WriteAllText($optsIni, $line)
                $opt = (Read-TestOptions $optsIni).Values
                . $applyDof
                Assert-Equal 'deadbeef00000001' $env:VELO_SKIP_PIPELINES
                if ($line -like '*off') {
                    Assert-Equal '0' $env:VELO_DOF
                } else {
                    Assert-Equal 'on' $opt.depth_of_field
                    Assert-Equal $null $env:VELO_DOF
                }
            }
            # Pre-set shell VELO_DOF is respected; env.ini still has final precedence.
            $env:VELO_DOF = '1'
            [IO.File]::WriteAllText($optsIni, 'depth_of_field = off')
            $opt = (Read-TestOptions $optsIni).Values
            . $applyDof
            Assert-Equal '1' $env:VELO_DOF
            Assert-Equal $true ($launch.Extent.Text.IndexOf($applyDof.ToString()) -lt $launch.Extent.Text.IndexOf('Set-EnvIni (Join-Path'))
            [IO.File]::WriteAllText($envIni, 'VELO_DOF = 0')
            Set-EnvIni $envIni
            Assert-Equal '0' $env:VELO_DOF
            [IO.File]::WriteAllText($envIni, 'VELO_DOF =')
            Set-EnvIni $envIni
            Assert-Equal $null $env:VELO_DOF
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_SKIP_PIPELINES', $null)
            [Environment]::SetEnvironmentVariable('VELO_DOF', $null)
        }
    }

    Test-Case 'heat haze off adds its three shaders to VELO_SKIP_PIPELINES after env.ini and keeps the hashes already there' {
        $applyHeat = Get-TestStatement $launch '^if \(\$opt\[''launcher_heatwave''\]'
        $environmentOverrides = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
        . (Get-TestFunction $launch 'Add-SkipPipelines')
        $heat = '0ae87df57872cddb,a9f81cb27f8acf70,731a39171b568298'
        try {
            foreach ($case in @(
                    @('', $null, $null),
                    @('launcher_heatwave = on', 'deadbeef00000001', 'deadbeef00000001'),
                    @('launcher_heatwave = off', $null, $heat),
                    @('launcher_heatwave = off', 'deadbeef00000001', "deadbeef00000001,$heat"),
                    @('launcher_heatwave = off', ' deadbeef00000001 , A9F81CB27F8ACF70,DEADBEEF00000001 ', 'deadbeef00000001,a9f81cb27f8acf70,0ae87df57872cddb,731a39171b568298'))) {
                [IO.File]::WriteAllText($optsIni, $case[0])
                $opt = (Read-TestOptions $optsIni).Values
                [Environment]::SetEnvironmentVariable('VELO_SKIP_PIPELINES', $case[1])
                . $applyHeat
                Assert-Equal $case[2] $env:VELO_SKIP_PIPELINES
            }
            Assert-Equal 'on' (Read-TestOptions $bundled).Values['launcher_heatwave']
            [IO.File]::WriteAllText($optsIni, 'launcher_heatwave = off')
            $opt = (Read-TestOptions $optsIni).Values
            [IO.File]::WriteAllText($envIni, 'VELO_SKIP_PIPELINES = deadbeef00000002')
            Set-EnvIni $envIni $environmentOverrides
            . $applyHeat
            Assert-Equal "deadbeef00000002,$heat" $env:VELO_SKIP_PIPELINES
            . $applyHeat
            Assert-Equal "deadbeef00000002,$heat" $env:VELO_SKIP_PIPELINES
            [IO.File]::WriteAllText($envIni, 'VELO_SKIP_PIPELINES =')
            Set-EnvIni $envIni $environmentOverrides
            . $applyHeat
            Assert-Equal $null $env:VELO_SKIP_PIPELINES
            $text = $launch.Extent.Text
            Assert-Equal $true ($text.IndexOf($applyHeat.ToString()) -gt $text.IndexOf('Set-EnvIni (Join-Path'))
            Assert-Equal $true ($launcher.Extent.Text.Contains("Add-Choice 'launcher_heatwave' 'Heat haze'"))
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_SKIP_PIPELINES', $null)
        }
    }

    Test-Case 'Ultra global illumination is off by default and on exports VELO_RT_GI_ULTRA=1' {
        $applyGi = Get-TestStatement $launch '^if \(\$opt\[''rt_gi_ultra''\]'
        try {
            foreach ($case in @(@('', $null), @('rt_gi_ultra = off', $null), @('rt_gi_ultra = on', '1'))) {
                [Environment]::SetEnvironmentVariable('VELO_RT_GI_ULTRA', $null)
                [IO.File]::WriteAllText($optsIni, $case[0])
                $opt = (Read-TestOptions $optsIni).Values
                . $applyGi
                Assert-Equal $case[1] $env:VELO_RT_GI_ULTRA
            }
            Assert-Equal 'off' (Read-TestOptions $bundled).Values['rt_gi_ultra']
            Assert-Equal $true ($launcher.Extent.Text.Contains("Add-Choice 'rt_gi_ultra'"))
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_RT_GI_ULTRA', $null)
        }
    }

    Test-Case 'RT tuning off leaves VELO_RT_ULTRA unset so the stock denoiser and the saved F10 choice stay in charge' {
        $applyRt = Get-TestStatement $launch '^if \(\$opt\[''rt_ultra''\]'
        try {
            foreach ($case in @(
                @('', $null, $null), @('rt_ultra = off', $null, $null), @('rt_ultra = crisp', $null, 'crisp'),
                @('rt_ultra = off', 'raw', 'raw'), @('rt_ultra = crisp', 'max', 'max'))) {
                [Environment]::SetEnvironmentVariable('VELO_RT_ULTRA', $case[1])
                [IO.File]::WriteAllText($optsIni, $case[0])
                $opt = (Read-TestOptions $optsIni).Values
                . $applyRt
                Assert-Equal $case[2] $env:VELO_RT_ULTRA
            }
            Assert-Equal 'off' (Read-TestOptions $bundled).Values['rt_ultra']
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_RT_ULTRA', $null)
        }
    }

    Test-Case 'only depth of field moves out of the hidden Game controls' {
        $text = $launcher.Extent.Text
        $game = $text.IndexOf("New-Page 'Game'")
        $start = $text.IndexOf('Start-Group', $game)
        $stop = $text.IndexOf('Set-GroupVisible (Stop-Group) $false', $start)
        $reset = $text.IndexOf('$script:y = $script:deadY', $stop)
        $effects = $text.IndexOf("Add-Heading 'Effects'", $reset)
        $rt = $text.IndexOf("Add-Heading 'Ray tracing'", $game)
        Assert-Equal $true ($effects -gt $reset -and $effects -lt $rt)
        $hidden = @('lumasharpen','vibrance','lens_flare','letterbox','dark_edges','screen_overlay')
        foreach ($key in $hidden + @('depth_of_field', 'vignette', 'aim_vignette')) {
            $choice = "Add-Choice '$key'"
            $at = $text.IndexOf($choice)
            Assert-Equal $at $text.LastIndexOf($choice)
            if ($key -in 'depth_of_field', 'vignette', 'aim_vignette') {
                Assert-Equal $true ($at -gt $effects -and $at -lt $rt)
                if ($key -eq 'aim_vignette') {
                    Assert-Equal $true ($at -gt $text.IndexOf("Add-Choice 'vignette'"))
                } elseif ($key -eq 'vignette') {
                    Assert-Equal $true ($at -gt $text.IndexOf("Add-Choice 'depth_of_field'"))
                } else {
                    Assert-Equal $true ($text.Substring($at, $rt - $at).Contains("'on' 'Off disables depth of field"))
                }
            } else {
                Assert-Equal $true ($at -gt $start -and $at -lt $stop)
            }
        }
    }

    Test-Case 'screen vignette defaults on and exports both overrides only when off' {
        $apply = Get-TestStatement $launch '(?s)^if \(\$opt\[.vignette.\]'
        try {
            foreach ($line in @('', 'vignette = on', 'vignette = off')) {
                [IO.File]::WriteAllText($optsIni, $line)
                $opt = (Read-TestOptions $optsIni).Values
                . $apply
                $expected = if ($line -eq 'vignette = off') { '0' } else { $null }
                Assert-Equal $expected $env:VELO_VIGNETTE
                Assert-Equal $expected $env:VELO_HDR_VIGNETTE
            }
            $env:VELO_HDR_VIGNETTE = '0.25'
            . $apply
            Assert-Equal '0.25' $env:VELO_HDR_VIGNETTE
        } finally {
            Remove-Item Env:VELO_VIGNETTE, Env:VELO_HDR_VIGNETTE -ErrorAction SilentlyContinue
        }
    }

    Test-Case 'launcher keeps the UTF-8 BOM' {
        $bytes = [IO.File]::ReadAllBytes((Join-Path $Bin 'launcher.ps1'))
        Assert-Equal 'EF-BB-BF' ([BitConverter]::ToString($bytes, 0, 3))
        $strictUtf8 = [Text.UTF8Encoding]::new($true, $true)
        $null = $strictUtf8.GetString($bytes)
    }

    Test-Case 'RTX 40 wizard accepts the built-in MFG unlock without a proxy' {
        Assert-Equal $true (Test-MfgUnlockerAvailable 'NVIDIA GeForce RTX 4070 SUPER' $temp)
        Assert-Equal $false (Test-MfgUnlockerAvailable 'NVIDIA GeForce RTX 3080' $temp)
        $root = Join-Path $temp 'mfg-wizard'
        $binDir = Join-Path $root 'bin'
        foreach ($parent in $root, $binDir) {
            $folder = Join-Path $parent 'mfg'
            $null = New-Item -ItemType Directory -Force -Path $folder
            $dll = Join-Path $folder 'MFGUnlocker.dll'
            [IO.File]::WriteAllText($dll, '')
            Assert-Equal $true (Test-MfgUnlockerAvailable 'NVIDIA GeForce RTX 3080' $binDir)
            Assert-Equal $false (Test-MfgUnlockerAvailable 'NVIDIA GeForce RTX 5090' $binDir)
            Assert-Equal $true (Test-WizardMfgOn 'auto' 'NVIDIA GeForce RTX 3080' $binDir)
            Assert-Equal $false (Test-WizardMfgOn 'auto' 'NVIDIA GeForce RTX 5090' $binDir)
            Remove-Item -LiteralPath $dll
        }
        foreach ($gpuName in 'NVIDIA GeForce RTX 4070 SUPER', 'NVIDIA GeForce RTX 4090') {
            Assert-Equal $true (Test-WizardMfgOn 'auto' $gpuName $binDir)
            Assert-Equal $true (Test-WizardMfgOn 'on' $gpuName $binDir)
            Assert-Equal $false (Test-WizardMfgOn 'off' $gpuName $binDir)
        }
        Assert-Equal $false (Test-WizardMfgOn 'auto' 'NVIDIA GeForce RTX 3080' $binDir)
        Assert-Equal $true (Test-WizardMfgOn 'on' 'NVIDIA GeForce RTX 3080' $binDir)
        Assert-Equal $false (Test-WizardMfgOn 'auto' 'NVIDIA GeForce RTX 5090' $binDir)
    }

    Test-Case 'controller UI exposes trigger strength and omits unavailable speaker controls' {
        $choices = $launcher.FindAll({
            param($node)
            $node -is [CommandAst] -and $node.GetCommandName() -eq 'Add-Choice'
        }, $true) | ForEach-Object { $_.CommandElements[1].Value }
        Assert-Equal $true ($choices -contains 'ds_trigger_strength')
        foreach ($name in @('ds_speaker', 'ds_speaker_gain', 'ds_police_radio')) {
            Assert-Equal $false ($choices -contains $name)
        }
    }

    Test-Case 'every $dsLabels key has a matching Add-Choice control and no dead mod calls remain' {
        $choices = $launcher.FindAll({
            param($node)
            $node -is [CommandAst] -and $node.GetCommandName() -eq 'Add-Choice'
        }, $true) | ForEach-Object { $_.CommandElements[1].Value }
        $dsHash = $launcher.Find({
            param($node)
            $node -is [AssignmentStatementAst] -and $node.Left -is [VariableExpressionAst] -and $node.Left.VariablePath.UserPath -eq 'dsLabels'
        }, $true)
        Assert-Equal $true ($null -ne $dsHash)
        $dsKeys = [regex]::Matches($dsHash.Extent.Text, '(?m)^\s*([a-z0-9_]+)\s*=') | ForEach-Object { $_.Groups[1].Value }
        Assert-Equal $true ($dsKeys.Count -gt 0)
        foreach ($k in $dsKeys) {
            Assert-Equal $true ($choices -contains $k)
        }
        foreach ($dead in @('Sync-BbcBoxes', 'New-BuiltinModCard', 'New-ModCard', 'Get-ViseMods')) {
            Assert-Equal $false ($launcher.Extent.Text.Contains($dead))
        }
    }

    Test-Case 'Default and XSX disable extra sharpening, Experimental RT, and live rt_ultra overrides' {
        . (Get-TestFunction $launch 'Read-PresetSnapshot')
        foreach ($profile in @('Default', 'XSX')) {
            $preset = Read-PresetSnapshot (Join-Path $LauncherRoot "bin/presets/launcher/$profile.ini")
            Assert-Equal $true ($preset.Lines -ccontains 'upscaler_sharpening = off')
            Assert-Equal $true ($preset.Lines -ccontains 'launcher.rt_experimental = off')
            Assert-Equal $true ($preset.Lines -ccontains 'launcher.rt_ultra = off')
            Assert-Equal $true ($preset.Lines -ccontains 'launcher.dlss_preset = default')
            Assert-Equal $true ($preset.Lines -ccontains 'upscaler_mode = quality')
        }
        $seriesS = Read-PresetSnapshot (Join-Path $LauncherRoot 'bin/presets/launcher/Series S.ini')
        Assert-Equal $true ($seriesS.Lines -ccontains 'launcher.rt_ultra = off')
        Assert-Equal $true ($seriesS.Lines -ccontains 'launcher.rt_experimental = off')
        Assert-Equal $true ($seriesS.Lines -ccontains 'launcher.dlss_preset = default')
        Assert-Equal $true ($seriesS.Lines -ccontains 'upscaler_mode = balanced')
        $highEnd = Read-PresetSnapshot (Join-Path $LauncherRoot 'bin/presets/launcher/High End PC.ini')
        foreach ($expected in @(
            'launcher.dlss_preset = default',
            'launcher.rr_raw = on',
            'launcher.rt_ultra = crisp',
            'launcher.rt_experimental = off',
            'launcher.rr_rt_blend = off',
            'rr_mode = default',
            'rr_preset = default',
            'world_height_shadow_quality = default',
            'taa = default',
            'gamma = default'
        )) {
            Assert-Equal $true ($highEnd.Lines -ccontains $expected)
        }
        Assert-Equal $false ($highEnd.Lines -ccontains 'sync_interval = 2')
        Assert-Equal $false ($launch.Extent.Text -cmatch "\$env:VELO_DLSS_REACTIVE\s*=\s*'0'")
        $ps5Pro = Read-PresetSnapshot (Join-Path $LauncherRoot 'bin/presets/launcher/PS5 Pro.ini')
        foreach ($expected in @(
            'launcher._console = x',
            'launcher.resolution = monitor',
            'launcher.streamline = on',
            'launcher.dlss_preset = default',
            'launcher.rr_raw = on',
            'launcher.rt_ultra = crisp',
            'launcher.rt_experimental = off',
            'launcher.rr_rt_blend = off',
            'launcher.weather_fix = on',
            'launcher.hair_tile_shadows = on',
            'launcher.aniso_16 = on',
            'texture_streaming_quality = high',
            'resolution = default',
            'frame_rate = unlimited',
            'desired_fps = 30',
            'sync_interval = default',
            'upscaler = dlss-rr',
            'upscaler_mode = balanced',
            'rr_mode = default',
            'rr_preset = default',
            'bvh_quality = ultra',
            'global_illumination_quality = high',
            'reflection_quality = high',
            'directional_shadow_quality = high',
            'local_shadow_quality = medium',
            'ped_max_texture_quality = ultra',
            'ped_prop_max_texture_quality = ultra',
            'weapon_max_texture_quality = high',
            'max_tex_upgrades_per_frame = 20',
            'shadow_soft_shadows = high',
            'rt_directional_shadows = low',
            'vrs_enabled = off',
            'async_compute_enabled = off',
            'taa = default',
            'gamma = default',
            'world_height_shadow_quality = default'
        )) {
            Assert-Equal $true ($ps5Pro.Lines -ccontains $expected)
        }
        $ps5Cmd = [IO.File]::ReadAllText((Join-Path $LauncherRoot 'ps5-pro.cmd'))
        Assert-Equal $true ($ps5Cmd.Contains('-Profile "PS5 Pro"'))
        $defaults = Read-TestOptions $optsIni
        Assert-Equal 'off' $defaults.Values['rt_ultra']
        Assert-Equal 'off' $defaults.Values['rt_experimental']
        $packaged = Read-TestOptions $bundled
        Assert-Equal 'off' $packaged.Values['rt_ultra']
        Assert-Equal 'off' $packaged.Values['rt_experimental']
        Assert-Equal 'default' $packaged.Values['dlss_preset']
    }

    Test-Case 'An explicit DLSS preset reaches the engine and default leaves Auto selected' {
        $applyPreset = Get-TestStatement $launch '^if \(\$opt\[''dlss_preset''\]'
        $previousPreset = $env:VELO_DLSS_PRESET
        $presetIni = Join-Path $temp 'dlss-preset.ini'
        try {
            foreach ($preset in 'K', 'M', 'L', 'J', 'default', '') {
                [Environment]::SetEnvironmentVariable('VELO_DLSS_PRESET', $null)
                [IO.File]::WriteAllText($presetIni, "dlss_preset = $preset")
                $opt = (Read-TestOptions $presetIni).Values
                . $applyPreset
                $expected = if ($preset -and $preset -ne 'default') { $preset.ToLowerInvariant() }
                Assert-Equal $expected $env:VELO_DLSS_PRESET
            }

            $env:VELO_DLSS_PRESET = 'm'
            $opt['dlss_preset'] = 'k'
            . $applyPreset
            Assert-Equal 'm' $env:VELO_DLSS_PRESET
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_DLSS_PRESET', $previousPreset)
        }
    }

    Test-Case 'Skodar backend remains selectable separately from the Streamline toggle' {
        $frameGenerator = (Get-TestStatement $launcher "^Add-MakerPick 'frame_generator'.*'skodar'").ToString()
        $streamlineRow = (Get-TestStatement $launcher "^Add-Choice 'streamline'").ToString()
        Assert-Equal $true ($frameGenerator -cmatch "'skodar'")
        Assert-Equal $true ($streamlineRow -cmatch "'on'" -and $streamlineRow -cmatch "'off'")
        . (Get-TestFunction $launcher 'Update-StreamlineRow')
        $choices = [ordered]@{ streamline = @{ Enabled = $true } }
        $gameChoices = [ordered]@{ frame_generator = $null }
        function Get-GameChoice($Name) { $generator }
        $generator = 'skodar'
        Update-StreamlineRow
        Assert-Equal $false $choices.streamline.Enabled
        $generator = 'dlss'
        Update-StreamlineRow
        Assert-Equal $true $choices.streamline.Enabled
    }

    Test-Case 'launcher leaves CPU compatibility to the executable and handles 0x4E4F4350 and Zen 5 SIGILL backstop' {
        Assert-Equal $false ($launch.Extent.Text.Contains('Test-Znver5BuildCompatibility'))
        Assert-Equal $false ($launch.Extent.Text.Contains('VELO_SKIP_CPU_CHECK'))
        $cpuExit = Get-TestStatement $launch 'if \(\$p\.ExitCode -eq 0x4E4F4350'
        $exe = 'C:\velo\bin\velo-znver5.exe'
        $p = @{ ExitCode = 0 }
        Assert-Equal 0 (@(& $cpuExit 6>&1).Count)
        $p.ExitCode = 0x4E4F4350
        $message = (& $cpuExit 6>&1 | Out-String -Width 4096)
        Assert-Equal $true ($message.Contains('x86-64-v3') -and $message.Contains('bin\velo.exe'))
        $p.ExitCode = -1073741795
        $sigillMsg = (& $cpuExit 6>&1 | Out-String -Width 4096)
        Assert-Equal $true ($sigillMsg.Contains('velo-znver5.exe') -and $sigillMsg.Contains('VELO_CPU_VARIANT') -and $sigillMsg.Contains('bin\velo.exe') -and $sigillMsg.Contains('If this happened after launch') -and $sigillMsg.Contains('crashes.log'))
        $exe = 'C:\velo\bin\velo.exe'
        $p.ExitCode = 0x4E4F4350
        $v3Msg = (& $cpuExit 6>&1 | Out-String -Width 4096)
        Assert-Equal $true ($v3Msg.Contains('AVX2') -and -not $v3Msg.Contains('bin\velo.exe'))
        $p.ExitCode = -1073741795
        $v3SigillMsg = (& $cpuExit 6>&1 | Out-String -Width 4096)
        Assert-Equal $true ($v3SigillMsg.Contains('0xC000001D') -and $v3SigillMsg.Contains('in velo.exe:') -and $v3SigillMsg.Contains('AVX2') -and $v3SigillMsg.Contains('illegal-instruction trap') -and $v3SigillMsg.Contains('logs\play.log') -and $v3SigillMsg.Contains('crashes.log'))
        $exe = 'C:\velo\bin\velo-diag.exe'
        $diagSigillMsg = (& $cpuExit 6>&1 | Out-String -Width 4096)
        Assert-Equal $true ($diagSigillMsg.Contains('in velo-diag.exe:'))
        $exit = Get-TestStatement $launch '^exit \$p\.ExitCode$'
        Assert-Equal 'exit $p.ExitCode' $exit.ToString()
    }

    Test-Case 'launcher scripts carry a UTF-8 BOM' {
        foreach ($name in 'launcher.ps1', 'launch.ps1', 'gamesettings.ps1', 'setup.ps1') {
            $bytes = [IO.File]::ReadAllBytes((Join-Path $Bin $name))
            Assert-Equal 'EF-BB-BF' ([BitConverter]::ToString($bytes, 0, 3))
        }
    }

    Test-Case 'an upgrade backs up player files and keeps the live versions' {
        . (Get-TestFunction $launcher 'Backup-UpdatedSettings')
        . (Get-TestFunction $launcher 'Merge-NewBindings')
        $root = Join-Path $temp 'upgrade'
        $sourceBin = $Bin
        $Bin = Join-Path $root 'bin'
        New-Item -ItemType Directory -Force $Bin | Out-Null
        Copy-Item (Join-Path $sourceBin 'presets') $Bin -Recurse
        [IO.File]::WriteAllText((Join-Path $Bin 'version.json'), '{"version":"v0.5.0-experimental"}')
        $lastBuildFile = Join-Path $root 'last-build.txt'
        [IO.File]::WriteAllText($lastBuildFile, 'v0.4.1')
        $guideDone = Join-Path $root 'guide.done'
        $ini = Join-Path $root 'options.ini'; $envFile = Join-Path $root 'env.ini'
        $state = Join-Path $root 'launcher.ini'; $bindFile = Join-Path $root 'bindings.ini'
        $gameIni = Get-GameSettingsPath $root
        New-Item -ItemType Directory -Force (Split-Path -Parent $gameIni) | Out-Null
        $live = @($ini, $envFile, $state, $gameIni, (Join-Path $root 'mods.ini'), (Join-Path $root 'hdr-calibration.ini'))
        foreach ($file in $live) { [IO.File]::WriteAllText($file, "user value for $([IO.Path]::GetFileName($file))") }
        Backup-UpdatedSettings
        Backup-UpdatedSettings
        Assert-Equal 'v0.5.0-experimental' (Get-Content -LiteralPath $lastBuildFile)
        $backups = @(Get-ChildItem -Directory (Join-Path $root 'settings-backup'))
        Assert-Equal 1 $backups.Count
        foreach ($file in $live) {
            $name = [IO.Path]::GetFileName($file)
            $backupName = if ($file -eq $gameIni) { 'game-settings.ini' } else { $name }
            Assert-Equal "user value for $name" ([IO.File]::ReadAllText($file))
            Assert-Equal "user value for $name" ([IO.File]::ReadAllText((Join-Path $backups[0].FullName $backupName)))
        }
        Assert-Equal $false ($launcher.Extent.Text.Contains('Invoke-UpdateReset'))
        Assert-Equal $true ($launcher.Extent.Text.Contains("Set-GameChoice 'frame_rate' 'unlimited'"))
        Assert-Equal $true ($launcher.Extent.Text.Contains("Set-GameChoice 'desired_fps' '30'"))
    }

    Test-Case 'shortcut profiles apply to the template once per profile and hash' {
        $gameIni = Join-Path $temp 'profile-settings.ini'
        Copy-Item -LiteralPath (Get-GameSettingsTemplate) -Destination $gameIni
        [IO.File]::AppendAllLines($gameIni, [string[]]@('; my note', 'resolution = 1920x1080', 'borderless = off'))
        $settings = [ordered]@{ resolution = '3840x2160'; borderless = 'on'; upscaler = 'dlss-rr'; upscaler_mode = 'quality' }
        Apply-ProfileGameSettings $gameIni $settings 'High End PC hash1'
        $readValues = { (Read-GameSettingsFile $gameIni) | Where-Object Key -in $settings.Keys | Select-Object -Last 4 }
        $actual = & $readValues
        Assert-Equal 'dlss-rr' ($actual | Where-Object Key -eq 'upscaler').Value
        Assert-Equal '1920x1080' ($actual | Where-Object Key -eq 'resolution').Value
        Assert-Equal 'off' ($actual | Where-Object Key -eq 'borderless').Value
        Write-GameSettings $gameIni ([ordered]@{ upscaler_mode = 'balanced'; frame_rate = '240' })
        $edited = [IO.File]::ReadAllText($gameIni)
        Apply-ProfileGameSettings $gameIni $settings 'High End PC hash1'
        Assert-Equal $edited ([IO.File]::ReadAllText($gameIni))
        Apply-ProfileGameSettings $gameIni $settings 'High End PC hash2'
        Assert-Equal 'quality' ((& $readValues) | Where-Object Key -eq 'upscaler_mode').Value
        $settings['upscaler'] = 'dlss'
        Apply-ProfileGameSettings $gameIni $settings 'XSX hash3'
        Assert-Equal 'dlss' ((& $readValues) | Where-Object Key -eq 'upscaler').Value
        Assert-Equal 'XSX hash3' (Get-ProfileMarker $gameIni)
        Assert-Equal $true ([IO.File]::ReadAllLines($gameIni) -ccontains '; my note')
        $profile = Get-TestStatement $launch '^if \(\$Profile\)'
        Assert-Equal $true ($profile.ToString().Contains('Apply-ProfileGameSettings $gameIniPath $profGame'))
    }

    Test-Case 'a plain launch seeds unlimited with or without a prior settings file' {
        $tool = $false
        $Profile = ''
        $isFreshInstall = $true
        $plainLaunch = Get-TestStatement $launch '^if \(-not \$tool -and -not \$Profile\)'
        $gameIniPath = Join-Path $temp 'plain-launch-new.ini'
        . $plainLaunch
        $actual = [IO.File]::ReadAllLines($gameIniPath)
        foreach ($line in 'frame_rate = unlimited', 'desired_fps = 30', 'upscaler_mode = balanced') {
            Assert-Equal $true ($actual -ccontains $line)
        }

        $gameIniPath = Join-Path $temp 'plain-launch.ini'
        [IO.File]::WriteAllLines($gameIniPath, @('[picture]', 'borderless = off'))
        . $plainLaunch
        Assert-Equal $true (([IO.File]::ReadAllLines($gameIniPath)) -ccontains 'frame_rate = unlimited')
        Assert-Equal $true (([IO.File]::ReadAllLines($gameIniPath)) -ccontains 'borderless = off')

        [IO.File]::WriteAllLines($gameIniPath, @('[picture]', 'frame_rate = default', 'desired_fps = default', 'upscaler_mode = default', 'borderless = on'))
        . $plainLaunch
        $actual = [IO.File]::ReadAllLines($gameIniPath)
        foreach ($line in 'frame_rate = unlimited', 'desired_fps = default', 'upscaler_mode = default', 'borderless = on') {
            Assert-Equal $true ($actual -ccontains $line)
        }

        $gameIniPath = Join-Path $temp 'settings-from-editor.ini'
        Write-GameSettings $gameIniPath ([ordered]@{ upscaler_mode = 'native' })
        Assert-Equal 'unlimited' ((Read-GameSettingsFile $gameIniPath) | Where-Object Key -eq 'frame_rate').Value
    }

    Test-Case 'a plain launch preserves existing and migrated frame-rate overrides' {
        $tool = $false
        $Profile = ''
        $isFreshInstall = $false
        $plainLaunch = Get-TestStatement $launch '^if \(-not \$tool -and -not \$Profile\)'
        $gameIniPath = Join-Path $temp 'user-cap.ini'
        foreach ($rate in 'default', '60', '120') {
            [IO.File]::WriteAllLines($gameIniPath, @('[picture]', "frame_rate = $rate # comment", 'desired_fps = default', 'upscaler_mode = default'))
            $before = [IO.File]::ReadAllText($gameIniPath)
            . $plainLaunch
            Assert-Equal $before ([IO.File]::ReadAllText($gameIniPath))
        }

        $legacyIni = Join-Path $temp 'legacy-cap-options.ini'
        foreach ($rate in '60', '120', 'unlimited') {
            [IO.File]::WriteAllText($legacyIni, "frame_rate = $rate")
            Assert-Equal $rate (Read-TestOptions $legacyIni).Values['frame_rate']
            $gameIniPath = Join-Path $temp "migrated-cap-$rate.ini"
            Assert-Equal "frame_rate = $rate" (Move-OptionsToGame $legacyIni $gameIniPath)
            Assert-Equal 'menu' (Read-TestOptions $legacyIni).Values['frame_rate']
            . $plainLaunch
            Assert-Equal $rate ((Read-GameSettingsFile $gameIniPath) | Where-Object Key -eq 'frame_rate').Value
        }
    }

    Test-Case 'bundled presets start unlimited except Low-End and keep the configured shadow tiers, RT sun shadows and VRS (#116)' {
        foreach ($name in 'High End PC', 'PS5 Pro', 'XSX', 'Series S', 'Default') {
            $rows = [IO.File]::ReadAllLines((Join-Path (Join-Path $Bin 'presets/launcher') "$name.ini"))
            Assert-Equal $true ($rows -ccontains 'frame_rate = unlimited')
            Assert-Equal $true ($rows -ccontains 'desired_fps = 30')
            if ($name -eq 'High End PC') {
                Assert-Equal $true ($rows -ccontains 'directional_shadow_quality = ultra')
                Assert-Equal $true ($rows -ccontains 'local_shadow_quality = ultra')
                Assert-Equal $true ($rows -ccontains 'shadow_soft_shadows = ultra')
                Assert-Equal $true ($rows -ccontains 'rt_directional_shadows = default')
                Assert-Equal $true ($rows -ccontains 'vrs_enabled = off')
                Assert-Equal $true ($rows -ccontains 'async_compute_enabled = off')
            } elseif ($name -eq 'PS5 Pro') {
                Assert-Equal $true ($rows -ccontains 'directional_shadow_quality = high')
                Assert-Equal $true ($rows -ccontains 'local_shadow_quality = medium')
                Assert-Equal $true ($rows -ccontains 'shadow_soft_shadows = high')
                Assert-Equal $true ($rows -ccontains 'rt_directional_shadows = low')
                Assert-Equal $true ($rows -ccontains 'vrs_enabled = off')
                Assert-Equal $true ($rows -ccontains 'async_compute_enabled = off')
            }
        }
        $lowEndRows = [IO.File]::ReadAllLines((Join-Path $Bin 'presets/launcher/Low-End (6 GB).ini'))
        Assert-Equal $true ($lowEndRows -ccontains 'frame_rate = 30')
    }

    Test-Case 'shader heap elevation follows the selected executable' {
        . (Get-TestFunction $setup 'Set-ShaderHeap')
        function Test-Nvidia { $true }
        function Get-WantedShaderHeapMb { 2048 }
        function Get-ShaderHeapMb([string]$ExePath) { 0 }
        function Start-Process($FilePath, $ArgumentList, $Verb, [switch]$Wait, [switch]$PassThru) {
            $script:shaderHeapArgs = $ArgumentList -join ' '
            @{ ExitCode = 0 }
        }
        $SetupBin = Join-Path $temp 'heap-bin'
        New-Item -ItemType Directory -Force $SetupBin | Out-Null
        New-Item -ItemType File (Join-Path $SetupBin 'velo-znver5.exe') | Out-Null
        [void](Set-ShaderHeap -Yes -ExePath (Join-Path $SetupBin 'velo.exe'))
        Assert-Equal 'nv-profile --mb 2048' $script:shaderHeapArgs
        [void](Set-ShaderHeap -Yes -ExePath (Join-Path $SetupBin 'velo-znver5.exe'))
        Assert-Equal 'nv-profile --mb 2048 --exe velo-znver5.exe' $script:shaderHeapArgs
    }

    Test-Case 'shader heap query keeps string[] for velo.exe and variants, and UI passes active ExePath (#42)' {
        . (Get-TestFunction $setup 'Get-ShaderHeapQueryArgs')
        . (Get-TestFunction $setup 'Parse-ShaderHeapMb')
        . (Get-TestFunction $setup 'Get-ActiveVeloExe')

        # Single-element velo.exe query MUST remain [string[]] (never unwrapped to scalar [string] on PS 5.1).
        $argsDefault = Get-ShaderHeapQueryArgs ''
        Assert-Equal $true ($argsDefault -is [string[]])
        Assert-Equal 1 $argsDefault.Count
        Assert-Equal 'nv-profile' $argsDefault[0]

        $argsV3 = Get-ShaderHeapQueryArgs 'C:\velo\bin\velo.exe'
        Assert-Equal $true ($argsV3 -is [string[]])
        Assert-Equal 1 $argsV3.Count
        Assert-Equal 'nv-profile' $argsV3[0]

        $argsZ5 = Get-ShaderHeapQueryArgs 'C:\velo\bin\velo-znver5.exe'
        Assert-Equal $true ($argsZ5 -is [string[]])
        Assert-Equal 3 $argsZ5.Count
        Assert-Equal 'nv-profile --exe velo-znver5.exe' ($argsZ5 -join ' ')

        $argsAdl = Get-ShaderHeapQueryArgs 'C:\velo\bin\velo-alderlake.exe'
        Assert-Equal $true ($argsAdl -is [string[]])
        Assert-Equal 3 $argsAdl.Count
        Assert-Equal 'nv-profile --exe velo-alderlake.exe' ($argsAdl -join ' ')

        # Verify Get-ShaderHeapMb explicitly types [string[]]$nvArgs and matches both velo.exe and velo-znver5.exe output.
        Assert-Equal $true ($setup.Extent.Text.Contains('[string[]]$nvArgs = Get-ShaderHeapQueryArgs $ExePath'))
        Assert-Equal 2048 (Parse-ShaderHeapMb 'velo.exe: profile "Velo (shader heap)", shader heap 2048 MiB (0x80000000)' 'C:\velo\bin\velo.exe')
        Assert-Equal 2048 (Parse-ShaderHeapMb 'velo-znver5.exe: profile "Velo (shader heap)", shader heap 2048 MiB (0x80000000)' 'C:\velo\bin\velo-znver5.exe')
        Assert-Equal 0 (Parse-ShaderHeapMb 'velo.exe: profile "Velo (shader heap)", shader heap 2048 MiB (0x80000000)' 'C:\velo\bin\velo-znver5.exe')

        # Verify Get-ActiveVeloExe matches CPU variant and env.ini overrides cleanly.
        $activeRoot = Join-Path $temp 'active-exe-test'
        $activeBin = Join-Path $activeRoot 'bin'
        New-Item -ItemType Directory -Force $activeBin | Out-Null
        New-Item -ItemType File (Join-Path $activeBin 'velo.exe') | Out-Null
        New-Item -ItemType File (Join-Path $activeBin 'velo-znver5.exe') | Out-Null
        New-Item -ItemType File (Join-Path $activeBin 'velo-alderlake.exe') | Out-Null
        Assert-Equal (Join-Path $activeBin 'velo-znver5.exe') (Get-ActiveVeloExe -BinDir $activeBin -RootDir $activeRoot -IsZen5Override $true -IsAlderLakeOverride $false)
        Assert-Equal (Join-Path $activeBin 'velo-alderlake.exe') (Get-ActiveVeloExe -BinDir $activeBin -RootDir $activeRoot -IsZen5Override $false -IsAlderLakeOverride $true)
        Assert-Equal (Join-Path $activeBin 'velo.exe') (Get-ActiveVeloExe -BinDir $activeBin -RootDir $activeRoot -IsZen5Override $false -IsAlderLakeOverride $false)
        . (Get-TestFunction $setup 'Parse-CpuVariantOutput')
        Assert-Equal (Join-Path $activeBin 'velo-znver5.exe') (Get-ActiveVeloExe -BinDir $activeBin -RootDir $activeRoot -DetectedVariantOverride 'znver5')
        Assert-Equal (Join-Path $activeBin 'velo-alderlake.exe') (Get-ActiveVeloExe -BinDir $activeBin -RootDir $activeRoot -DetectedVariantOverride 'alderlake')
        Assert-Equal (Join-Path $activeBin 'velo.exe') (Get-ActiveVeloExe -BinDir $activeBin -RootDir $activeRoot -DetectedVariantOverride 'x86-64-v3')
        Assert-Equal (Join-Path $activeBin 'velo.exe') (Get-ActiveVeloExe -BinDir $activeBin -RootDir $activeRoot -DetectedVariantOverride 'bogus')
        [IO.File]::WriteAllText((Join-Path $activeRoot 'env.ini'), 'VELO_CPU_VARIANT = x86-64-v3')
        Assert-Equal (Join-Path $activeBin 'velo.exe') (Get-ActiveVeloExe -BinDir $activeBin -RootDir $activeRoot -IsZen5Override $true -IsAlderLakeOverride $false)

        # Verify launcher.ps1 never queries or sets shader heap without passing -ExePath.
        Assert-Equal $false ([regex]::IsMatch($launcher.Extent.Text, 'Get-ShaderHeapMb(?!\s+-ExePath)'))
        Assert-Equal $false ([regex]::IsMatch($launcher.Extent.Text, 'Set-ShaderHeap\s+-Yes(?!\s+-ExePath)'))
    }

    Test-Case 'monitor fallback preserves saved resolution and accepts explicit env overrides' {
        $gameIniPath = Join-Path $temp 'monitor-settings.ini'
        $here = Join-Path $temp 'monitor-env'
        $null = New-Item -ItemType Directory -Path $here
        $resolveScreen = Get-TestStatement $launch '^if \(\$resolution -eq ''monitor'' -and \$onLinux\)'
        $listedSizes = Get-TestStatement $launch '^\$listed ='
        $applySize = Get-TestStatement $launch '^if \(\$resolution -in \$listed\)'
        $exportSize = Get-TestStatement $launch '^if \(\$resolution -ne ''default'' -and -not \$env:VELO_RESOLUTION\)'
        $resetEnv = Get-TestStatement $launch '^Get-ChildItem env:VELO_\*'
        $envRead = Get-TestStatement $launch '^Set-EnvIni \(Join-Path \$here'
        $previousScreen = $env:VELO_LINUX_SCREEN
        try {
            $onLinux = $true; $SeriesS = $false
            $opt = @{ resolution = 'monitor' }
            $resolution = $opt['resolution']
            $env:VELO_LINUX_SCREEN = '3840x2160'
            . $resolveScreen
            . $listedSizes
            . $applySize
            . $exportSize
            Assert-Equal '3840x2160' (Get-GameSettingValue (Read-GameSettingsFile $gameIniPath) 'resolution')
            Assert-Equal $null $env:VELO_RESOLUTION

            [IO.File]::WriteAllText($gameIniPath, 'resolution = 1920x1080 ; mine')
            $opt['resolution'] = 'monitor'
            $resolution = $opt['resolution']
            $env:VELO_RESOLUTION = '2560x1440'
            $runtimeDefaults = @{}
            function Get-ChildItem { Get-Item env:VELO_RESOLUTION }
            . $resolveScreen
            . $applySize
            . $resetEnv
            . $exportSize
            Assert-Equal '2560x1440' $env:VELO_RESOLUTION
            Assert-Equal 'resolution = 1920x1080 ; mine' ([IO.File]::ReadAllText($gameIniPath))

            $resolution = '5120x2160'
            . $applySize
            . $exportSize
            Assert-Equal '2560x1440' $env:VELO_RESOLUTION
            [IO.File]::WriteAllText((Join-Path $here 'env.ini'), 'VELO_RESOLUTION = 3440x1440')
            . $envRead
            Assert-Equal '3440x1440' $env:VELO_RESOLUTION
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_LINUX_SCREEN', $previousScreen)
            [Environment]::SetEnvironmentVariable('VELO_RESOLUTION', $null)
        }
    }

    Test-Case 'Default and PS5 Pro use monitor size for a fresh launch and honor explicit sizes' {
        foreach ($name in 'Apply-LaunchProfileOptions', 'Read-PresetSnapshot', 'Resolve-PresetFile') {
            . (Get-TestFunction $launch $name)
        }
        foreach ($define in $script:schema) { . $define }
        $profileBlock = Get-TestStatement $launch '^if \(\$Profile\)'
        $resolveScreen = Get-TestStatement $launch '^if \(\$resolution -eq ''monitor'' -and \$onLinux\)'
        $listedSizes = Get-TestStatement $launch '^\$listed ='
        $applySize = Get-TestStatement $launch '^if \(\$resolution -in \$listed\)'
        $exportSize = Get-TestStatement $launch '^if \(\$resolution -ne ''default'' -and -not \$env:VELO_RESOLUTION\)'
        $bin = $Bin; $here = $LauncherRoot; $tool = $false; $SeriesS = $false; $onLinux = $true
        $startupProfile = @{ Source = 'explicit'; PersistAuto = $false }
        $previousScreen = $env:VELO_LINUX_SCREEN
        $previousResolution = $env:VELO_RESOLUTION
        try {
            . $listedSizes
            foreach ($Profile in 'Default', 'PS5 Pro') {
                $preset = Read-PresetSnapshot (Resolve-PresetFile $bin $here $Profile)
                Assert-Equal $true ($preset.Lines -ccontains 'launcher.resolution = monitor')
                Assert-Equal $true ($preset.Lines -ccontains 'resolution = default')
                foreach ($size in '3840x2160', '2560x1440', '1920x1080', '5120x2160', '3440x1440') {
                    $gameIniPath = Join-Path $temp "resolution-$Profile-$size.ini"
                    $env:VELO_LINUX_SCREEN = $size
                    [Environment]::SetEnvironmentVariable('VELO_RESOLUTION', $null)
                    $options = Read-TestOptions $bundled
                    $opt = $options.Values; $fromIni = $options.Explicit
                    . $profileBlock
                    Assert-Equal 'monitor' $opt['resolution']
                    Assert-Equal 'default' (Get-GameSettingValue (Read-GameSettingsFile $gameIniPath) 'resolution')
                    $resolution = $opt['resolution']
                    . $resolveScreen
                    . $applySize
                    . $exportSize
                    $savedSize = Get-GameSettingValue (Read-GameSettingsFile $gameIniPath) 'resolution'
                    if ($size -in '5120x2160', '3440x1440') {
                        Assert-Equal 'default' $savedSize
                        Assert-Equal $size $env:VELO_RESOLUTION
                    } else {
                        Assert-Equal 'default' $opt['resolution']
                        Assert-Equal $size $savedSize
                        Assert-Equal $null $env:VELO_RESOLUTION
                    }
                }

                Write-GameSettings $gameIniPath ([ordered]@{ rr_mode = 'quality' }) -ClearProfileMarker
                [IO.File]::WriteAllText($optsIni, 'resolution = 1920x1080')
                $null = Move-OptionsToGame $optsIni $gameIniPath
                $options = Read-TestOptions $optsIni
                $opt = $options.Values; $fromIni = $options.Explicit
                . $profileBlock
                Assert-Equal 'default' $opt['resolution']
                Assert-Equal '1920x1080' (Get-GameSettingValue (Read-GameSettingsFile $gameIniPath) 'resolution')
                Assert-Equal 'quality' (Get-GameSettingValue (Read-GameSettingsFile $gameIniPath) 'rr_mode')

                [IO.File]::WriteAllText($optsIni, 'resolution = 3072x1728')
                $options = Read-TestOptions $optsIni
                $opt = $options.Values; $fromIni = $options.Explicit
                . $profileBlock
                Assert-Equal '3072x1728' $opt['resolution']
            }
            foreach ($pair in @(@('High End PC', '3840x2160'), @('Low-End (6 GB)', '1920x1080'), @('XSX', '2560x1440'), @('Series S', '2560x1440'))) {
                $preset = Read-PresetSnapshot (Resolve-PresetFile $bin $here $pair[0])
                Assert-Equal $true ($preset.Lines -ccontains "launcher.resolution = $($pair[1])")
                Assert-Equal $true ($preset.Lines -ccontains "resolution = $($pair[1])")
            }
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_LINUX_SCREEN', $previousScreen)
            [Environment]::SetEnvironmentVariable('VELO_RESOLUTION', $previousResolution)
        }
    }

    Test-Case 'PS5 Pro enables Beer RR and Crisp with its explicit ray-tracing rows' {
        foreach ($name in 'Apply-LaunchProfileOptions', 'Read-PresetSnapshot', 'Resolve-PresetFile') {
            . (Get-TestFunction $launch $name)
        }
        foreach ($define in $script:schema) { . $define }
        $bin = $Bin; $here = $LauncherRoot; $tool = $false; $SeriesS = $false
        $startupProfile = @{ Source = 'explicit'; PersistAuto = $false }
        $Profile = 'PS5 Pro'
        $gameIniPath = Join-Path $temp 'ps5-pro-rt.ini'
        $options = Read-TestOptions $bundled
        $opt = $options.Values; $fromIni = $options.Explicit
        Write-GameSettings $gameIniPath ([ordered]@{ rt_dynamic_shadows = 'off'; rt_lod_light_shadows = 'off' })
        . (Get-TestStatement $launch '^if \(\$Profile\)')
        $rows = Read-GameSettings $gameIniPath
        Assert-Equal 'crisp' $opt['rt_ultra']
        Assert-Equal 'on' $opt['rr_raw']
        Assert-Equal 'off' $opt['rt_experimental']
        Assert-Equal 'off' $opt['rr_rt_blend']
        $setBeerRr = Get-TestStatement $launch '^if \(\$opt\[''rr_raw''\] -eq ''on''\)'
        $priorRaw = $env:VELO_RR_RAW
        $priorTitle = $env:VELO_RR_RAW_TITLE
        try {
            $env:VELO_RR_RAW = $null
            $env:VELO_RR_RAW_TITLE = $null
            $curUpscaler = Get-GameSettingValue $rows 'upscaler'
            Assert-Equal 'dlss-rr' $curUpscaler
            . $setBeerRr
            Assert-Equal '1' $env:VELO_RR_RAW
            Assert-Equal 'beer' $env:VELO_RR_RAW_TITLE
            $env:VELO_RR_RAW_TITLE = 'hooks'
            . $setBeerRr
            Assert-Equal 'hooks' $env:VELO_RR_RAW_TITLE
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_RR_RAW', $priorRaw)
            [Environment]::SetEnvironmentVariable('VELO_RR_RAW_TITLE', $priorTitle)
        }
        Assert-Equal 'ultra' (Get-GameSettingValue $rows 'bvh_quality')
        Assert-Equal 'high' (Get-GameSettingValue $rows 'global_illumination_quality')
        Assert-Equal 'high' (Get-GameSettingValue $rows 'reflection_quality')
        Assert-Equal 'on' (Get-GameSettingValue $rows 'rt_dynamic_shadows')
        Assert-Equal 'on' (Get-GameSettingValue $rows 'rt_lod_light_shadows')
        Assert-Equal $null (Get-GameSettingValue $rows 'ray_tracing')
        $rtTuning = Get-TestStatement $launcher "^Add-Choice 'rt_ultra' 'RT tuning'"
        Assert-Equal $true ($rtTuning.ToString().Contains('denoiser tuning'))
    }

    Test-Case 'launcher preset picker preserves explicit sizes with monitor-native profiles' {
        . (Get-TestFunction $launcher 'Use-LauncherPresetLines')
        function Get-Choice($key) { $choices[$key] }
        function Get-GameChoice($key) { $gameChoices[$key].Value }
        function Set-ChoiceValue($key, $value) { $choices[$key] = $value }
        function Set-GameChoice($key, $value) { $gameChoices[$key].Value = $value }
        function Sync-MakerPicks {}
        function Update-Ultra {}
        $choiceDefaults = @{ resolution = 'default' }
        foreach ($name in 'Default', 'PS5 Pro') {
            $file = Join-Path $Bin "presets\launcher\$name.ini"
            foreach ($case in @(@('default', 'default', 'monitor'), @('default', '1920x1080', 'default'), @('3072x1728', 'default', '3072x1728'))) {
                $choices = [ordered]@{ resolution = $case[0] }
                $gameChoices = [ordered]@{ resolution = @{ Value = $case[1]; Tag = ,@('Default', 'default') } }
                Use-LauncherPresetLines $file -NoKeys
                Assert-Equal $case[2] $choices['resolution']
                Assert-Equal $case[1] $gameChoices['resolution'].Value
            }
        }
        $script:presetGameRows = $false
    }

    Test-Case 'GUI preset picker keeps Memory mode through the apply and the save, and Reset all returns it to Auto' {
        foreach ($name in 'Set-ChoiceValue', 'Get-Choice', 'Use-LauncherPreset', 'Use-LauncherPresetLines', 'Get-LauncherOptionValues', 'Save-Choices', 'Write-Options', 'Invoke-ResetAll') {
            . (Get-TestFunction $launcher $name)
        }
        function Set-GameChoice($key, $value) {}
        function Get-GameChoice($key) {}
        function Sync-MakerPicks {}
        function Update-Ultra {}
        function Save-Keys {}
        function Save-Env {}
        function Write-LauncherState {}
        function Request-Save {}
        function Set-SaveState($text, $failed) {}
        function Get-InstallOptionNames($root) { @() }
        function New-TestChoice([string[]]$values, [string]$selected) {
            $tag = [System.Collections.Generic.List[object]]::new()
            foreach ($v in $values) { $tag.Add(@($v, $v)) }
            [pscustomobject]@{ Tag = $tag; Items = [System.Collections.ArrayList]@($values); SelectedIndex = [array]::IndexOf($values, $selected); DropDownStyle = 'DropDownList'; Text = $selected }
        }
        $gameChoices = [ordered]@{}
        $presetRows = @()
        $presetDir = $temp
        $launcherPresetDir = Join-Path $Bin 'presets\launcher'
        $lp = [pscustomobject]@{ SelectedIndex = 0 }
        $vp = $null
        $Root = Join-Path $temp 'gui-memory-mode'
        New-Item -ItemType Directory -Force $Root | Out-Null
        $ini = Join-Path $Root 'options.ini'
        $choiceDefaults = @{ low_memory = 'off'; pipeline_hold = 'all' }
        $names = @(Get-ChildItem -LiteralPath $launcherPresetDir -Filter '*.ini' | ForEach-Object BaseName)
        Assert-Equal 6 $names.Count
        foreach ($name in $names) {
            $choices = [ordered]@{ low_memory = (New-TestChoice @('off', 'on') 'on'); pipeline_hold = (New-TestChoice @('all', 'drawn') 'drawn') }
            [IO.File]::WriteAllLines($ini, @('low_memory = on', 'pipeline_hold = drawn'))
            $script:savedLauncherOptions = Get-LauncherOptionValues
            Use-LauncherPreset (Join-Path $launcherPresetDir "$name.ini")
            Assert-Equal 'on' (Get-Choice 'low_memory')
            Assert-Equal 'all' (Get-Choice 'pipeline_hold')
            Assert-Equal $true (Save-Choices)
            $saved = [IO.File]::ReadAllLines($ini)
            Assert-Equal $true ($saved -ccontains 'low_memory = on')
            Assert-Equal $true ($saved -ccontains 'pipeline_hold = all')
        }
        Invoke-ResetAll
        Assert-Equal 'off' (Get-Choice 'low_memory')
        Assert-Equal $true (Save-Choices)
        Assert-Equal $true ([IO.File]::ReadAllLines($ini) -ccontains 'low_memory = off')
        $script:presetGameRows = $false
    }

    Test-Case 'borderless from legacy options or the launcher reaches the child' {
        $gameIniPath = Join-Path $temp 'display-settings.ini'
        [IO.File]::WriteAllLines($gameIniPath, @('[picture]', 'borderless = default', 'frame_rate = 120'))
        [IO.File]::WriteAllLines($optsIni, @('borderless = off', 'borderless = borderless # keep this note', 'frame_rate = 60'))
        Assert-Equal 3 @(Move-OptionsToGame $optsIni $gameIniPath).Count
        Assert-Equal 0 @(Move-OptionsToGame $optsIni $gameIniPath).Count
        $opt = (Read-TestOptions $optsIni).Values
        . (Get-TestStatement $launch '^\$displayMode =')
        . (Get-TestStatement $launch '^if \(\$displayMode\)')
        Assert-Equal 'borderless' $env:VELO_DISPLAY_MODE
        Assert-Equal $true (([IO.File]::ReadAllLines($gameIniPath)) -ccontains 'frame_rate = 120')
        Assert-Equal $true (([IO.File]::ReadAllLines($optsIni)) -ccontains 'borderless = menu # keep this note')
        Write-GameSettings $gameIniPath ([ordered]@{ borderless = 'off' })
        Assert-Equal 'windowed' (Get-LaunchDisplayMode $gameIniPath $opt)
        Assert-Equal 'borderless' (Get-LaunchDisplayMode (Join-Path $temp 'absent-settings.ini') @{ display_mode = 'borderless' })
    }

    Test-Case 'Streamline discovery looks for the packaged runtime and checks the FG plugins' {
        . (Get-TestFunction $setup 'Test-Streamline')
        $SetupBin = Join-Path $temp 'runtime'
        $runtime = Join-Path $SetupBin 'streamline'
        New-Item -ItemType Directory -Force $runtime | Out-Null
        foreach ($file in 'sl.interposer.dll', 'sl.common.dll', 'sl.dlss_g.dll', 'sl.reflex.dll', 'sl.pcl.dll') {
            [IO.File]::WriteAllText((Join-Path $runtime $file), '')
        }
        Assert-Equal $true (Test-Streamline)
        Remove-Item -LiteralPath (Join-Path $runtime 'sl.dlss_g.dll')
        Assert-Equal $false (Test-Streamline)
    }

    Test-Case 'frame warp defaults off and selects native multi frame generation only when enabled for DLSS' {
        $resolve = Get-TestStatement $launch '^\$warp ='
        $apply = Get-TestStatement $launch '^if \(\$warp -ne'
        $binDir = Join-Path $temp 'warp-bin'
        $emptyOverrides = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
        $fgIni = Join-Path $temp 'warp-settings.ini'
        foreach ($case in @(
            @{ Streamline = 'auto'; Multiplier = '2x' },
            @{ Streamline = 'off'; Multiplier = '2x' },
            @{ Streamline = 'on' },
            @{ Streamline = 'on'; Multiplier = 'off' },
            @{ Streamline = 'on'; Multiplier = '0' },
            @{ Streamline = 'on'; Multiplier = '2x'; Xess = $true },
            @{ Streamline = 'on'; Multiplier = '2x'; Expected = 'streamline' },
            @{ Streamline = 'on'; Multiplier = '4x'; Expected = 'streamline' }
        )) {
            Remove-Item Env:VELO_FRAME_WARP, Env:VELO_FRAME_WARP_BACKEND, Env:VELO_FG_BACKEND -ErrorAction SilentlyContinue
            [IO.File]::WriteAllText($optsIni, "streamline = $($case.Streamline)")
            $fgLines = @('frame_generator = dlss')
            if ($case.Multiplier) { $fgLines += "frame_generation = $($case.Multiplier)" }
            [IO.File]::WriteAllLines($fgIni, $fgLines)
            $opt = (Read-TestOptions $optsIni).Values
            Set-FrameGenerationEnvironment $opt $fgIni $binDir '' ([bool]$case.Xess) $emptyOverrides
            Assert-Equal $case.Expected $env:VELO_FG_BACKEND
        }
        [IO.File]::WriteAllText($fgIni, 'frame_generator = dlss')
        foreach ($value in 'off', 'on') {
            Remove-Item Env:VELO_FRAME_WARP, Env:VELO_FRAME_WARP_BACKEND, Env:VELO_FG_BACKEND -ErrorAction SilentlyContinue
            [IO.File]::WriteAllText($optsIni, "frame_warp = $value")
            $options = Read-TestOptions $optsIni
            $opt = $options.Values; $fromIni = $options.Explicit
            . $resolve; . $apply
            Set-FrameGenerationEnvironment $opt $fgIni $binDir '' $false $emptyOverrides
            if ($value -eq 'on') {
                Assert-Equal 'on' $env:VELO_FRAME_WARP
                Assert-Equal 'native' $env:VELO_FRAME_WARP_BACKEND
                Assert-Equal 'native' $env:VELO_FG_BACKEND
            } else {
                Assert-Equal 'auto' $opt['streamline']
                Assert-Equal $null $env:VELO_FRAME_WARP
                Assert-Equal $null $env:VELO_FG_BACKEND
            }
        }
        Remove-Item Env:VELO_FRAME_WARP, Env:VELO_FRAME_WARP_BACKEND, Env:VELO_FG_BACKEND
        Assert-Equal 'off' (Read-TestOptions $bundled).Values.frame_warp
        Assert-Equal $true ($launcher.Extent.Text.Contains("Add-Choice 'frame_warp' 'Reflex 2 Frame Warp'"))
    }

    Test-Case 'runtime switches use the shipping defaults and allow shell and env.ini overrides' {
        . (Get-TestStatement $launch '^\$runtimeDefaults =')
        Assert-Equal $runtimeKeys.Count $runtimeDefaults.Count
        Assert-Equal $false ($runtimeDefaults.Contains('VELO_DESC_WAIT_ON_ADDR'))
        $reset = Get-TestStatement $launch '^Get-ChildItem env:VELO_\*'
        $apply = Get-TestStatement $launch '^foreach \(\$key in \$runtimeDefaults\.Keys\)'
        # Limit the reset to the variables saved by this test.
        function Get-ChildItem { $runtimeKeys | ForEach-Object { Get-Item "env:$_" -ErrorAction SilentlyContinue } }
        . $apply
        Assert-Equal 'auto' $env:VELO_DISCARD_ZERO
        Assert-Equal 'auto' $env:VELO_GUEST_LARGE_PAGES
        Assert-Equal 'full' $env:VELO_PREWARM_TIER
        Assert-Equal 'prio' $env:VELO_SMT_POLICY
        Assert-Equal $null $env:VELO_SHADER_TUNE_JSON
        $env:VELO_DISCARD_ZERO = 'off'
        $env:VELO_GUEST_LARGE_PAGES = '0'
        $env:VELO_PREWARM_TIER = 'essential'
        $env:VELO_SMT_POLICY = 'hybrid-auto'
        foreach ($name in $runtimeOn) {
            Assert-Equal '1' ([Environment]::GetEnvironmentVariable($name))
            [Environment]::SetEnvironmentVariable($name, '0')
        }
        foreach ($name in $runtimeOff) {
            Assert-Equal '0' ([Environment]::GetEnvironmentVariable($name))
            [Environment]::SetEnvironmentVariable($name, '1')
        }
        foreach ($name in $runtimeNull.Keys) {
            Assert-Equal $true ($runtimeDefaults.Contains($name))
            Assert-Equal $null $runtimeDefaults[$name]
            Assert-Equal $null ([Environment]::GetEnvironmentVariable($name))
            [Environment]::SetEnvironmentVariable($name, $runtimeNull[$name])
        }
        $env:VELO_JOIN_WAKE = 'report'
        $env:VELO_SHADER_TUNE_JSON = 'off'
        . $reset
        . $apply
        Assert-Equal 'off' $env:VELO_DISCARD_ZERO
        Assert-Equal '0' $env:VELO_GUEST_LARGE_PAGES
        Assert-Equal 'essential' $env:VELO_PREWARM_TIER
        Assert-Equal 'hybrid-auto' $env:VELO_SMT_POLICY
        foreach ($name in $runtimeOn) {
            Assert-Equal $(if ($name -eq 'VELO_JOIN_WAKE') { 'report' } else { '0' }) ([Environment]::GetEnvironmentVariable($name))
        }
        foreach ($name in $runtimeOff) { Assert-Equal '1' ([Environment]::GetEnvironmentVariable($name)) }
        Assert-Equal 'off' $env:VELO_SHADER_TUNE_JSON
        foreach ($name in $runtimeNull.Keys) {
            Assert-Equal $runtimeNull[$name] ([Environment]::GetEnvironmentVariable($name))
        }
        $env:VELO_GUEST_LARGE_PAGES = '1'
        . $reset
        . $apply
        Assert-Equal '1' $env:VELO_GUEST_LARGE_PAGES
        $iniOverrides = @('VELO_DISCARD_ZERO = pooled', 'VELO_PREWARM_TIER = full', 'VELO_SHADER_TUNE_JSON = named.json',
            'VELO_SMT_POLICY = 0', 'VELO_GUEST_LARGE_PAGES = 0')
        $iniOverrides += $runtimeOn | ForEach-Object { "$_ = 1" }
        $iniOverrides += $runtimeOff | ForEach-Object { "$_ = 0" }
        $iniOverrides += $runtimeNull.Keys | ForEach-Object { "$_ = 1" }
        [IO.File]::WriteAllLines($envIni, [string[]]$iniOverrides)
        Set-EnvIni $envIni
        Assert-Equal 'pooled' $env:VELO_DISCARD_ZERO
        Assert-Equal '0' $env:VELO_GUEST_LARGE_PAGES
        Assert-Equal 'full' $env:VELO_PREWARM_TIER
        Assert-Equal 'named.json' $env:VELO_SHADER_TUNE_JSON
        Assert-Equal '0' $env:VELO_SMT_POLICY
        foreach ($name in $runtimeOn) { Assert-Equal '1' ([Environment]::GetEnvironmentVariable($name)) }
        foreach ($name in $runtimeOff) { Assert-Equal '0' ([Environment]::GetEnvironmentVariable($name)) }
        foreach ($name in $runtimeNull.Keys) { Assert-Equal '1' ([Environment]::GetEnvironmentVariable($name)) }

        [IO.File]::WriteAllText($envIni, 'VELO_READONLY_EXTENT_CACHE = 1')
        Set-EnvIni $envIni
        Assert-Equal '1' $env:VELO_READONLY_EXTENT_CACHE
    }

    Test-Case 'lighting split defers to the engine default-off and accepts inherited or env.ini opt-ins' {
        $defaults = Read-TestRuntime 65536
        Assert-Equal $null $defaults.VELO_LIGHTING_SPLIT_4WAY
        Assert-Equal $null $defaults.VELO_LIGHTING_SPLIT
        Assert-Equal $null $defaults.VELO_LIGHTING_SPLIT_3WAY
        $shell = Read-TestRuntime 65536 -Inherited @{ VELO_LIGHTING_SPLIT = '1'; VELO_LIGHTING_SPLIT_4WAY = '1' }
        Assert-Equal '1' $shell.VELO_LIGHTING_SPLIT
        Assert-Equal '1' $shell.VELO_LIGHTING_SPLIT_4WAY
        $ini = Read-TestRuntime 65536 -Inherited @{ VELO_LIGHTING_SPLIT_4WAY = '1' } -EnvLines 'VELO_LIGHTING_SPLIT_4WAY = 0'
        Assert-Equal '0' $ini.VELO_LIGHTING_SPLIT_4WAY
    }

    Test-Case 'RAM probe uses Windows visible memory in MiB and honors the launch override' {
        . (Get-TestFunction $launch 'Get-HostRamMb')
        function Get-CimInstance($ClassName, $Property, $ErrorAction) {
            Assert-Equal 'Win32_OperatingSystem' $ClassName
            Assert-Equal 'TotalVisibleMemorySize' $Property
            @{ TotalVisibleMemorySize = 33344716 }
        }
        Assert-Equal 32563 (Get-HostRamMb -1 $false)
        Assert-Equal 16384 (Get-HostRamMb 16384 $false)
        function Get-CimInstance { throw 'simulated CIM failure' }
        Assert-Equal 0 (Get-HostRamMb -1 $false)
    }

    Test-Case 'legacy memory saver is inert and pipeline hold all follows the RAM tier' {
        $options = @('memory_saver = on', 'pipeline_hold = all')
        $runtime = Read-TestRuntime 65536 -OptionLines $options
        Assert-Equal 'full' $runtime.VELO_PREWARM_TIER
        Assert-Equal '1' $runtime.VELO_KEEP_LASTING_PIPELINES
        Assert-Equal $null $runtime.VELO_INFLATE_CACHE_MB
        $runtime = Read-TestRuntime 32500 -OptionLines $options
        Assert-Equal 'full' $runtime.VELO_PREWARM_TIER
        Assert-Equal '0' $runtime.VELO_KEEP_LASTING_PIPELINES
        Assert-Equal '192' $runtime.VELO_INFLATE_CACHE_MB
    }

    Test-Case 'RAM auto-tier reduces retention through 32 GiB and limits the cache only in its target range' {
        Assert-Equal 'off' (Read-TestOptions $bundled).Values.low_memory
        $cacheByRamMb = [ordered]@{ '12288' = $null; '16000' = $null; '16384' = $null; '22527' = $null; '22528' = '192'; '32500' = '192'; '32768' = '192' }
        foreach ($ramMb in $cacheByRamMb.Keys) {
            $runtime = Read-TestRuntime ([int64]$ramMb)
            Assert-Equal '0' $runtime.VELO_KEEP_LASTING_PIPELINES
            Assert-Equal '1' $runtime.VELO_KEEP_DRAWN_PIPELINES
            Assert-Equal $cacheByRamMb[$ramMb] $runtime.VELO_INFLATE_CACHE_MB
            Assert-Equal 'full' $runtime.VELO_PREWARM_TIER
        }
    }

    Test-Case 'RAM above 32 GiB uses full prewarm and retention and leaves the engine cache tier in effect' {
        foreach ($ramMb in 32769, 36864, 48128, 49152, 65536, 131072) {
            $runtime = Read-TestRuntime $ramMb
            Assert-Equal '1' $runtime.VELO_KEEP_LASTING_PIPELINES
            Assert-Equal $null $runtime.VELO_INFLATE_CACHE_MB
            Assert-Equal 'full' $runtime.VELO_PREWARM_TIER
        }
    }

    Test-Case 'unknown RAM uses full prewarm and retention and leaves the engine cache tier in effect' {
        function Get-CimInstance { $cimResult }
        foreach ($cimResult in @($null, @{ TotalVisibleMemorySize = $null }, @{ TotalVisibleMemorySize = 0 })) {
            $runtime = Read-TestRuntime -1
            Assert-Equal '1' $runtime.VELO_KEEP_LASTING_PIPELINES
            Assert-Equal $null $runtime.VELO_INFLATE_CACHE_MB
            Assert-Equal 'full' $runtime.VELO_PREWARM_TIER
        }
        $cimResult = @{ TotalVisibleMemorySize = 33280000 }
        $runtime = Read-TestRuntime -1 -OnLinux
        Assert-Equal '1' $runtime.VELO_KEEP_LASTING_PIPELINES
        Assert-Equal $null $runtime.VELO_INFLATE_CACHE_MB
        Assert-Equal 'full' $runtime.VELO_PREWARM_TIER
    }

    Test-Case 'Memory mode Auto keeps the zero-cost RAM tiers at every boundary and treats missing, blank and invalid values as Auto' {
        foreach ($ramMb in 0, 15359, 15360, 16384, 16385, 22527, 22528, 32768, 32769) {
            $expected = @{
                VELO_PREWARM_TIER = 'full'
                VELO_KEEP_DRAWN_PIPELINES = '1'
                VELO_KEEP_LASTING_PIPELINES = $(if ($ramMb -gt 0 -and $ramMb -le 32768) { '0' } else { '1' })
                VELO_INFLATE_CACHE_MB = $(if ($ramMb -ge 22528 -and $ramMb -le 32768) { '192' } else { $null })
                MIMALLOC_PURGE_DELAY = $(if ($ramMb -gt 0 -and $ramMb -le 16384) { '10' } else { $null })
            }
            foreach ($lines in @(@(), @('low_memory = off'), @('low_memory = OFF'), @('low_memory ='), @('low_memory = maybe'))) {
                $runtime = Read-TestRuntime $ramMb -OptionLines $lines
                foreach ($name in $memoryModeKeys) { Assert-Equal $expected[$name] $runtime[$name] }
            }
        }
    }

    Test-Case 'Memory mode Low RAM derives every trimmed cache at 16, 32 and 64 GiB and unknown RAM' {
        $lowRam = @{
            VELO_PREWARM_TIER = 'essential'; VELO_KEEP_DRAWN_PIPELINES = '1'; VELO_KEEP_LASTING_PIPELINES = '0'
            VELO_SHED_DXIL = '1'; VELO_INFLATE_CACHE_MB = '0'; VELO_TEX_UPLOAD_BOUND_MB = '64'
            VELO_COPY_SLABS_MB = '64'; VELO_WC_KEEP = '16'; MIMALLOC_PURGE_DELAY = '10'
        }
        foreach ($ramMb in 0, 15359, 16384, 32768, 65536) {
            foreach ($lines in @(@('low_memory = on'), @('low_memory = ON', 'pipeline_hold = all'), @('low_memory = on', 'pipeline_hold = drawn'))) {
                $runtime = Read-TestRuntime $ramMb -OptionLines $lines
                foreach ($name in $memoryModeKeys) { Assert-Equal $lowRam[$name] $runtime[$name] }
            }
        }
    }

    Test-Case 'Memory mode changes only the memory variables and leaves every other runtime default identical' {
        foreach ($ramMb in 0, 16384, 32768, 65536) {
            $auto = Read-TestRuntime $ramMb -OptionLines 'low_memory = off'
            $low = Read-TestRuntime $ramMb -OptionLines 'low_memory = on'
            $changed = @($auto.Keys | Where-Object { $auto[$_] -cne $low[$_] })
            foreach ($name in $changed) { Assert-Equal $true ($name -in $memoryModeKeys) }
            Assert-Equal $true ($changed.Count -gt 0)
        }
    }

    Test-Case 'legacy memory_saver stays inert next to either Memory mode' {
        foreach ($ramMb in 0, 16384, 32500, 65536) {
            foreach ($mode in 'off', 'on') {
                $plain = Read-TestRuntime $ramMb -OptionLines "low_memory = $mode"
                foreach ($legacy in 'on', 'off') {
                    $withLegacy = Read-TestRuntime $ramMb -OptionLines @("memory_saver = $legacy", "low_memory = $mode")
                    foreach ($name in $plain.Keys) { Assert-Equal $plain[$name] $withLegacy[$name] }
                }
            }
        }
    }

    Test-Case 'Memory mode yields to shell values, env.ini values and env.ini blanks for every memory variable' {
        $shell = @{
            VELO_PREWARM_TIER = 'full'; VELO_KEEP_DRAWN_PIPELINES = '0'; VELO_KEEP_LASTING_PIPELINES = '1'
            VELO_SHED_DXIL = '0'; VELO_INFLATE_CACHE_MB = '256'; VELO_TEX_UPLOAD_BOUND_MB = '512'
            VELO_COPY_SLABS_MB = '128'; VELO_WC_KEEP = 'off'; MIMALLOC_PURGE_DELAY = '50'
        }
        $ini = @{
            VELO_PREWARM_TIER = 'essential'; VELO_KEEP_DRAWN_PIPELINES = '1'; VELO_KEEP_LASTING_PIPELINES = '0'
            VELO_SHED_DXIL = 'on'; VELO_INFLATE_CACHE_MB = '384'; VELO_TEX_UPLOAD_BOUND_MB = '96'
            VELO_COPY_SLABS_MB = '32'; VELO_WC_KEEP = '1'; MIMALLOC_PURGE_DELAY = '25'
        }
        $iniLines = @($memoryModeKeys | ForEach-Object { "$_ = $($ini[$_])" })
        $blankLines = @($memoryModeKeys | ForEach-Object { "$_ =" })
        foreach ($mode in 'on', 'off') {
            foreach ($ramMb in 0, 16384, 65536) {
                $options = "low_memory = $mode"
                $fromShell = Read-TestRuntime $ramMb -OptionLines $options -Inherited $shell
                foreach ($name in $memoryModeKeys) { Assert-Equal $shell[$name] $fromShell[$name] }
                $fromIni = Read-TestRuntime $ramMb -OptionLines $options -Inherited $shell -EnvLines $iniLines
                foreach ($name in $memoryModeKeys) { Assert-Equal $ini[$name] $fromIni[$name] }
                $shellCleared = Read-TestRuntime $ramMb -OptionLines $options -Inherited $shell -EnvLines $blankLines
                foreach ($name in $memoryModeKeys) { Assert-Equal $null $shellCleared[$name] }
                $derivedCleared = Read-TestRuntime $ramMb -OptionLines $options -EnvLines $blankLines
                foreach ($name in $memoryModeKeys) { Assert-Equal $null $derivedCleared[$name] }
            }
        }
    }

    Test-Case 'launch logs the active Memory mode with the effective memory variables after env.ini' {
        . (Get-TestFunction $launch 'Get-MemoryModeSummary')
        $text = $launch.Extent.Text
        $clear = $text.IndexOf("Clear-ReportMainPrio (Join-Path `$here 'env.ini') `$mainPrioFromShell `$environmentOverrides")
        $logged = $text.IndexOf('Write-Host (Get-MemoryModeSummary $opt)')
        Assert-Equal $true ($clear -ge 0 -and $clear -lt $logged)
        $previous = @{}
        foreach ($name in $memoryModeKeys) { $previous[$name] = [Environment]::GetEnvironmentVariable($name) }
        try {
            $low = Read-TestRuntime 32768 -OptionLines 'low_memory = on'
            foreach ($name in $memoryModeKeys) { [Environment]::SetEnvironmentVariable($name, $low[$name]) }
            Assert-Equal ('memory mode: Low RAM (VELO_PREWARM_TIER=essential, VELO_KEEP_DRAWN_PIPELINES=1, ' +
                'VELO_KEEP_LASTING_PIPELINES=0, VELO_SHED_DXIL=1, VELO_INFLATE_CACHE_MB=0, VELO_TEX_UPLOAD_BOUND_MB=64, ' +
                'VELO_COPY_SLABS_MB=64, VELO_WC_KEEP=16, MIMALLOC_PURGE_DELAY=10)') (Get-MemoryModeSummary @{ low_memory = 'on' })
            $auto = Read-TestRuntime 65536
            foreach ($name in $memoryModeKeys) { [Environment]::SetEnvironmentVariable($name, $auto[$name]) }
            Assert-Equal ('memory mode: Auto (VELO_PREWARM_TIER=full, VELO_KEEP_DRAWN_PIPELINES=1, ' +
                'VELO_KEEP_LASTING_PIPELINES=1, VELO_SHED_DXIL=engine default, VELO_INFLATE_CACHE_MB=engine default, ' +
                'VELO_TEX_UPLOAD_BOUND_MB=engine default, VELO_COPY_SLABS_MB=engine default, VELO_WC_KEEP=engine default, ' +
                'MIMALLOC_PURGE_DELAY=engine default)') (Get-MemoryModeSummary @{ low_memory = 'off' })
        } finally {
            foreach ($name in $memoryModeKeys) { [Environment]::SetEnvironmentVariable($name, $previous[$name]) }
        }
    }

    Test-Case 'Memory mode row is visible with Auto and Low RAM choices and help that matches the launch policy' {
        $row = (Get-TestStatement $launcher "^Add-Choice 'low_memory' 'Memory mode'").ToString()
        Assert-Equal $true $row.Contains("@(@('Auto', 'off'), @('Low RAM', 'on')) 'off'")
        Assert-Equal $true $row.Contains('Auto: automatic memory optimization with zero performance impact.')
        Assert-Equal $true $row.Contains('Low RAM: saves extra RAM (~0.5-1 GB) for 16 GB PCs by trimming prewarm and streaming caches; may add slight pop-in or load hitches.')
        $text = $launcher.Extent.Text
        $at = $text.IndexOf($row)
        Assert-Equal $at $text.LastIndexOf("Add-Choice 'low_memory'")
        Assert-Equal $true ($text.LastIndexOf('Set-GroupVisible (Stop-Group) $false', $at) -gt $text.LastIndexOf('Start-Group', $at))
        Assert-Equal $false $text.Contains("'Memory saver'")
        $hold = (Get-TestStatement $launcher "^Add-Choice 'pipeline_hold'").ToString()
        Assert-Equal $true $hold.Contains('Memory mode set to Low RAM')
        $threads = (Get-TestStatement $launcher "^Add-Choice 'compile_threads'").ToString()
        Assert-Equal $false $threads.Contains('every core')
    }

    Test-Case 'quality presets keep the chosen Memory mode and pick the same display, frame generation and stream pool either way' {
        foreach ($name in 'Apply-LaunchProfileOptions', 'Read-PresetSnapshot', 'Resolve-PresetFile') {
            . (Get-TestFunction $launch $name)
        }
        $spec = $null
        . (Get-TestStatement $launch '^\$spec = \[ordered\]@\{')
        foreach ($profileName in 'Low-End (6 GB)', 'Series S', 'XSX', 'Default', 'PS5 Pro', 'High End PC') {
            $results = @{}
            foreach ($mode in 'off', 'on') {
                [IO.File]::WriteAllLines($optsIni, @("low_memory = $mode"))
                $parsed = Read-TestOptions $optsIni
                $applied = Apply-LaunchProfileOptions $profileName $Bin $LauncherRoot $false 'explicit' $parsed.Values $spec $parsed.Explicit $false
                Assert-Equal $mode $parsed.Values['low_memory']
                $results[$mode] = @{ Options = $parsed.Values; Applied = $applied }
            }
            $off = $results['off']; $on = $results['on']
            foreach ($key in @($off.Options.Keys) + @($on.Options.Keys)) {
                if ($key -ne 'low_memory') { Assert-Equal ([string]$off.Options[$key]) ([string]$on.Options[$key]) }
            }
            Assert-Equal $off.Applied.SeriesS $on.Applied.SeriesS
            Assert-Equal $off.Applied.ProfileGame.Count $on.Applied.ProfileGame.Count
            foreach ($key in $off.Applied.ProfileGame.Keys) {
                Assert-Equal ([string]$off.Applied.ProfileGame[$key]) ([string]$on.Applied.ProfileGame[$key])
            }
        }
    }

    Test-Case 'low memory opts into essential prewarm and lower RAM use with env overrides' {
        $options = @('low_memory = on', 'pipeline_hold = all')
        $runtime = Read-TestRuntime 65536 -OptionLines $options
        Assert-Equal '0' $runtime.VELO_KEEP_LASTING_PIPELINES
        Assert-Equal 'essential' $runtime.VELO_PREWARM_TIER
        Assert-Equal '0' $runtime.VELO_INFLATE_CACHE_MB
        Assert-Equal '0' (Read-TestRuntime 15360 -OptionLines $options).VELO_INFLATE_CACHE_MB
        foreach ($ramMb in 0, 12288, 15359) {
            $runtime = Read-TestRuntime $ramMb -OptionLines $options
            Assert-Equal '0' $runtime.VELO_KEEP_LASTING_PIPELINES
            Assert-Equal 'essential' $runtime.VELO_PREWARM_TIER
            Assert-Equal '0' $runtime.VELO_INFLATE_CACHE_MB
        }
        $inherited = @{ VELO_KEEP_LASTING_PIPELINES = '1'; VELO_PREWARM_TIER = 'full'; VELO_INFLATE_CACHE_MB = '256' }
        $runtime = Read-TestRuntime 65536 -OptionLines $options -Inherited $inherited
        Assert-Equal '1' $runtime.VELO_KEEP_LASTING_PIPELINES
        Assert-Equal 'full' $runtime.VELO_PREWARM_TIER
        Assert-Equal '256' $runtime.VELO_INFLATE_CACHE_MB
        $runtime = Read-TestRuntime 65536 -OptionLines $options -Inherited $inherited -EnvLines @(
            'VELO_KEEP_LASTING_PIPELINES = 0', 'VELO_PREWARM_TIER = essential', 'VELO_INFLATE_CACHE_MB = 384'
        )
        Assert-Equal '0' $runtime.VELO_KEEP_LASTING_PIPELINES
        Assert-Equal 'essential' $runtime.VELO_PREWARM_TIER
        Assert-Equal '384' $runtime.VELO_INFLATE_CACHE_MB
    }

    Test-Case 'pipeline hold drawn skips retaining blocking pipelines and all follows the RAM tier' {
        $drawn = Read-TestRuntime 65536 -OptionLines 'pipeline_hold = drawn'
        Assert-Equal '0' $drawn.VELO_KEEP_LASTING_PIPELINES
        Assert-Equal '1' $drawn.VELO_KEEP_DRAWN_PIPELINES
        Assert-Equal $null $drawn.VELO_INFLATE_CACHE_MB
        Assert-Equal 'full' $drawn.VELO_PREWARM_TIER
    }

    Test-Case 'async residency and diagnostics keep engine defaults and respect shell and env.ini values' {
        $names = @('VELO_ASYNC_RESIDENT', 'VELO_RAM_TRIM', 'VELO_STACKS_AT_KILL', 'VELO_TITLE_WATCHDOG', 'VELO_FIXUP_MISS_REPORT')
        $inherited = @{}
        foreach ($name in $names) { $inherited[$name] = '1' }
        $defaults = Read-TestRuntime 65536
        $shell = Read-TestRuntime 65536 -Inherited $inherited
        $ini = Read-TestRuntime 65536 -Inherited $inherited -EnvLines @($names | ForEach-Object { "$_ = 0" })
        foreach ($name in $names) {
            Assert-Equal $null $defaults[$name]
            Assert-Equal '1' $shell[$name]
            Assert-Equal '0' $ini[$name]
        }
    }

    Test-Case 'card clock and lazy XMem commit preserve shell values and apply env.ini last' {
        $inherited = @{ VELO_CARD_CLOCK = '1'; VELO_XMEM_LAZY_COMMIT = '0' }
        $defaults = Read-TestRuntime 65536
        $shell = Read-TestRuntime 65536 -Inherited $inherited
        $ini = Read-TestRuntime 65536 -Inherited $inherited -EnvLines @('VELO_CARD_CLOCK = 0', 'VELO_XMEM_LAZY_COMMIT = 1')
        Assert-Equal '0' $defaults.VELO_CARD_CLOCK
        Assert-Equal '1' $defaults.VELO_XMEM_LAZY_COMMIT
        Assert-Equal '1' $shell.VELO_CARD_CLOCK
        Assert-Equal '0' $shell.VELO_XMEM_LAZY_COMMIT
        Assert-Equal '0' $ini.VELO_CARD_CLOCK
        Assert-Equal '1' $ini.VELO_XMEM_LAZY_COMMIT
    }

    Test-Case 'Half-resolution UI only exposes default and off' {
        Assert-Equal 'default' (Read-TestOptions $bundled).Values.ui_half
        $uiHalf = Get-TestStatement $launcher "^Add-Choice 'ui_half'"
        Assert-Equal $false ($uiHalf.ToString().Contains("'on'"))
        $export = Get-TestStatement $launch '^if \(\$opt\[''ui_half''\]'
        try {
            foreach ($choice in 'default', 'half', 'on', 'off') {
                [IO.File]::WriteAllText($optsIni, "ui_half = $choice")
                $opt = (Read-TestOptions $optsIni).Values
                Assert-Equal $(if ($choice -eq 'off') { 'off' } else { 'default' }) $opt['ui_half']
                $env:VELO_UI_HALF = $null
                . $export
                Assert-Equal $(if ($choice -eq 'off') { '0' } else { $null }) $env:VELO_UI_HALF
            }
        } finally {
            $env:VELO_UI_HALF = $null
            [IO.File]::WriteAllText($optsIni, '')
        }
    }

    Test-Case 'shipping runtime defaults keep the bench-proven GPU and CPU picks on and no bundled file overrides them' {
        . (Get-TestStatement $launch '^\$runtimeDefaults =')
        $expected = [ordered]@{
            VELO_S3_FAST_CLEAR = '1'; VELO_DISCARD_ZERO = 'auto'; VELO_PREWARM_TIER = 'full'
            VELO_V2_DESC_FAST = '1'; VELO_V2_BIND_DEDUP = '1'; VELO_V2_NARROW_RT_BARRIERS = '1'
            VELO_V2_ALLOC_RECYCLE = '1'; VELO_JOINWAKE_5DF640 = '1'; VELO_MAIN_PRIO = '1'
            VELO_SUBRENDER_UNLOCK_WAKE = '1'; VELO_BOOST_CAP = '1'; VELO_PHASE_AWARE_SPIN = '1'
            VELO_SYSDEP_EXACT_WAKE = '1'; VELO_SYSDEP_LINKED_RECHECK = '1'; VELO_FIX_BOUND_SPLIT_RENDER_RES = '0'
            VELO_READONLY_EXTENT_CACHE = '0'; VELO_SMT_POLICY = 'prio'
        }
        foreach ($key in $expected.Keys) { Assert-Equal $expected[$key] $runtimeDefaults[$key] }
        $names = ($runtimeKeys | ForEach-Object { [regex]::Escape($_) }) -join '|'
        $pattern = '(?m)^\s*(@?set\s+"?|export\s+|\$env:)?(' + $names + ')\s*='
        $scanned = @(Get-ChildItem -LiteralPath $LauncherRoot -Recurse -File |
            Where-Object { $_.Extension -in '.ini', '.cmd', '.bat', '.sh' })
        Assert-Equal $true ($scanned.Count -gt 0)
        $overriding = $scanned | Where-Object { [IO.File]::ReadAllText($_.FullName) -match $pattern }
        Assert-Equal 0 @($overriding).Count
        Assert-Equal $true ('set "VELO_DISCARD_ZERO=pooled"' -match $pattern)
        Assert-Equal $true ('@set "VELO_DISCARD_ZERO=pooled"' -match $pattern)
    }

    Test-Case 'join wake report mode drops only the launcher-supplied VELO_MAIN_PRIO' {
        . (Get-TestFunction $setup 'Get-EnvIniValue')
        . (Get-TestFunction $launch 'Clear-ReportMainPrio')
        $text = $launch.Extent.Text
        $capture = $text.IndexOf('$mainPrioFromShell = [bool]$env:VELO_MAIN_PRIO')
        $defaults = $text.IndexOf('foreach ($key in $runtimeDefaults.Keys)')
        $ini = $text.IndexOf("Set-EnvIni (Join-Path `$here 'env.ini')")
        $clear = $text.IndexOf("Clear-ReportMainPrio (Join-Path `$here 'env.ini') `$mainPrioFromShell `$environmentOverrides")
        $fg = $text.IndexOf('Set-FrameGenerationEnvironment $opt')
        Assert-Equal $true ($capture -ge 0 -and $capture -lt $defaults)
        Assert-Equal $true ($ini -ge 0 -and $ini -lt $clear -and $clear -lt $fg)
        foreach ($case in @(
                @{ Wake = 'report'; Shell = $false; Ini = @('VELO_JOIN_WAKE = report'); Kept = $false },
                @{ Wake = ' report '; Shell = $false; Ini = @('VELO_JOIN_WAKE = report'); Kept = $false },
                @{ Wake = 'report'; Shell = $true; Ini = @('VELO_JOIN_WAKE = report'); Kept = $true },
                @{ Wake = 'report'; Shell = $false; Ini = @('VELO_JOIN_WAKE = report', 'VELO_MAIN_PRIO = 1'); Kept = $true },
                @{ Wake = $null; Shell = $false; Ini = @(); Kept = $true },
                @{ Wake = '1'; Shell = $false; Ini = @('VELO_JOIN_WAKE = 1'); Kept = $true },
                @{ Wake = 'Report'; Shell = $false; Ini = @('VELO_JOIN_WAKE = Report'); Kept = $true })) {
            [IO.File]::WriteAllLines($envIni, [string[]]$case.Ini)
            [Environment]::SetEnvironmentVariable('VELO_JOIN_WAKE', $case.Wake)
            $env:VELO_MAIN_PRIO = '1'
            Clear-ReportMainPrio $envIni $case.Shell
            Assert-Equal $(if ($case.Kept) { '1' } else { $null }) $env:VELO_MAIN_PRIO
        }
        [Environment]::SetEnvironmentVariable('VELO_JOIN_WAKE', $null)
    }

    Test-Case 'join wake report mode keeps VELO_MAIN_PRIO from -ToolEnv' {
        . (Get-TestFunction $setup 'Get-EnvIniValue')
        . (Get-TestFunction $launch 'Clear-ReportMainPrio')
        $here = Split-Path -Parent $envIni
        $mainPrioFromShell = $false
        $ToolEnv = Join-Path $here 'tool-env.ini'
        [IO.File]::WriteAllLines($ToolEnv, [string[]]@('VELO_JOIN_WAKE=report', 'VELO_MAIN_PRIO=1'))
        [IO.File]::WriteAllText($envIni, '')
        $previousWake = [Environment]::GetEnvironmentVariable('VELO_JOIN_WAKE')
        $previousMainPrio = [Environment]::GetEnvironmentVariable('VELO_MAIN_PRIO')
        try {
            $env:VELO_MAIN_PRIO = '0'
            . (Get-TestStatement $launch '^\$environmentOverrides =')
            . (Get-TestStatement $launch '^if \(\$ToolEnv\)')
            . (Get-TestStatement $launch '^Set-EnvIni \(Join-Path \$here')
            . (Get-TestStatement $launch '^Clear-ReportMainPrio \(Join-Path \$here')
            Assert-Equal 'report' $env:VELO_JOIN_WAKE
            Assert-Equal '1' $env:VELO_MAIN_PRIO
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_JOIN_WAKE', $previousWake)
            [Environment]::SetEnvironmentVariable('VELO_MAIN_PRIO', $previousMainPrio)
        }
    }

    Test-Case 'audio and input switches survive the shell reset and still defer to env.ini' {
        . (Get-TestStatement $launch '^\$runtimeDefaults =')
        foreach ($name in $audioInputKeys) { [Environment]::SetEnvironmentVariable($name, '1') }
        function Get-ChildItem { $audioInputKeys | ForEach-Object { Get-Item "env:$_" } }
        . (Get-TestStatement $launch '^Get-ChildItem env:VELO_\*')
        foreach ($name in $audioInputKeys) {
            Assert-Equal '1' ([Environment]::GetEnvironmentVariable($name))
        }

        [IO.File]::WriteAllLines($envIni, [string[]]@($audioInputKeys | ForEach-Object { "$_ = 0" }))
        Set-EnvIni $envIni
        foreach ($name in $audioInputKeys) {
            Assert-Equal '0' ([Environment]::GetEnvironmentVariable($name))
        }
    }

    Test-Case 'shader_replace: auto loads bin\shader-replace only when it holds .dxil files, off always translates' {
        . (Get-TestStatement $launch '^\$spec = ')
        Assert-Equal 'auto' $spec['shader_replace'][0]
        foreach ($v in 'auto', 'on', 'off') { Assert-Equal $true ([regex]::IsMatch($v, $spec['shader_replace'][1])) }
        $pick = Get-TestStatement $launch '^if \(-not \$env:VELO_SHADER_REPLACE\)'
        $bin = Join-Path $temp 'shader-replace-case'
        $srBin = Join-Path $bin 'shader-replace'
        $run = {
            param([string]$mode)
            $opt = @{ shadow_forms = 'default'; shader_replace = $mode }
            [Environment]::SetEnvironmentVariable('VELO_SHADER_REPLACE', $null)
            . $pick
            $env:VELO_SHADER_REPLACE
        }
        New-Item -ItemType Directory -Force $bin | Out-Null
        foreach ($mode in 'auto', 'on', 'off') { Assert-Equal 'off' (& $run $mode) }
        New-Item -ItemType Directory -Force $srBin | Out-Null
        Set-Content -LiteralPath (Join-Path $srBin 'test') -Value ''
        Assert-Equal 'off' (& $run 'auto')
        Assert-Equal $srBin (& $run 'on')
        Assert-Equal 'off' (& $run 'off')
        Set-Content -LiteralPath (Join-Path $srBin '0123456789abcdef.compute.dxil') -Value ''
        Assert-Equal $srBin (& $run 'auto')
        Assert-Equal $srBin (& $run 'on')
        Assert-Equal 'off' (& $run 'off')
        $env:VELO_SHADER_REPLACE = 'custom'
        $opt = @{ shadow_forms = 'default'; shader_replace = 'off' }
        . $pick
        Assert-Equal 'custom' $env:VELO_SHADER_REPLACE
        [Environment]::SetEnvironmentVariable('VELO_SHADER_REPLACE', $null)
        Remove-Item -LiteralPath $bin -Recurse -Force
    }
    Test-Case 'shader compile ship defaults: packfile cache and deferred drain on, full prewarm, env.ini 0 kept' {
        . (Get-TestStatement $launch '^\$runtimeDefaults =')
        Assert-Equal '1' $runtimeDefaults['VELO_PACKFILE_CACHE']
        Assert-Equal '1' $runtimeDefaults['VELO_DEFERRED_DRAIN']
        Assert-Equal 'full' $runtimeDefaults['VELO_PREWARM_TIER']
        $reset = Get-TestStatement $launch '^Get-ChildItem env:VELO_\*'
        $apply = Get-TestStatement $launch '^foreach \(\$key in \$runtimeDefaults\.Keys\)'
        $shipped = @('VELO_PACKFILE_CACHE', 'VELO_DEFERRED_DRAIN', 'VELO_PREWARM_TIER')
        function Get-ChildItem { $shipped | ForEach-Object { Get-Item "env:$_" -ErrorAction SilentlyContinue } }
        foreach ($name in $shipped) { [Environment]::SetEnvironmentVariable($name, $null) }
        . $reset
        . $apply
        Assert-Equal '1' $env:VELO_PACKFILE_CACHE
        Assert-Equal '1' $env:VELO_DEFERRED_DRAIN
        Assert-Equal 'full' $env:VELO_PREWARM_TIER
        $env:VELO_PACKFILE_CACHE = '0'
        $env:VELO_DEFERRED_DRAIN = '0'
        . $reset
        . $apply
        Assert-Equal '0' $env:VELO_PACKFILE_CACHE
        Assert-Equal '0' $env:VELO_DEFERRED_DRAIN
        foreach ($name in $shipped) { [Environment]::SetEnvironmentVariable($name, $null) }
        . $apply
        [IO.File]::WriteAllLines($envIni, @('VELO_PACKFILE_CACHE = 0', 'VELO_DEFERRED_DRAIN = 0', 'VELO_PREWARM_TIER = essential'))
        Set-EnvIni $envIni
        Assert-Equal '0' $env:VELO_PACKFILE_CACHE
        Assert-Equal '0' $env:VELO_DEFERRED_DRAIN
        Assert-Equal 'essential' $env:VELO_PREWARM_TIER
        Assert-Equal $true ($launch.Extent.Text.IndexOf('foreach ($key in $runtimeDefaults.Keys)') -lt $launch.Extent.Text.IndexOf('Set-EnvIni (Join-Path'))
        foreach ($name in $shipped) { [Environment]::SetEnvironmentVariable($name, $null) }
    }

    Test-Case 'owned compaction follows the detected vendor, defers unknown adapters and respects env.ini' {
        . (Get-TestFunction $launch 'Test-AmdAdapter')
        . (Get-TestFunction $launch 'Apply-AdapterRuntimeDefaults')
        Assert-Equal $true (Test-AmdAdapter 'AMD Radeon RX 9070 XT' 'PCI\VEN_1002&DEV_7550')
        Assert-Equal $true (Test-AmdAdapter 'Radeon RX 7900 XT' '')
        Assert-Equal $true (Test-AmdAdapter 'Display Adapter' 'pci\ven_1002&dev_744c')
        Assert-Equal $false (Test-AmdAdapter 'NVIDIA GeForce RTX 5090' 'PCI\VEN_10DE&DEV_2B85')
        Assert-Equal $false (Test-AmdAdapter 'Intel(R) Arc(TM) B580 Graphics' 'PCI\VEN_8086&DEV_E20B')
        Assert-Equal $false (Test-AmdAdapter '' '')

        $apply = Get-TestStatement $launch '^foreach \(\$key in \$runtimeDefaults\.Keys\)'
        foreach ($case in @(
            @{ Name = 'AMD Radeon RX 9070 XT'; DeviceId = 'PCI\VEN_1002&DEV_7550'; Expected = '0' },
            @{ Name = 'NVIDIA GeForce RTX 5090'; DeviceId = 'PCI\VEN_10DE&DEV_2B85'; Expected = '1' },
            @{ Name = 'Intel(R) Arc(TM) B580 Graphics'; DeviceId = ''; Expected = '1' },
            @{ Name = 'Display Adapter'; DeviceId = ''; Expected = $null },
            @{ Name = ''; DeviceId = ''; Expected = $null }
        )) {
            . (Get-TestStatement $launch '^\$runtimeDefaults =')
            [Environment]::SetEnvironmentVariable('VELO_RT_OWN_COMPACTION', $null)
            Apply-AdapterRuntimeDefaults $runtimeDefaults ([pscustomobject]@{ Name = $case.Name; DeviceId = $case.DeviceId })
            . $apply
            Assert-Equal $case.Expected $env:VELO_RT_OWN_COMPACTION
        }
        # Explicit env.ini override wins over the AMD default.
        [Environment]::SetEnvironmentVariable('VELO_RT_OWN_COMPACTION', $null)
        . (Get-TestStatement $launch '^\$runtimeDefaults =')
        Apply-AdapterRuntimeDefaults $runtimeDefaults ([pscustomobject]@{ Name = 'AMD Radeon RX 9070 XT'; DeviceId = 'PCI\VEN_1002&DEV_7550' })
        . $apply
        Assert-Equal '0' $env:VELO_RT_OWN_COMPACTION
        [IO.File]::WriteAllText($envIni, 'VELO_RT_OWN_COMPACTION = 1')
        Set-EnvIni $envIni
        Assert-Equal '1' $env:VELO_RT_OWN_COMPACTION
        Assert-Equal $true ($launch.Extent.Text.IndexOf('Apply-AdapterRuntimeDefaults $runtimeDefaults $primaryAdapter') -lt $launch.Extent.Text.IndexOf('Set-EnvIni (Join-Path'))

        # M1 multi-adapter check: Ryzen iGPU (512 MiB VEN_1002) + RTX 5090 (32 GiB VEN_10DE) picks RTX 5090 -> compaction stays 1.
        . (Get-TestFunction $launch 'Get-PrimaryRenderAdapter')
        $multiAdapterResult = & {
            $onLinux = $false
            $mockProps = @{
                'mock://0000' = [pscustomobject]@{ DriverDesc = 'AMD Radeon(TM) Graphics'; 'HardwareInformation.qwMemorySize' = [int64](512MB); MatchingDeviceId = 'pci\ven_1002&dev_164e' }
                'mock://0001' = [pscustomobject]@{ DriverDesc = 'NVIDIA GeForce RTX 5090'; 'HardwareInformation.qwMemorySize' = [int64](32GB); MatchingDeviceId = 'pci\ven_10de&dev_2b85' }
            }
            function Get-ChildItem($Path, $ErrorAction) {
                @([pscustomobject]@{ PSPath = 'mock://0000' }, [pscustomobject]@{ PSPath = 'mock://0001' })
            }
            function Get-ItemProperty($LiteralPath, $ErrorAction) { $mockProps[$LiteralPath] }
            Get-PrimaryRenderAdapter -1
        }
        Assert-Equal 'NVIDIA GeForce RTX 5090' $multiAdapterResult.Name
        Assert-Equal 'pci\ven_10de&dev_2b85' $multiAdapterResult.DeviceId
        Assert-Equal 32768 $multiAdapterResult.VramMb
        [Environment]::SetEnvironmentVariable('VELO_RT_OWN_COMPACTION', $null)
        . (Get-TestStatement $launch '^\$runtimeDefaults =')
        Apply-AdapterRuntimeDefaults $runtimeDefaults $multiAdapterResult
        . $apply
        Assert-Equal '1' $env:VELO_RT_OWN_COMPACTION
    }

    Test-Case 'updater and both save imports recognize Zen 5 and standard builds' {
        . (Get-TestFunction (Read-ScriptAst 'updater.ps1') 'Get-GameProcesses')
        $saves = Read-ScriptAst 'saves.ps1'
        function Get-CimInstance($ClassName, $Filter) {
            if ($ClassName -eq 'Win32_Process' -and $Filter.Contains("Name='$($process.Name)'")) { $process }
        }
        foreach ($exe in 'velo.exe', 'velo-znver5.exe', 'velo-alderlake.exe', 'velo-diag.exe', 'velo-bench.exe') {
            $process = [pscustomobject]@{ Name = $exe; CommandLine = "$exe run" }
            Assert-Equal $exe (Get-GameProcesses).Name
            foreach ($import in 'Import-VeloSaves', 'Import-VeloSaveSlots') {
                # Evaluate just the running-game check, before any save I/O.
                $fn = $saves.Find({ param($n) $n -is [FunctionDefinitionAst] -and $n.Name -eq $import }, $false)
                $guard = [scriptblock]::Create($fn.Body.EndBlock.Statements[0].Extent.Text)
                $process.CommandLine = "$exe run"
                $message = try { & $guard } catch { $_.Exception.Message }
                Assert-Equal 'the game is running: close it, then import' $message
                $process.CommandLine = "$exe hdr-view"
                & $guard
            }
        }
    }

    Test-Case 'all 12 packaged launcher scripts parse cleanly' {
        $scripts = @(Get-ChildItem (Join-Path $LauncherRoot 'bin') -Filter '*.ps1' -File)
        Assert-Equal 12 $scripts.Count
        foreach ($file in $scripts) { $null = Read-ScriptAst $file.Name }
    }

    Test-Case 'Resolve-SubrenderWorkers protects 6-core CPUs and keeps 8 workers on 16T+' {
        . (Get-TestFunction $launch 'Resolve-SubrenderWorkers')
        foreach ($pair in @(@(0, '5'), @(6, '5'), @(8, '5'), @(12, '5'), @(13, '6'), @(15, '6'), @(16, '8'), @(24, '8'), @(32, '8'))) {
            Assert-Equal $pair[1] (Resolve-SubrenderWorkers $pair[0] 'on')
        }
        Assert-Equal '8' (Resolve-SubrenderWorkers 12 'off')
    }

    Test-Case 'launch exports the recorder count and honors the final env.ini override' {
        . (Get-TestFunction $launch 'Resolve-SubrenderWorkers')
        $selectCpuCount = Get-TestStatement $launch '^\$logicalCpus ='
        $exportWorkers = Get-TestStatement $launch '^if \(-not \$env:VELO_SUBRENDER_WORKERS -and'
        $applyEnvIni = Get-TestStatement $launch '^Set-EnvIni \(Join-Path \$here ''env.ini''\)'
        $here = Join-Path $temp 'subrender-launch'
        $null = New-Item -Path $here -ItemType Directory
        $optionsPath = Join-Path $here 'options.ini'
        $savedWorkers = [Environment]::GetEnvironmentVariable('VELO_SUBRENDER_WORKERS')
        $savedAlias = [Environment]::GetEnvironmentVariable('VELO_RECORDER_WORKERS')
        try {
            [Environment]::SetEnvironmentVariable('VELO_RECORDER_WORKERS', $null)
            $environmentOverrides = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
            foreach ($case in @(
                @{ ThreadsAuto = 'on'; Logical = 12; Workers = '5' },
                @{ ThreadsAuto = 'on'; Logical = 14; Workers = '6' },
                @{ ThreadsAuto = 'on'; Logical = 20; Workers = '8' },
                @{ ThreadsAuto = 'off'; Logical = 12; Workers = '8' }
            )) {
                [IO.File]::WriteAllText($optionsPath, "threads_auto = $($case.ThreadsAuto)")
                $opt = (Read-TestOptions $optionsPath).Values
                $OverrideLogicalProcessors = $case.Logical
                [Environment]::SetEnvironmentVariable('VELO_SUBRENDER_WORKERS', $null)
                . $selectCpuCount
                . $exportWorkers
                Assert-Equal $case.Workers $env:VELO_SUBRENDER_WORKERS
            }
            [Environment]::SetEnvironmentVariable('VELO_SUBRENDER_WORKERS', $null)
            $env:VELO_RECORDER_WORKERS = '4'
            . $exportWorkers
            Assert-Equal $null $env:VELO_SUBRENDER_WORKERS
            $env:VELO_SUBRENDER_WORKERS = '5'
            . $exportWorkers
            Assert-Equal '5' $env:VELO_SUBRENDER_WORKERS
            Assert-Equal '4' $env:VELO_RECORDER_WORKERS

            [Environment]::SetEnvironmentVariable('VELO_SUBRENDER_WORKERS', $null)
            [Environment]::SetEnvironmentVariable('VELO_RECORDER_WORKERS', $null)
            [IO.File]::WriteAllText((Join-Path $here 'env.ini'), 'VELO_RECORDER_WORKERS = 6')
            . $applyEnvIni
            . $exportWorkers
            Assert-Equal '6' $env:VELO_RECORDER_WORKERS
            Assert-Equal $null $env:VELO_SUBRENDER_WORKERS

            [IO.File]::WriteAllText((Join-Path $here 'env.ini'), 'VELO_SUBRENDER_WORKERS = 7')
            . $applyEnvIni
            . $exportWorkers
            Assert-Equal '7' $env:VELO_SUBRENDER_WORKERS
            Assert-Equal $true ($environmentOverrides.Contains('VELO_SUBRENDER_WORKERS'))

            [Environment]::SetEnvironmentVariable('VELO_RECORDER_WORKERS', $null)
            [IO.File]::WriteAllText((Join-Path $here 'env.ini'), 'VELO_SUBRENDER_WORKERS =')
            . $applyEnvIni
            . $exportWorkers
            Assert-Equal $null $env:VELO_SUBRENDER_WORKERS
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_SUBRENDER_WORKERS', $savedWorkers)
            [Environment]::SetEnvironmentVariable('VELO_RECORDER_WORKERS', $savedAlias)
        }
    }

    Test-Case 'default cpu_cores leaves VELO_CORES unset for Rust hybrid defaults while honoring no-lpe and overrides' {
        function Get-ChildItem { Get-Item Env:VELO_CORES -ErrorAction SilentlyContinue }

        $here = Split-Path -Parent $envIni
        $ToolEnv = Join-Path $here 'tool-env.ini'
        $runtimeDefaults = @{}
        $previousCores = $env:VELO_CORES
        $statements = @(
            '^\$coresFromShell =', '^Get-ChildItem env:VELO_\*', '^if \(\$opt\[''cpu_cores''\] -ne ''fast''\)',
            '^\$environmentOverrides =', '^if \(\$ToolEnv\)', '^Set-EnvIni \(Join-Path \$here'
        ) | ForEach-Object { Get-TestStatement $launch $_ }
        try {
            foreach ($case in @(
                @{ Option = 'cpu_cores = fast' },
                @{ Option = '' },
                @{ Option = 'cpu_cores =' },
                @{ Option = 'cpu_cores = default' },
                @{ Option = 'cpu_cores = no-lpe'; Expected = 'no-lpe' },
                @{ Option = 'cpu_cores = free'; Expected = 'free' },
                @{ Option = 'cpu_cores = title'; Shell = 'free'; Expected = 'title' },
                @{ Shell = 'title'; Expected = 'title' },
                @{ Shell = 'no-lpe'; Expected = 'no-lpe' },
                @{ Shell = 'title'; Tool = 'VELO_CORES=fast'; Expected = 'fast' },
                @{ Shell = 'title'; Tool = 'VELO_CORES=' },
                @{ Tool = 'VELO_CORES=fast'; Ini = $(if ([IO.Path]::DirectorySeparatorChar -eq '\') { 'velo_cores = title' } else { 'VELO_CORES = title' }); Expected = 'title' },
                @{ Ini = 'velo_cores = title'; Expected = $(if ([IO.Path]::DirectorySeparatorChar -eq '\') { 'title' } else { $null }); ExpectOverride = $true },
                @{ Shell = 'title'; Ini = 'VELO_CORES =' }
            )) {
                [IO.File]::WriteAllText($optsIni, [string]$case.Option)
                [IO.File]::WriteAllText($ToolEnv, [string]$case.Tool)
                [IO.File]::WriteAllText($envIni, [string]$case.Ini)
                $options = Read-TestOptions $optsIni
                $opt = $options.Values
                [Environment]::SetEnvironmentVariable('velo_cores', $null)
                [Environment]::SetEnvironmentVariable('VELO_CORES', $case.Shell)
                foreach ($statement in $statements) { . $statement }
                Assert-Equal $case.Expected $env:VELO_CORES
                if ($case.ExpectOverride) { Assert-Equal $true ($environmentOverrides.Contains('VELO_CORES')) }
            }
        } finally {
            [Environment]::SetEnvironmentVariable('velo_cores', $null)
            [Environment]::SetEnvironmentVariable('VELO_CORES', $previousCores)
        }
    }

    Test-Case 'Resolve-AudioDeviceMs parses aliases, numeric values, and clamps at 200 ms' {
        . (Get-TestFunction $launch 'Resolve-AudioDeviceMs')
        foreach ($pair in @(@('default', ''), @('off', ''), @('0', ''), @('low', '40'), @('medium', '80'), @('high', '120'), @('40', '40'), @('80', '80'), @('120', '120'), @('500', '200'))) {
            Assert-Equal $pair[1] (Resolve-AudioDeviceMs $pair[0])
        }
        [IO.File]::WriteAllLines($optsIni, @('audio_buffer = medium'))
        $o = Read-TestOptions $optsIni
        Assert-Equal 'medium' $o.Values['audio_buffer']
    }

    Test-Case 'Developer Mode accepts the OnWindows override' {
        Assert-Equal $true (Get-WindowsDeveloperMode -OnWindows $true -ReadRegistry { @{ AllowDevelopmentWithoutDevLicense = 1 } })
        Assert-Equal $null (Get-WindowsDeveloperMode -OnWindows $false -ReadRegistry { throw 'unexpected registry read' })
    }

    Test-Case 'DLSS RR seeds Balanced in settings for unset modes and keeps F10 choices' {
        . (Get-TestFunction $launch 'Resolve-StartupProfile')
        . (Get-TestFunction $launch 'Apply-LaunchProfileOptions')
        . (Get-TestFunction $launch 'Read-PresetSnapshot')
        . (Get-TestFunction $launch 'Resolve-PresetFile')
        foreach ($define in $script:schema) { . $define }
        $profileBlock = Get-TestStatement $launch '^if \(\$Profile\)'
        $runtime = Get-TestStatement $launch '(?s)^if \(-not \$tool\) \{\s+try \{ Seed-GameSettings .*?-SeedRrMode'
        $gameIniPath = Join-Path $temp 'rr-default-settings.ini'
        $bin = $Bin; $here = $LauncherRoot; $tool = $false; $SeriesS = $false
        $startupProfile = Resolve-StartupProfile '' $false $false $false 'Series S' '' 8192 $false
        Assert-Equal 'persisted-auto' $startupProfile.Source
        $Profile = $startupProfile.Profile
        $options = Read-TestOptions $bundled
        $opt = $options.Values; $fromIni = $options.Explicit
        foreach ($upscaler in 'dlss-rr', 'dlss') {
            foreach ($mode in '', 'default', 'quality', 'performance', 'ultra performance', 'ultra-performance', 'dlaa') {
                $iniLines = @('upscaler = ' + $upscaler)
                if ($mode) { $iniLines += "rr_mode = $mode # keep a selected value" }
                [IO.File]::WriteAllLines($gameIniPath, $iniLines)
                . $profileBlock
                . $runtime
                Assert-Equal $null $env:VELO_DLSS_RR_SCALE
                $seededMode = Get-GameSettingValue (Read-GameSettingsFile $gameIniPath) 'rr_mode'
                if ($mode) { Assert-Equal $mode $seededMode }
                else { Assert-Equal $true ([string]::IsNullOrEmpty($seededMode)) }
                Assert-Equal ($iniLines -join '|') ([IO.File]::ReadAllLines($gameIniPath) -join '|')
            }
        }

        [IO.File]::WriteAllLines($gameIniPath, @('upscaler = dlss-rr', 'rr_mode = default'))
        $tool = $true
        . $runtime
        Assert-Equal 'default' (Get-GameSettingValue (Read-GameSettingsFile $gameIniPath) 'rr_mode')
        $tool = $false
        & {
            function Read-GameSettingsFile { throw [IO.IOException]::new('sharing violation') }
            . $runtime
        }
        Assert-Equal 'default' (Get-GameSettingValue (Read-GameSettingsFile $gameIniPath) 'rr_mode')
    }

    Test-Case 'explicit RR scale overrides win while settings retain the Balanced fallback' {
        $runtime = Get-TestStatement $launch '(?s)^if \(-not \$tool\) \{\s+try \{ Seed-GameSettings .*?-SeedRrMode'
        $resetEnv = Get-TestStatement $launch '^Get-ChildItem env:VELO_\*'
        $envRead = Get-TestStatement $launch '^Set-EnvIni \(Join-Path \$here'
        $gameIniPath = Join-Path $temp 'rr-override-settings.ini'
        $here = Join-Path $temp 'rr-override'
        $null = New-Item -ItemType Directory -Path $here
        $tool = $false
        $runtimeDefaults = @{}
        $environmentOverrides = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
        function Get-ChildItem { Get-Item env:VELO_DLSS_RR_SCALE }
        try {
            [IO.File]::WriteAllLines($gameIniPath, @('upscaler = dlss', 'rr_mode = default'))
            $env:VELO_DLSS_RR_SCALE = 'native'
            . $resetEnv
            Assert-Equal 'native' $env:VELO_DLSS_RR_SCALE
            [IO.File]::WriteAllText((Join-Path $here 'env.ini'), 'VELO_UPSCALER = dlss-rr')
            . $envRead
            . $runtime
            Assert-Equal 'native' $env:VELO_DLSS_RR_SCALE
            Assert-Equal 'default' (Get-GameSettingValue (Read-GameSettingsFile $gameIniPath) 'rr_mode')

            [IO.File]::WriteAllText((Join-Path $here 'env.ini'), 'VELO_DLSS_RR_SCALE = quality')
            . $envRead
            . $runtime
            Assert-Equal 'quality' $env:VELO_DLSS_RR_SCALE

            [IO.File]::WriteAllText((Join-Path $here 'env.ini'), 'VELO_DLSS_RR_SCALE =')
            . $envRead
            . $runtime
            Assert-Equal $null $env:VELO_DLSS_RR_SCALE
        } finally {
            foreach ($name in 'VELO_UPSCALER', 'VELO_DLSS_RR_SCALE') { [Environment]::SetEnvironmentVariable($name, $null) }
        }
    }

    function Get-RrBlendStartup {
        $statements = @($launch.EndBlock.Statements)
        $first = @(0..($statements.Count - 1) | Where-Object { $statements[$_].Extent.Text -cmatch '^\$curUpscaler = ''''' })
        if ($first.Count -ne 1) { throw "Expected one `$curUpscaler start, found $($first.Count)" }
        $last = $first[0]
        while (-not $statements[$last].Extent.Text.Contains('VELO_RR_RT_BLEND')) { $last++ }
        $text = $launch.Extent.Text.Substring($statements[$first[0]].Extent.StartOffset, $statements[$last].Extent.EndOffset - $statements[$first[0]].Extent.StartOffset)
        [pscustomobject]@{ Text = $text; Block = [scriptblock]::Create($text) }
    }

    Test-Case 'RR startup exports only off from launcher options' {
        $rrStartup = (Get-RrBlendStartup).Block
        $gameIniPath = Join-Path $temp 'rr-rt-blend-settings.ini'
        try {
            foreach ($upscaler in 'dlss-rr', 'dlss') {
                [IO.File]::WriteAllText($gameIniPath, "upscaler = $upscaler")
                foreach ($blend in 'auto', 'off', '0', '0.5', 'raw', 'bypass') {
                    $env:VELO_RR_RT_BLEND = $null
                    $env:VELO_RR_HIT_DISTANCE = $null
                    $opt = @{ rr_rt_blend = $blend }
                    . $rrStartup
                    Assert-Equal $(if ($upscaler -eq 'dlss-rr') { '1' } else { $null }) $env:VELO_RR_HIT_DISTANCE
                    Assert-Equal $(if ($blend -eq 'off') { 'off' } else { $null }) $env:VELO_RR_RT_BLEND
                }
            }
        } finally {
            $env:VELO_RR_RT_BLEND = $null
            $env:VELO_RR_HIT_DISTANCE = $null
        }
    }

    Test-Case 'rr_rt_blend: env.ini overrides the exported choice and can take it away' {
        $rrStartup = Get-RrBlendStartup
        $envRead = Get-TestStatement $launch '^Set-EnvIni \(Join-Path \$here'
        Assert-Equal $true ($launch.Extent.Text.IndexOf($rrStartup.Text) -lt $launch.Extent.Text.IndexOf('Set-EnvIni (Join-Path'))
        $here = Join-Path $temp 'rr-rt-blend-env'
        $null = New-Item -ItemType Directory -Path $here
        $envIni = Join-Path $here 'env.ini'
        $gameIniPath = Join-Path $here 'settings.ini'
        [IO.File]::WriteAllLines($gameIniPath, @('upscaler = dlss'))
        $environmentOverrides = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
        try {
            foreach ($case in @(@('off', 'VELO_RR_RT_BLEND = 0.5', '0.5'), @('auto', 'VELO_RR_RT_BLEND = off', 'off'), @('off', 'VELO_RR_RT_BLEND =', $null))) {
                foreach ($name in 'VELO_RR_RT_BLEND', 'VELO_RR_HIT_DISTANCE') { [Environment]::SetEnvironmentVariable($name, $null) }
                $opt = @{ rr_rt_blend = $case[0] }
                . $rrStartup.Block
                Assert-Equal $(if ($case[0] -eq 'auto') { $null } else { $case[0] }) $env:VELO_RR_RT_BLEND
                [IO.File]::WriteAllText($envIni, $case[1])
                . $envRead
                Assert-Equal $case[2] $env:VELO_RR_RT_BLEND
                Assert-Equal $true $environmentOverrides.Contains('VELO_RR_RT_BLEND')
            }
        } finally {
            foreach ($name in 'VELO_RR_RT_BLEND', 'VELO_RR_HIT_DISTANCE') { [Environment]::SetEnvironmentVariable($name, $null) }
        }
    }

    Test-Case 'RR blend is off in bundled presets and hidden in the launcher' {
        foreach ($name in 'Apply-LaunchProfileOptions', 'Read-PresetSnapshot', 'Resolve-PresetFile') {
            . (Get-TestFunction $launch $name)
        }
        foreach ($presetName in 'Default', 'High End PC', 'PS5 Pro', 'XSX', 'Series S', 'Low-End (6 GB)') {
            $preset = Read-PresetSnapshot (Resolve-PresetFile $Bin $LauncherRoot $presetName)
            Assert-Equal $true ($preset.Lines -ccontains 'launcher.rr_rt_blend = off')
            Assert-Equal $false ($preset.Lines -ccontains 'launcher.rr_rt_blend = auto')
        }
        foreach ($define in $script:schema) { . $define }
        $optsIni = Join-Path $temp 'rr-rt-blend-options.ini'
        [IO.File]::WriteAllText($optsIni, 'rr_rt_blend = off')
        $options = Read-TestOptions $optsIni
        $null = Apply-LaunchProfileOptions 'Series S' $Bin $LauncherRoot $false 'persisted-auto' $options.Values $spec $options.Explicit $false
        Assert-Equal 'off' $options.Values['rr_rt_blend']
        Assert-Equal $false ($launcher.Extent.Text.Contains("Add-Choice 'rr_rt_blend'"))
    }

    Test-Case 'Shader cache: the shared cache-v06 folder under LOCALAPPDATA, else this install''s cache-v06; a preset VELO_CACHE_DIR is kept' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        $cacheStmt = Get-TestStatement $launch '^\$env:VELO_CACHE_DIR = Join-Path \$here'
        Assert-Equal $true ($cacheStmt.ToString().Contains("'cache-v06'"))
        Assert-Equal $false ($launch.Extent.Text.Contains('cache-w5-experimental'))
        Assert-Equal $false ($tracks.Extent.Text.Contains('cache-w5-experimental'))
        . (Get-TestFunction $tracks 'Get-SharedCache')
        $local = Join-Path $temp 'localappdata'
        $shared = Join-Path (Join-Path $local 'velo-epoch3-frontier') 'cache-v06'
        $dir, $why = Get-SharedCache $temp '' $local
        Assert-Equal $shared $dir
        Assert-Equal $true ($why.Contains($shared))
        Assert-Equal 0 @(Get-ChildItem -LiteralPath $shared -Force).Count
        $fallback = Join-Path $temp 'cache-v06'
        $dir, $why = Get-SharedCache $temp '' ''
        Assert-Equal $fallback $dir
        Assert-Equal "this install's own (cache-v06)" $why
        Assert-Equal $true ([IO.File]::ReadAllText((Join-Path $LauncherRoot 'README.txt')).Contains('cache-v06\'))
        $notAFolder = Join-Path $temp 'localappdata-is-a-file'
        Set-Content -LiteralPath $notAFolder -Value ''
        $dir, $why = Get-SharedCache $temp '' $notAFolder
        Assert-Equal $fallback $dir
        $preset = Join-Path (Join-Path $temp 'bench-wave') 'cache'
        $dir, $why = Get-SharedCache $temp $preset $local
        Assert-Equal $preset $dir
        Assert-Equal $true ($why.Contains('kept as it is'))
        Assert-Equal $false (Test-Path -LiteralPath $preset)

        $texts = @($launch.EndBlock.Statements | ForEach-Object { $_.Extent.Text })
        $capture = [array]::IndexOf($texts, '$presetCacheDir = [string]$env:VELO_CACHE_DIR')
        $scrub = @(0..($texts.Count - 1) | Where-Object { $texts[$_] -cmatch '^Get-ChildItem env:VELO_\* \|' })
        Assert-Equal 1 $scrub.Count
        Assert-Equal $true ($capture -ge 0 -and $capture -lt $scrub[0])
        $here = $temp
        $env:VELO_CACHE_DIR = $preset
        . ([scriptblock]::Create($texts[$capture]))
        Remove-Item env:VELO_CACHE_DIR
        . $cacheStmt
        Assert-Equal $fallback $env:VELO_CACHE_DIR
        . (Get-TestStatement $launch '^if \(\$presetCacheDir\) \{ \$env:VELO_CACHE_DIR = \$presetCacheDir \}$')
        Assert-Equal $preset $env:VELO_CACHE_DIR
        $presetCacheDir = ''
        . $cacheStmt
        . (Get-TestStatement $launch '^if \(\$presetCacheDir\) \{ \$env:VELO_CACHE_DIR = \$presetCacheDir \}$')
        Assert-Equal $fallback $env:VELO_CACHE_DIR
        Remove-Item env:VELO_CACHE_DIR
        Assert-Equal $true ($launch.Extent.Text.Contains("if (-not `$presetCacheDir) { `$cacheDir, `$cacheWhy = Select-RunCache (Join-Path `$here 'cache-v06') `$cacheDir `$cacheWhy }"))
    }

    Test-Case 'NVIDIA shader heap: left alone for a preset VELO_CACHE_DIR, else set without the run''s cache folder in its environment' {
        . (Get-TestFunction $setup 'Test-ShaderHeapPromptBypass')
        $heapStmt = Get-TestStatement $launch '(?s)^if \(.*Set-ShaderHeap -Yes -ExePath \$exe'
        function Test-Nvidia { $true }
        function Get-WantedShaderHeapMb { 2048 }
        function Get-ShaderHeapMb([string]$ExePath) { 0 }
        $script:heapEnv = @()
        function Set-ShaderHeap([switch]$Yes, [string]$ExePath) { $script:heapEnv += , [string]$env:VELO_CACHE_DIR; $true }
        $tool = $false
        $onLinux = $false
        $exe = 'C:\velo\bin\velo.exe'
        $presetCacheDir = 'D:\velo\waves\w1\cache'
        $env:VELO_CACHE_DIR = $presetCacheDir
        . $heapStmt
        Assert-Equal 0 $script:heapEnv.Count
        Assert-Equal $presetCacheDir $env:VELO_CACHE_DIR
        $presetCacheDir = ''
        $env:VELO_CACHE_DIR = 'C:\fixture\AppData\Local\velo-epoch3-frontier\cache-v06'
        . $heapStmt
        Assert-Equal 1 $script:heapEnv.Count
        Assert-Equal '' $script:heapEnv[0]
        Assert-Equal 'C:\fixture\AppData\Local\velo-epoch3-frontier\cache-v06' $env:VELO_CACHE_DIR
        Remove-Item env:VELO_CACHE_DIR
    }

    Test-Case 'cache-v06 moves once into the shared cache folder: renamed on one drive, copied whole across drives' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        . (Get-TestFunction $tracks 'Move-LegacyCache')
        . (Get-TestFunction $tracks 'Get-MissingCacheItems')
        . (Get-TestFunction $tracks 'Get-PackScopes')
        . (Get-TestFunction $tracks 'Test-HasPack')
        . (Get-TestFunction $tracks 'Test-CompleteGenerationDir')
        . (Get-TestFunction $tracks 'Publish-CacheItem')
        . (Get-TestFunction $tracks 'Copy-ToStaging')
        . (Get-TestFunction $tracks 'Move-CacheItem')
        . (Get-TestFunction $tracks 'Resolve-RealPath')
        $mig = Join-Path $temp 'migrate'
        function New-OldCache([string]$at, [string]$record) {
            New-Item -ItemType Directory -Force (Join-Path (Join-Path $at 'shaders') 'ab'), (Join-Path $at 'pipelines') | Out-Null
            Set-Content -LiteralPath (Join-Path (Join-Path (Join-Path $at 'shaders') 'ab') 'cd') -Value $record
            Set-Content -LiteralPath (Join-Path (Join-Path $at 'pipelines') 'list.txt') -Value 'list'
        }
        function Read-Record([string]$at) { Get-Content -LiteralPath (Join-Path (Join-Path (Join-Path $at 'shaders') 'ab') 'cd') }

        $old = Join-Path $mig 'cache-v06'
        $new = Join-Path $mig 'shared'
        New-OldCache $old 'first'
        $said = @(Move-LegacyCache $old $new $true)
        Assert-Equal 1 $said.Count
        Assert-Equal $true ($said[0].Contains('moved'))
        Assert-Equal 'first' (Read-Record $new)
        Assert-Equal 'list' (Get-Content -LiteralPath (Join-Path (Join-Path $new 'pipelines') 'list.txt'))
        Assert-Equal 0 @(Get-ChildItem -LiteralPath $old -Force).Count

        New-OldCache $old 'second'
        Assert-Equal 0 @(Move-LegacyCache $old $new $true).Count
        Assert-Equal 'first' (Read-Record $new)
        Assert-Equal 'second' (Read-Record $old)
        Assert-Equal 0 @(Move-LegacyCache $new $new $true).Count
        Assert-Equal 0 @(Move-LegacyCache (Join-Path $mig 'absent') (Join-Path $mig 'elsewhere') $true).Count
        Assert-Equal $false (Test-Path -LiteralPath (Join-Path $mig 'elsewhere'))

        $other = Join-Path $mig 'other-drive'
        [void][IO.Directory]::CreateDirectory($other)
        $said = @(Move-LegacyCache $old $other $false)
        Assert-Equal $true ($said[0].Contains('copied'))
        Assert-Equal 'second' (Read-Record $other)
        Assert-Equal 'second' (Read-Record $old)
        Assert-Equal 0 @(Get-ChildItem -LiteralPath $mig -Force -Filter 'other-drive.staging-*').Count
    }

    Test-Case 'cache-v06 migration resumes the items a failed launch left behind, keeps others'' staging, and sees through junctions' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        . (Get-TestFunction $tracks 'Move-LegacyCache')
        . (Get-TestFunction $tracks 'Get-MissingCacheItems')
        . (Get-TestFunction $tracks 'Get-PackScopes')
        . (Get-TestFunction $tracks 'Test-HasPack')
        . (Get-TestFunction $tracks 'Test-CompleteGenerationDir')
        . (Get-TestFunction $tracks 'Publish-CacheItem')
        . (Get-TestFunction $tracks 'Copy-ToStaging')
        . (Get-TestFunction $tracks 'Move-CacheItem')
        . (Get-TestFunction $tracks 'Resolve-RealPath')
        $mig = Join-Path $temp 'migrate-resume'
        function New-Legacy([string]$at) {
            New-Item -ItemType Directory -Force (Join-Path $at 'shaders'), (Join-Path $at 'pipelines') | Out-Null
            Set-Content -LiteralPath (Join-Path (Join-Path $at 'shaders') 'record') -Value 'legacy-shader'
            Set-Content -LiteralPath (Join-Path (Join-Path $at 'pipelines') 'list.txt') -Value 'legacy-list'
        }
        function Read-Kept([string]$at, [string]$name, [string]$file) { Get-Content -LiteralPath (Join-Path (Join-Path $at $name) $file) }

        foreach ($sameDrive in $true, $false) {
            $old = Join-Path $mig "old-$sameDrive"
            $new = Join-Path $mig "shared dir $sameDrive"
            New-Legacy $old
            New-Item -ItemType Directory -Force (Join-Path $new 'pipelines') | Out-Null
            Set-Content -LiteralPath (Join-Path (Join-Path $new 'pipelines') 'list.txt') -Value 'already-moved'
            $foreign = @("$new.migrating", "$new.staging-1-0000")
            foreach ($f in $foreign) { New-Item -ItemType Directory -Force (Join-Path $f 'owned-elsewhere') | Out-Null }

            $said = @(Move-LegacyCache $old $new $sameDrive)
            Assert-Equal 1 $said.Count
            Assert-Equal $true ($said[0].Contains($(if ($sameDrive) { 'moved' } else { 'copied' })))
            Assert-Equal 'legacy-shader' (Read-Kept $new 'shaders' 'record')
            Assert-Equal 'already-moved' (Read-Kept $new 'pipelines' 'list.txt')
            Assert-Equal (-not $sameDrive) (Test-Path -LiteralPath (Join-Path $old 'shaders'))
            foreach ($f in $foreign) { Assert-Equal $true (Test-Path -LiteralPath (Join-Path $f 'owned-elsewhere')) }
            $leftover = @(Get-ChildItem -LiteralPath $mig -Force -Filter "shared dir $sameDrive.staging-*" | Where-Object { $_.Name -ne "shared dir $sameDrive.staging-1-0000" })
            Assert-Equal 0 $leftover.Count
            Assert-Equal 0 @(Move-LegacyCache $old $new $sameDrive).Count
        }

        $real = Join-Path $mig 'real cache'
        New-Legacy $real
        $alias = Join-Path $mig 'alias cache'
        $linkType = if ($env:OS -eq 'Windows_NT') { 'Junction' } else { 'SymbolicLink' }
        New-Item -ItemType $linkType -Path $alias -Value $real | Out-Null
        $parentAlias = Join-Path $temp 'migrate-resume-parent'
        New-Item -ItemType $linkType -Path $parentAlias -Value $mig | Out-Null
        Assert-Equal (Resolve-RealPath $real) (Resolve-RealPath $alias)
        Assert-Equal (Resolve-RealPath $real) (Resolve-RealPath (Join-Path $parentAlias 'alias cache'))
        Assert-Equal 0 @(Move-LegacyCache $alias $real).Count
        Assert-Equal 0 @(Move-LegacyCache $real (Join-Path $parentAlias 'real cache')).Count
        Assert-Equal 0 @(Move-LegacyCache (Join-Path $parentAlias 'alias cache') $real $false).Count
        Assert-Equal 'legacy-shader' (Read-Kept $real 'shaders' 'record')
        Assert-Equal 'legacy-list' (Read-Kept $real 'pipelines' 'list.txt')
        [IO.Directory]::Delete($parentAlias)
        [IO.Directory]::Delete($alias)
    }

    Test-Case 'cache-v06 migration merges a legacy folder into the one the game already made, and copies through staging when a move fails' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        . (Get-TestFunction $tracks 'Move-LegacyCache')
        . (Get-TestFunction $tracks 'Get-MissingCacheItems')
        . (Get-TestFunction $tracks 'Get-PackScopes')
        . (Get-TestFunction $tracks 'Test-HasPack')
        . (Get-TestFunction $tracks 'Test-CompleteGenerationDir')
        . (Get-TestFunction $tracks 'Publish-CacheItem')
        . (Get-TestFunction $tracks 'Copy-ToStaging')
        . (Get-TestFunction $tracks 'Move-CacheItem')
        . (Get-TestFunction $tracks 'Resolve-RealPath')
        $mig = Join-Path $temp 'migrate-merge'
        function New-Legacy([string]$at) {
            New-Item -ItemType Directory -Force (Join-Path (Join-Path $at 'shaders') 'ab'), (Join-Path $at 'pipelines') | Out-Null
            Set-Content -LiteralPath (Join-Path (Join-Path $at 'shaders') 'kept') -Value 'legacy-kept'
            Set-Content -LiteralPath (Join-Path (Join-Path $at 'shaders') 'clash') -Value 'legacy-clash'
            Set-Content -LiteralPath (Join-Path (Join-Path (Join-Path $at 'shaders') 'ab') 'cd') -Value 'legacy-nested'
            Set-Content -LiteralPath (Join-Path (Join-Path $at 'pipelines') 'list.txt') -Value 'legacy-list'
        }
        function Read-At([string]$at, [string[]]$parts) { Get-Content -LiteralPath (@($at) + $parts -join '\') }

        foreach ($sameDrive in $true, $false) {
            $old = Join-Path $mig "old-$sameDrive"
            $new = Join-Path $mig "shared-$sameDrive"
            New-Legacy $old
            New-Item -ItemType Directory -Force (Join-Path $new 'shaders') | Out-Null
            Set-Content -LiteralPath (Join-Path (Join-Path $new 'shaders') 'clash') -Value 'game-made'

            $said = @(Move-LegacyCache $old $new $sameDrive)
            Assert-Equal 1 $said.Count
            Assert-Equal $true ($said[0].Contains($(if ($sameDrive) { 'moved' } else { 'copied' })))
            Assert-Equal 'legacy-kept' (Read-At $new 'shaders', 'kept')
            Assert-Equal 'legacy-nested' (Read-At $new 'shaders', 'ab', 'cd')
            Assert-Equal 'legacy-list' (Read-At $new 'pipelines', 'list.txt')
            Assert-Equal 'game-made' (Read-At $new 'shaders', 'clash')
            Assert-Equal 'legacy-clash' (Read-At $old 'shaders', 'clash')
            Assert-Equal (-not $sameDrive) (Test-Path -LiteralPath (Join-Path (Join-Path $old 'shaders') 'kept'))
            Assert-Equal (-not $sameDrive) (Test-Path -LiteralPath (Join-Path $old '.velo-copied'))
            Assert-Equal $false (Test-Path -LiteralPath (Join-Path $new '.velo-copied'))
            Assert-Equal 0 @(Get-ChildItem -LiteralPath $new -Force -Filter '.staging-*').Count
            Assert-Equal 0 @(Move-LegacyCache $old $new $sameDrive).Count
        }

        $old = Join-Path $mig 'old-copied'
        $new = Join-Path $mig 'shared-copied'
        New-Legacy $old
        Assert-Equal 1 @(Move-LegacyCache $old $new $false).Count
        Remove-Item -LiteralPath (Join-Path (Join-Path $new 'shaders') 'kept')
        Assert-Equal 0 @(Move-LegacyCache $old $new $false).Count
        Assert-Equal $false (Test-Path -LiteralPath (Join-Path (Join-Path $new 'shaders') 'kept'))
        $elsewhere = Join-Path $mig 'shared-elsewhere'
        Assert-Equal 1 @(Move-LegacyCache $old $elsewhere $false).Count
        Assert-Equal 'legacy-kept' (Read-At $elsewhere 'shaders', 'kept')
        Assert-Equal $false (Test-Path -LiteralPath (Join-Path $elsewhere '.velo-copied'))

        $realMove = ${function:Move-CacheItem}
        $script:refusedMoves = 0
        $script:stagedIn = @()
        function Move-CacheItem([string]$from, [string]$to) {
            if ($from -notmatch '\.staging-') { $script:refusedMoves++; throw 'the destination is another volume mounted here' }
            $script:stagedIn += ,@((Split-Path -Parent (Split-Path -Parent $from)), (Split-Path -Parent $to))
            & $realMove $from $to
        }
        $old = Join-Path $mig 'old-mounted'
        $new = Join-Path $mig 'shared-mounted'
        New-Legacy $old
        New-Item -ItemType Directory -Force (Join-Path $new 'shaders') | Out-Null
        $said = @(Move-LegacyCache $old $new $true)
        Assert-Equal 1 $said.Count
        Assert-Equal $true ($said[0].Contains('copied'))
        Assert-Equal 4 $script:refusedMoves
        Assert-Equal 'legacy-kept' (Read-At $new 'shaders', 'kept')
        Assert-Equal 'legacy-clash' (Read-At $new 'shaders', 'clash')
        Assert-Equal 'legacy-nested' (Read-At $new 'shaders', 'ab', 'cd')
        Assert-Equal 'legacy-list' (Read-At $new 'pipelines', 'list.txt')
        Assert-Equal 'legacy-kept' (Read-At $old 'shaders', 'kept')
        Assert-Equal 4 $script:stagedIn.Count
        Assert-Equal 0 @($script:stagedIn | Where-Object { $_[0] -ne $_[1] }).Count
        Assert-Equal 3 @($script:stagedIn | Where-Object { $_[0] -eq (Join-Path ([IO.Path]::GetFullPath($new)) 'shaders') }).Count
        Assert-Equal 1 @($script:stagedIn | Where-Object { $_[0] -eq [IO.Path]::GetFullPath($new) }).Count
        Assert-Equal 0 @(Get-ChildItem -LiteralPath $new -Force -Recurse -Filter '.staging-*').Count
        Assert-Equal 0 @(Get-ChildItem -LiteralPath $mig -Force -Filter '*.staging-*').Count
        Assert-Equal 0 @(Move-LegacyCache $old $new $true).Count

        $old = Join-Path $mig 'old-half'
        $new = Join-Path $mig 'shared-half'
        New-Legacy $old
        function Move-CacheItem([string]$from, [string]$to) {
            if ($to -like '*pipelines') { throw 'a file is in use' }
            & $realMove $from $to
        }
        $said = @(Move-LegacyCache $old $new $false)
        Assert-Equal $true ($said[0].Contains('not moved'))
        Assert-Equal $false (Test-Path -LiteralPath (Join-Path $old '.velo-copied'))
        Assert-Equal $false (Test-Path -LiteralPath (Join-Path $new 'pipelines'))
        function Move-CacheItem([string]$from, [string]$to) { & $realMove $from $to }
        Assert-Equal 1 @(Move-LegacyCache $old $new $false).Count
        Assert-Equal 'legacy-list' (Read-At $new 'pipelines', 'list.txt')
        Assert-Equal $true (Test-Path -LiteralPath (Join-Path $old '.velo-copied'))
        Remove-Item function:Move-CacheItem
    }

    Test-Case 'cache-v06 migration never imports a legacy pack beside a pack the shared cache already has' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        . (Get-TestFunction $tracks 'Move-LegacyCache')
        . (Get-TestFunction $tracks 'Get-MissingCacheItems')
        . (Get-TestFunction $tracks 'Get-PackScopes')
        . (Get-TestFunction $tracks 'Test-HasPack')
        . (Get-TestFunction $tracks 'Test-CompleteGenerationDir')
        . (Get-TestFunction $tracks 'Publish-CacheItem')
        . (Get-TestFunction $tracks 'Copy-ToStaging')
        . (Get-TestFunction $tracks 'Move-CacheItem')
        . (Get-TestFunction $tracks 'Resolve-RealPath')
        $mig = Join-Path $temp 'migrate-packs'
        $generation = 'shaders-generation-0000000000000001'
        function New-LegacyPack([string]$at) {
            $shaders = Join-Path $at 'shaders'
            New-Item -ItemType Directory -Force (Join-Path $shaders $generation), (Join-Path $shaders 'aa') | Out-Null
            foreach ($name in 'shaders.data', 'shaders.index', 'shaders.lock', 'shaders.shard-7.bin') {
                Set-Content -LiteralPath (Join-Path $shaders $name) -Value "legacy-$name"
            }
            Set-Content -LiteralPath (Join-Path (Join-Path $shaders $generation) 'shaders.data') -Value 'legacy-generation'
            Set-Content -LiteralPath (Join-Path (Join-Path $shaders 'aa') 'bb') -Value 'legacy-loose'
        }

        foreach ($sameDrive in $true, $false) {
            $old = Join-Path $mig "old-$sameDrive"
            $shared = Join-Path (Join-Path $mig "shared-$sameDrive") 'shaders'
            New-LegacyPack $old
            New-Item -ItemType Directory -Force $shared | Out-Null
            Set-Content -LiteralPath (Join-Path $shared 'shaders.data') -Value 'shared-pack'
            Assert-Equal 1 @(Move-LegacyCache $old (Split-Path -Parent $shared) $sameDrive).Count
            Assert-Equal 'shared-pack' (Get-Content -LiteralPath (Join-Path $shared 'shaders.data'))
            Assert-Equal 'legacy-loose' (Get-Content -LiteralPath (Join-Path (Join-Path $shared 'aa') 'bb'))
            foreach ($name in $generation, 'shaders.index', 'shaders.shard-7.bin') {
                Assert-Equal $false (Test-Path -LiteralPath (Join-Path $shared $name))
            }
            Assert-Equal $false ((Get-Content -LiteralPath (Join-Path $shared 'shaders.lock') -ErrorAction SilentlyContinue) -eq 'legacy-shaders.lock')
        }

        $old = Join-Path $mig 'old-unpacked'
        $shared = Join-Path (Join-Path $mig 'shared-unpacked') 'shaders'
        New-LegacyPack $old
        New-Item -ItemType Directory -Force $shared | Out-Null
        Assert-Equal 1 @(Move-LegacyCache $old (Split-Path -Parent $shared) $true).Count
        Assert-Equal 'legacy-generation' (Get-Content -LiteralPath (Join-Path (Join-Path $shared $generation) 'shaders.data'))
        Assert-Equal 'legacy-shaders.data' (Get-Content -LiteralPath (Join-Path $shared 'shaders.data'))
    }

    Test-Case 'cache-v06 migration leaves the legacy folder alone while another launcher holds the migration lock' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        . (Get-TestFunction $tracks 'Move-LegacyCache')
        . (Get-TestFunction $tracks 'Get-MissingCacheItems')
        . (Get-TestFunction $tracks 'Get-PackScopes')
        . (Get-TestFunction $tracks 'Test-HasPack')
        . (Get-TestFunction $tracks 'Test-CompleteGenerationDir')
        . (Get-TestFunction $tracks 'Publish-CacheItem')
        . (Get-TestFunction $tracks 'Copy-ToStaging')
        . (Get-TestFunction $tracks 'Move-CacheItem')
        . (Get-TestFunction $tracks 'Resolve-RealPath')
        $mig = Join-Path $temp 'migrate-locked'
        $old = Join-Path $mig 'old'
        $new = Join-Path $mig 'shared'
        $lockPath = Join-Path $new '.velo-migrate.lock'
        New-Item -ItemType Directory -Force (Join-Path $old 'shaders'), $new | Out-Null
        Set-Content -LiteralPath (Join-Path (Join-Path $old 'shaders') 'record') -Value 'legacy'
        Set-Content -LiteralPath (Join-Path $old '.velo-migrate.lock') -Value 'legacy-lock'
        Assert-Equal 0 @(Get-MissingCacheItems $old $new | Where-Object { $_.From -like '*.velo-migrate.lock' }).Count

        foreach ($sameDrive in $true, $false) {
            $held = [IO.File]::Open($lockPath, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
            try { $said = @(Move-LegacyCache $old $new $sameDrive) } finally { $held.Dispose() }
            Assert-Equal 1 $said.Count
            Assert-Equal $true ($said[0].Contains('another launcher'))
            Assert-Equal $false (Test-Path -LiteralPath (Join-Path $new 'shaders'))
            Assert-Equal $false (Test-Path -LiteralPath (Join-Path $old '.velo-copied'))
            Assert-Equal 'legacy' (Get-Content -LiteralPath (Join-Path (Join-Path $old 'shaders') 'record'))
        }

        $said = @(Move-LegacyCache $old $new $false)
        Assert-Equal $true ($said[0].Contains('copied'))
        Assert-Equal 'legacy' (Get-Content -LiteralPath (Join-Path (Join-Path $new 'shaders') 'record'))
        Assert-Equal $true (Test-Path -LiteralPath (Join-Path $old '.velo-copied'))
        Assert-Equal $false (Test-Path -LiteralPath $lockPath)
    }

    Test-Case 'cache-v06 migration publishes no legacy pack artifact once a pack appears after the plan is made' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        . (Get-TestFunction $tracks 'Move-LegacyCache')
        . (Get-TestFunction $tracks 'Get-MissingCacheItems')
        . (Get-TestFunction $tracks 'Get-PackScopes')
        . (Get-TestFunction $tracks 'Test-HasPack')
        . (Get-TestFunction $tracks 'Test-CompleteGenerationDir')
        . (Get-TestFunction $tracks 'Publish-CacheItem')
        . (Get-TestFunction $tracks 'Copy-ToStaging')
        . (Get-TestFunction $tracks 'Move-CacheItem')
        . (Get-TestFunction $tracks 'Resolve-RealPath')
        $realMove = ${function:Move-CacheItem}
        $mig = Join-Path $temp 'migrate-late-pack'
        $generation = 'shaders-generation-0000000000000001'
        foreach ($sameDrive in $true, $false) {
            $old = Join-Path $mig "old-$sameDrive"
            $legacy = Join-Path $old 'shaders'
            $shared = Join-Path (Join-Path $mig "shared-$sameDrive") 'shaders'
            New-Item -ItemType Directory -Force (Join-Path $legacy $generation), (Join-Path $legacy 'aa'), $shared | Out-Null
            foreach ($name in 'shaders.data', 'shaders.index', 'shaders.lock', 'shaders.shard-7.bin') {
                Set-Content -LiteralPath (Join-Path $legacy $name) -Value "legacy-$name"
            }
            Set-Content -LiteralPath (Join-Path (Join-Path $legacy $generation) 'shaders.data') -Value 'legacy-generation'
            Set-Content -LiteralPath (Join-Path (Join-Path $legacy 'aa') 'bb') -Value 'legacy-loose'
            $script:gamePack = Join-Path $shared 'shaders.data'
            function Move-CacheItem([string]$from, [string]$to) {
                if (-not (Test-Path -LiteralPath $script:gamePack)) { Set-Content -LiteralPath $script:gamePack -Value 'game-pack' }
                & $realMove $from $to
            }

            Assert-Equal 1 @(Move-LegacyCache $old (Split-Path -Parent $shared) $sameDrive).Count
            Assert-Equal 'game-pack' (Get-Content -LiteralPath (Join-Path $shared 'shaders.data'))
            Assert-Equal 'legacy-loose' (Get-Content -LiteralPath (Join-Path (Join-Path $shared 'aa') 'bb'))
            foreach ($name in $generation, 'shaders.index', 'shaders.shard-7.bin') {
                Assert-Equal $false (Test-Path -LiteralPath (Join-Path $shared $name))
                Assert-Equal $true (Test-Path -LiteralPath (Join-Path $legacy $name))
            }
            Assert-Equal 'legacy-shaders.lock' (Get-Content -LiteralPath (Join-Path $legacy 'shaders.lock'))
            Assert-Equal $false ((Get-Content -LiteralPath (Join-Path $shared 'shaders.lock') -ErrorAction SilentlyContinue) -eq 'legacy-shaders.lock')
        }
        Remove-Item function:Move-CacheItem
    }

    Test-Case 'cache-v06 migration stages each copy in its own destination folder, through a junction below the shared cache' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        . (Get-TestFunction $tracks 'Move-LegacyCache')
        . (Get-TestFunction $tracks 'Get-MissingCacheItems')
        . (Get-TestFunction $tracks 'Get-PackScopes')
        . (Get-TestFunction $tracks 'Test-HasPack')
        . (Get-TestFunction $tracks 'Test-CompleteGenerationDir')
        . (Get-TestFunction $tracks 'Publish-CacheItem')
        . (Get-TestFunction $tracks 'Copy-ToStaging')
        . (Get-TestFunction $tracks 'Move-CacheItem')
        . (Get-TestFunction $tracks 'Resolve-RealPath')
        $realMove = ${function:Move-CacheItem}
        $mig = Join-Path $temp 'migrate-nested-junction'
        $old = Join-Path $mig 'old'
        $new = Join-Path $mig 'shared'
        $mounted = Join-Path $mig 'mounted-shaders'
        New-Item -ItemType Directory -Force (Join-Path (Join-Path (Join-Path $old 'shaders') 'aa') 'deep'), $new, $mounted | Out-Null
        Set-Content -LiteralPath (Join-Path (Join-Path (Join-Path (Join-Path $old 'shaders') 'aa') 'deep') 'cd') -Value 'legacy-nested'
        $linkType = if ($env:OS -eq 'Windows_NT') { 'Junction' } else { 'SymbolicLink' }
        New-Item -ItemType $linkType -Path (Join-Path $new 'shaders') -Value $mounted | Out-Null
        $script:staged = @()
        function Move-CacheItem([string]$from, [string]$to) {
            if ($from -notmatch '\.staging-') { throw 'the destination is another volume mounted here' }
            $script:staged += ,@((Split-Path -Parent (Split-Path -Parent $from)), (Split-Path -Parent $to))
            & $realMove $from $to
        }

        $said = @(Move-LegacyCache $old $new $true)
        Assert-Equal $true ($said[0].Contains('copied'))
        Assert-Equal 1 $script:staged.Count
        Assert-Equal (Join-Path ([IO.Path]::GetFullPath($new)) 'shaders') $script:staged[0][0]
        Assert-Equal $script:staged[0][1] $script:staged[0][0]
        Assert-Equal 'legacy-nested' (Get-Content -LiteralPath (Join-Path (Join-Path (Join-Path $mounted 'aa') 'deep') 'cd'))
        Assert-Equal 0 @(Get-ChildItem -LiteralPath $mounted -Force -Filter '.staging-*').Count
        Assert-Equal 0 @(Get-ChildItem -LiteralPath $new -Force -Filter '.staging-*').Count
        Remove-Item function:Move-CacheItem
        [IO.Directory]::Delete((Join-Path $new 'shaders'))
    }

    Test-Case 'cache-v06 migration rolls back every legacy shard it published in a scope when one fails, so a retry publishes the whole pack' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        . (Get-TestFunction $tracks 'Move-LegacyCache')
        . (Get-TestFunction $tracks 'Get-MissingCacheItems')
        . (Get-TestFunction $tracks 'Get-PackScopes')
        . (Get-TestFunction $tracks 'Test-HasPack')
        . (Get-TestFunction $tracks 'Test-CompleteGenerationDir')
        . (Get-TestFunction $tracks 'Publish-CacheItem')
        . (Get-TestFunction $tracks 'Copy-ToStaging')
        . (Get-TestFunction $tracks 'Move-CacheItem')
        . (Get-TestFunction $tracks 'Resolve-RealPath')
        $realMove = ${function:Move-CacheItem}
        $mig = Join-Path $temp 'migrate-interrupted'
        $names = 'shaders.data', 'shaders.index', 'shaders.shard-7.bin', 'shaders.shard-8.bin'
        function New-InterruptedCase([string]$tag) {
            $old = Join-Path $mig "old-$tag"
            $legacy = Join-Path $old 'shaders'
            $shared = Join-Path (Join-Path $mig "shared-$tag") 'shaders'
            New-Item -ItemType Directory -Force $legacy, $shared | Out-Null
            foreach ($name in $names) { Set-Content -LiteralPath (Join-Path $legacy $name) -Value "legacy-$name" }
            @($old, $legacy, $shared)
        }
        function Assert-NothingPublished([string]$legacy, [string]$shared) {
            Assert-Equal '' (@(Get-ChildItem -LiteralPath $shared -Force | Where-Object { $_.Name -ne 'shaders.lock' } | ForEach-Object { $_.Name }) -join ',')
            foreach ($name in $names) { Assert-Equal "legacy-$name" (Get-Content -LiteralPath (Join-Path $legacy $name)) }
        }
        foreach ($sameDrive in $true, $false) {
            $old, $legacy, $shared = New-InterruptedCase "$sameDrive"
            $script:published = @()
            function Move-CacheItem([string]$from, [string]$to) {
                if ((Split-Path -Leaf $to) -eq 'shaders.shard-8.bin') { throw 'the launcher was closed' }
                & $realMove $from $to
                $script:published += Split-Path -Leaf $to
            }
            $said = @(Move-LegacyCache $old (Split-Path -Parent $shared) $sameDrive)
            Assert-Equal $true ($said[0].Contains('not moved'))
            Assert-Equal 'shaders.shard-7.bin' ($script:published -join ',')
            Assert-NothingPublished $legacy $shared
            Assert-Equal $false (Test-Path -LiteralPath (Join-Path $old '.velo-copied'))

            $script:published = @()
            function Move-CacheItem([string]$from, [string]$to) {
                & $realMove $from $to
                $script:published += Split-Path -Leaf $to
            }
            Assert-Equal 1 @(Move-LegacyCache $old (Split-Path -Parent $shared) $sameDrive).Count
            Assert-Equal 'shaders.shard-7.bin,shaders.shard-8.bin,shaders.data,shaders.index' ($script:published -join ',')
            foreach ($name in $names) { Assert-Equal "legacy-$name" (Get-Content -LiteralPath (Join-Path $shared $name)) }
            Assert-Equal 0 @(Get-ChildItem -LiteralPath $shared -Force -Filter '.staging-*').Count

            $old, $legacy, $shared = New-InterruptedCase "game-$sameDrive"
            function Move-CacheItem([string]$from, [string]$to) {
                if ((Split-Path -Leaf $to) -eq 'shaders.shard-8.bin') { throw 'the launcher was closed' }
                & $realMove $from $to
            }
            Assert-Equal $true (@(Move-LegacyCache $old (Split-Path -Parent $shared) $sameDrive)[0].Contains('not moved'))
            Assert-NothingPublished $legacy $shared
            Set-Content -LiteralPath (Join-Path $shared 'shaders.data') -Value 'game-pack'
            function Move-CacheItem([string]$from, [string]$to) { & $realMove $from $to }
            Assert-Equal 0 @(Move-LegacyCache $old (Split-Path -Parent $shared) $sameDrive).Count
            Assert-Equal 'game-pack' (Get-Content -LiteralPath (Join-Path $shared 'shaders.data'))
            Assert-Equal '' (@(Get-ChildItem -LiteralPath $shared -Force | Where-Object { $_.Name -notin 'shaders.lock', 'shaders.data' } | ForEach-Object { $_.Name }) -join ',')
            foreach ($name in $names) { Assert-Equal "legacy-$name" (Get-Content -LiteralPath (Join-Path $legacy $name)) }
        }
        Remove-Item function:Move-CacheItem
    }

    Test-Case 'cache-v06 never reads or moves a v0.5 cache-w5-experimental, and a launch whose pack migration rolled back stays on this install''s cache-v06' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        foreach ($name in 'Select-RunCache', 'Test-LegacyPackLeft', 'Move-LegacyCache', 'Get-MissingCacheItems', 'Test-HasPack', 'Get-PackScopes',
            'Test-CompleteGenerationDir', 'Publish-CacheItem', 'Copy-ToStaging', 'Move-CacheItem', 'Resolve-RealPath', 'Get-SharedCache') {
            . (Get-TestFunction $tracks $name)
        }
        $realMove = ${function:Move-CacheItem}
        $realMigrate = ${function:Move-LegacyCache}
        $root = Join-Path $temp 'cache-v06-select'
        $names = 'shaders.data', 'shaders.index', 'shaders.shard-7.bin', 'shaders.shard-8.bin'
        function New-Install([string]$tag, [bool]$withOwn) {
            $install = Join-Path $root "install-$tag"
            $w5 = Join-Path $install 'cache-w5-experimental'
            New-Item -ItemType Directory -Force (Join-Path (Join-Path $w5 'shaders') 'ab') | Out-Null
            Set-Content -LiteralPath (Join-Path (Join-Path (Join-Path $w5 'shaders') 'ab') 'cd') -Value 'VSH2 loose record'
            Set-Content -LiteralPath (Join-Path (Join-Path $w5 'shaders') 'shaders.data') -Value 'VSH2 pack'
            if ($withOwn) {
                $ownShaders = Join-Path (Join-Path $install 'cache-v06') 'shaders'
                New-Item -ItemType Directory -Force $ownShaders | Out-Null
                foreach ($name in $names) { Set-Content -LiteralPath (Join-Path $ownShaders $name) -Value "v06-$name" }
            }
            $install
        }
        function Get-Tree([string]$at) {
            @(Get-ChildItem -LiteralPath $at -Recurse -Force -File | Sort-Object FullName | ForEach-Object {
                $_.FullName.Substring($at.Length) + '=' + (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash
            }) -join ';'
        }
        foreach ($case in @(@($true, $true), @($false, $true), @($true, $false), @($false, $false))) {
            $sameDrive, $sharedHasScope = $case
            $tag = "$sameDrive-$sharedHasScope"
            $install = New-Install "rollback-$tag" $true
            $own = Join-Path $install 'cache-v06'
            $w5 = Join-Path $install 'cache-w5-experimental'
            $w5Before = Get-Tree $w5
            $local = Join-Path $root "local-$tag"
            $shared, $sharedWhy = Get-SharedCache $install '' $local
            Assert-Equal (Join-Path (Join-Path $local 'velo-epoch3-frontier') 'cache-v06') $shared
            if ($sharedHasScope) { New-Item -ItemType Directory -Force (Join-Path $shared 'shaders') | Out-Null }
            function Move-CacheItem([string]$from, [string]$to) {
                if ((Split-Path -Leaf $to) -in 'shaders.shard-8.bin', 'shaders') { throw 'the launcher was closed' }
                & $realMove $from $to
            }
            function Move-LegacyCache([string]$from, [string]$to, [hashtable]$outcome = @{}) { & $realMigrate $from $to $sameDrive $outcome }
            $dir, $why = Select-RunCache $own $shared $sharedWhy
            Assert-Equal $own $dir
            Assert-Equal $true ($why.Contains('cache-v06'))
            Assert-Equal $false (Test-HasPack (Join-Path $shared 'shaders'))
            foreach ($name in $names) { Assert-Equal "v06-$name" (Get-Content -LiteralPath (Join-Path (Join-Path $own 'shaders') $name)) }

            function Move-CacheItem([string]$from, [string]$to) { & $realMove $from $to }
            $dir, $why = Select-RunCache $own $shared $sharedWhy
            Assert-Equal $shared $dir
            Assert-Equal $sharedWhy $why
            foreach ($name in $names) { Assert-Equal "v06-$name" (Get-Content -LiteralPath (Join-Path (Join-Path $shared 'shaders') $name)) }
            Assert-Equal $false (Test-LegacyPackLeft $own $shared)
            $dir, $why = Select-RunCache $own $shared $sharedWhy
            Assert-Equal $shared $dir
            Assert-Equal $w5Before (Get-Tree $w5)
            Assert-Equal 0 @(Get-ChildItem -LiteralPath $shared -Recurse -Force | Where-Object { $_.Name -in 'ab', 'cd' -or $_.Name -like '*VSH2*' }).Count
        }

        $install = New-Install 'upgrade-from-v05' $false
        $w5 = Join-Path $install 'cache-w5-experimental'
        $w5Before = Get-Tree $w5
        $shared, $sharedWhy = Get-SharedCache $install '' (Join-Path $root 'local-upgrade')
        function Move-LegacyCache([string]$from, [string]$to, [hashtable]$outcome = @{}) { & $realMigrate $from $to $true $outcome }
        $dir, $why = Select-RunCache (Join-Path $install 'cache-v06') $shared $sharedWhy
        Assert-Equal $shared $dir
        Assert-Equal 0 @(Get-ChildItem -LiteralPath $shared -Recurse -Force).Count
        Assert-Equal $w5Before (Get-Tree $w5)
        Assert-Equal $false (Test-Path -LiteralPath (Join-Path $install 'cache-v06'))

        $install = New-Install 'no-local' $true
        $own = Join-Path $install 'cache-v06'
        $ownBefore = Get-Tree $own
        $shared, $sharedWhy = Get-SharedCache $install '' ''
        Assert-Equal $own $shared
        $dir, $why = Select-RunCache $own $shared $sharedWhy
        Assert-Equal $own $dir
        Assert-Equal $sharedWhy $why
        Assert-Equal $ownBefore (Get-Tree $own)

        $install = New-Install 'game-holds-shared' $true
        $own = Join-Path $install 'cache-v06'
        $shared, $sharedWhy = Get-SharedCache $install '' (Join-Path $root 'local-busy')
        $sharedShaders = Join-Path $shared 'shaders'
        New-Item -ItemType Directory -Force $sharedShaders | Out-Null
        $held = [IO.FileStream]::new((Join-Path $sharedShaders 'shaders.lock'), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]'ReadWrite, Delete')
        try { $dir, $why = Select-RunCache $own $shared $sharedWhy } finally { $held.Dispose() }
        Assert-Equal $own $dir
        Assert-Equal $false (Test-HasPack $sharedShaders)
        Remove-Item function:Move-CacheItem, function:Move-LegacyCache
    }

    Test-Case 'cache-v06 migration holds each destination pack lock while it publishes, and moves nothing while a running game holds one' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        . (Get-TestFunction $tracks 'Move-LegacyCache')
        . (Get-TestFunction $tracks 'Get-MissingCacheItems')
        . (Get-TestFunction $tracks 'Get-PackScopes')
        . (Get-TestFunction $tracks 'Test-HasPack')
        . (Get-TestFunction $tracks 'Test-CompleteGenerationDir')
        . (Get-TestFunction $tracks 'Publish-CacheItem')
        . (Get-TestFunction $tracks 'Copy-ToStaging')
        . (Get-TestFunction $tracks 'Move-CacheItem')
        . (Get-TestFunction $tracks 'Resolve-RealPath')
        $realMove = ${function:Move-CacheItem}
        $mig = Join-Path $temp 'migrate-pack-lock'
        $generation = 'shaders-generation-0000000000000001'
        $names = 'shaders.data', 'shaders.index', 'shaders.shard-7.bin'
        $gameShare = [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete
        foreach ($sameDrive in $true, $false) {
            $old = Join-Path $mig "old-$sameDrive"
            $legacy = Join-Path $old 'shaders'
            $shared = Join-Path (Join-Path $mig "shared-$sameDrive") 'shaders'
            New-Item -ItemType Directory -Force (Join-Path $legacy $generation), (Join-Path $legacy 'aa'), $shared | Out-Null
            foreach ($name in $names) { Set-Content -LiteralPath (Join-Path $legacy $name) -Value "legacy-$name" }
            Set-Content -LiteralPath (Join-Path (Join-Path $legacy $generation) 'shaders.data') -Value 'legacy-generation'
            Set-Content -LiteralPath (Join-Path (Join-Path $legacy 'aa') 'bb') -Value 'legacy-loose'
            $script:packLock = Join-Path $shared 'shaders.lock'

            $game = [IO.File]::Open($script:packLock, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, $gameShare)
            try { $said = @(Move-LegacyCache $old (Split-Path -Parent $shared) $sameDrive) } finally { $game.Dispose() }
            Assert-Equal 1 $said.Count
            Assert-Equal $true ($said[0].Contains('running game'))
            Assert-Equal 'shaders.lock' ((@(Get-ChildItem -LiteralPath $shared -Force | ForEach-Object { $_.Name }) | Sort-Object) -join ',')
            Assert-Equal 'legacy-loose' (Get-Content -LiteralPath (Join-Path (Join-Path $legacy 'aa') 'bb'))
            Assert-Equal $false (Test-Path -LiteralPath (Join-Path $old '.velo-copied'))
            foreach ($name in @($names) + $generation) { Assert-Equal $true (Test-Path -LiteralPath (Join-Path $legacy $name)) }

            $script:gameOpens = @()
            function Move-CacheItem([string]$from, [string]$to) {
                try {
                    [IO.File]::Open($script:packLock, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, $gameShare).Dispose()
                    $script:gameOpens += 'opened'
                } catch {
                    $script:gameOpens += 'refused'
                }
                & $realMove $from $to
            }
            $said = @(Move-LegacyCache $old (Split-Path -Parent $shared) $sameDrive)
            Assert-Equal 1 $said.Count
            Assert-Equal $true ($said[0].Contains($(if ($sameDrive) { 'moved' } else { 'copied' })))
            Assert-Equal 'refused,refused,refused,refused,refused' ($script:gameOpens -join ',')
            Assert-Equal 'legacy-loose' (Get-Content -LiteralPath (Join-Path (Join-Path $shared 'aa') 'bb'))
            foreach ($name in $names) { Assert-Equal "legacy-$name" (Get-Content -LiteralPath (Join-Path $shared $name)) }
            Assert-Equal 'legacy-generation' (Get-Content -LiteralPath (Join-Path (Join-Path $shared $generation) 'shaders.data'))
            Assert-Equal (-not $sameDrive) (Test-Path -LiteralPath (Join-Path $old '.velo-copied'))
            [IO.File]::Open($script:packLock, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, $gameShare).Dispose()
            Assert-Equal 0 @(Move-LegacyCache $old (Split-Path -Parent $shared) $sameDrive).Count
        }
        Remove-Item function:Move-CacheItem
    }

    Test-Case 'cache-v06 migration moves nothing while a running game holds the legacy pack, with or without a shared pack folder' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        foreach ($name in 'Select-RunCache', 'Test-LegacyPackLeft', 'Move-LegacyCache', 'Get-MissingCacheItems', 'Test-HasPack', 'Get-PackScopes',
            'Test-CompleteGenerationDir', 'Publish-CacheItem', 'Copy-ToStaging', 'Move-CacheItem', 'Resolve-RealPath') {
            . (Get-TestFunction $tracks $name)
        }
        $mig = Join-Path $temp 'migrate-source-lock'
        $generation = 'shaders-generation-0000000000000001'
        $names = 'shaders.data', 'shaders.index', 'shaders.shard-7.bin'
        $gameShare = [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete
        foreach ($case in @(@($true, $true), @($true, $false), @($false, $true), @($false, $false))) {
            $sameDrive, $sharedHasScope = $case
            $old = Join-Path $mig "old-$sameDrive-$sharedHasScope"
            $legacy = Join-Path $old 'shaders'
            $new = Join-Path $mig "shared-$sameDrive-$sharedHasScope"
            New-Item -ItemType Directory -Force (Join-Path $legacy $generation), (Join-Path $legacy 'aa'), (Join-Path $old 'pipelines') | Out-Null
            foreach ($name in $names) { Set-Content -LiteralPath (Join-Path $legacy $name) -Value "legacy-$name" }
            Set-Content -LiteralPath (Join-Path (Join-Path $legacy $generation) 'shaders.data') -Value 'legacy-generation'
            Set-Content -LiteralPath (Join-Path (Join-Path $legacy 'aa') 'bb') -Value 'legacy-loose'
            Set-Content -LiteralPath (Join-Path (Join-Path $old 'pipelines') 'list.txt') -Value 'legacy-list'
            if ($sharedHasScope) { New-Item -ItemType Directory -Force (Join-Path $new 'shaders') | Out-Null }

            $outcome = @{}
            $game = [IO.File]::Open((Join-Path $legacy 'shaders.lock'), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, $gameShare)
            try { $said = @(Move-LegacyCache $old $new $sameDrive $outcome) } finally { $game.Dispose() }
            Assert-Equal 1 $said.Count
            Assert-Equal $true ($said[0].Contains('running game'))
            Assert-Equal $true $outcome.Refused
            Assert-Equal '' (@(Get-ChildItem -LiteralPath $new -Recurse -Force -ErrorAction SilentlyContinue | ForEach-Object { $_.Name } | Where-Object { $_ -ne 'shaders' }) -join ',')
            Assert-Equal $false (Test-Path -LiteralPath (Join-Path $old '.velo-copied'))
            foreach ($name in $names) { Assert-Equal "legacy-$name" (Get-Content -LiteralPath (Join-Path $legacy $name)) }
            Assert-Equal 'legacy-generation' (Get-Content -LiteralPath (Join-Path (Join-Path $legacy $generation) 'shaders.data'))
            Assert-Equal 'legacy-loose' (Get-Content -LiteralPath (Join-Path (Join-Path $legacy 'aa') 'bb'))
            Assert-Equal 'legacy-list' (Get-Content -LiteralPath (Join-Path (Join-Path $old 'pipelines') 'list.txt'))

            $outcome = @{}
            $said = @(Move-LegacyCache $old $new $sameDrive $outcome)
            Assert-Equal 1 $said.Count
            Assert-Equal $true ($said[0].Contains($(if ($sameDrive) { 'moved' } else { 'copied' })))
            Assert-Equal $null $outcome.Refused
            Assert-Equal $null $outcome.Failed
            foreach ($name in $names) { Assert-Equal "legacy-$name" (Get-Content -LiteralPath (Join-Path (Join-Path $new 'shaders') $name)) }
            Assert-Equal 'legacy-generation' (Get-Content -LiteralPath (Join-Path (Join-Path (Join-Path $new 'shaders') $generation) 'shaders.data'))
            Assert-Equal 'legacy-loose' (Get-Content -LiteralPath (Join-Path (Join-Path (Join-Path $new 'shaders') 'aa') 'bb'))
            Assert-Equal 'legacy-list' (Get-Content -LiteralPath (Join-Path (Join-Path $new 'pipelines') 'list.txt'))
        }
    }

    Test-Case 'cache-v06 migration moves nothing when a legacy pack appears after the launcher took its pack locks' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        foreach ($name in 'Select-RunCache', 'Test-LegacyPackLeft', 'Move-LegacyCache', 'Get-MissingCacheItems', 'Test-HasPack', 'Get-PackScopes',
            'Test-CompleteGenerationDir', 'Publish-CacheItem', 'Copy-ToStaging', 'Move-CacheItem', 'Resolve-RealPath') {
            . (Get-TestFunction $tracks $name)
        }
        $realScopes = ${function:Get-PackScopes}
        $realMigrate = ${function:Move-LegacyCache}
        $root = Join-Path $temp 'cache-v06-late-legacy-pack'
        $names = 'shaders.data', 'shaders.index'
        foreach ($sameDrive in $true, $false) {
            $own = Join-Path (Join-Path $root "install-$sameDrive") 'cache-v06'
            $legacy = Join-Path $own 'shaders'
            $shared = Join-Path $root "shared-$sameDrive"
            New-Item -ItemType Directory -Force (Join-Path $legacy 'aa'), (Join-Path $own 'pipelines') | Out-Null
            Set-Content -LiteralPath (Join-Path (Join-Path $legacy 'aa') 'bb') -Value 'legacy-loose'
            Set-Content -LiteralPath (Join-Path (Join-Path $own 'pipelines') 'list.txt') -Value 'legacy-list'
            $script:gameStarts = $true
            function Get-PackScopes([string]$dir, [bool]$withLocks = $false) {
                $starts = $script:gameStarts
                $script:gameStarts = $false
                & $realScopes $dir $withLocks
                if ($starts) { foreach ($name in $names) { Set-Content -LiteralPath (Join-Path $legacy $name) -Value "game-$name" } }
            }
            function Move-LegacyCache([string]$from, [string]$to, [hashtable]$outcome = @{}) { & $realMigrate $from $to $sameDrive $outcome }
            $outcome = @{}
            $said = @(Move-LegacyCache $own $shared $outcome)
            Assert-Equal 1 $said.Count
            Assert-Equal $true ($said[0].Contains('a game started a pack'))
            Assert-Equal $true $outcome.Refused
            Assert-Equal '' (@(Get-ChildItem -LiteralPath $shared -Recurse -Force | ForEach-Object { $_.Name }) -join ',')
            foreach ($name in $names) { Assert-Equal "game-$name" (Get-Content -LiteralPath (Join-Path $legacy $name)) }
            Assert-Equal 'legacy-loose' (Get-Content -LiteralPath (Join-Path (Join-Path $legacy 'aa') 'bb'))
            Assert-Equal 'legacy-list' (Get-Content -LiteralPath (Join-Path (Join-Path $own 'pipelines') 'list.txt'))
            Assert-Equal $false (Test-Path -LiteralPath (Join-Path $own '.velo-copied'))

            $script:gameStarts = $true
            Remove-Item -LiteralPath (Join-Path $legacy 'shaders.data'), (Join-Path $legacy 'shaders.index')
            $dir, $why = Select-RunCache $own $shared 'shared'
            Assert-Equal $own $dir
            Assert-Equal '' (@(Get-ChildItem -LiteralPath $shared -Recurse -Force | ForEach-Object { $_.Name }) -join ',')

            . (Get-TestFunction $tracks 'Get-PackScopes')
            $dir, $why = Select-RunCache $own $shared 'shared'
            Assert-Equal $shared $dir
            foreach ($name in $names) { Assert-Equal "game-$name" (Get-Content -LiteralPath (Join-Path (Join-Path $shared 'shaders') $name)) }
            Assert-Equal 'legacy-list' (Get-Content -LiteralPath (Join-Path (Join-Path $shared 'pipelines') 'list.txt'))
        }
        Remove-Item function:Move-LegacyCache

        $own = Join-Path (Join-Path $root 'install-private') 'cache-v06'
        $shared = Join-Path $root 'shared-private'
        $worker = Join-Path (Join-Path (Join-Path $own 'pipelines') '.precompile-7-1-w0') 'shaders'
        New-Item -ItemType Directory -Force (Join-Path $own 'shaders'), $worker, (Join-Path $shared 'pipelines') | Out-Null
        foreach ($name in $names + 'shaders.shard-3.bin') { Set-Content -LiteralPath (Join-Path $worker $name) -Value "worker-$name" }
        foreach ($name in $names) { Set-Content -LiteralPath (Join-Path (Join-Path $own 'shaders') $name) -Value "legacy-$name" }
        Set-Content -LiteralPath (Join-Path (Join-Path $own 'shaders') '.creating-shaders.shard-9.tmp') -Value 'creating'
        $outcome = @{}
        $said = @(& $realMigrate $own $shared $true $outcome)
        Assert-Equal 1 $said.Count
        Assert-Equal $true ($said[0].Contains('moved'))
        Assert-Equal $null $outcome.Refused
        foreach ($name in $names) { Assert-Equal "legacy-$name" (Get-Content -LiteralPath (Join-Path (Join-Path $shared 'shaders') $name)) }
        Assert-Equal 'worker-shaders.data' (Get-Content -LiteralPath (Join-Path (Join-Path (Join-Path (Join-Path $shared 'pipelines') '.precompile-7-1-w0') 'shaders') 'shaders.data'))
    }

    Test-Case 'cache-v06 migration replaces a destination generation folder left mid-compaction instead of merging into it' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        foreach ($name in 'Select-RunCache', 'Test-LegacyPackLeft', 'Move-LegacyCache', 'Get-MissingCacheItems', 'Test-HasPack', 'Get-PackScopes',
            'Test-CompleteGenerationDir', 'Publish-CacheItem', 'Copy-ToStaging', 'Move-CacheItem', 'Resolve-RealPath') {
            . (Get-TestFunction $tracks $name)
        }
        $mig = Join-Path $temp 'migrate-incomplete-destination'
        $generation = 'shaders-generation-0000000000000001'
        foreach ($sameDrive in $true, $false) {
            $old = Join-Path $mig "old-$sameDrive"
            $legacy = Join-Path $old 'shaders'
            $shared = Join-Path (Join-Path $mig "shared-$sameDrive") 'shaders'
            New-Item -ItemType Directory -Force (Join-Path $legacy $generation), (Join-Path $shared $generation) | Out-Null
            foreach ($name in 'shaders.data', 'shaders.index') { Set-Content -LiteralPath (Join-Path $legacy $name) -Value "legacy-$name" }
            foreach ($name in 'shaders.data', 'shaders.index') { Set-Content -LiteralPath (Join-Path (Join-Path $legacy $generation) $name) -Value "legacy-generation-$name" }
            Set-Content -LiteralPath (Join-Path (Join-Path $shared $generation) 'shaders.data') -Value 'half-written'
            Set-Content -LiteralPath (Join-Path (Join-Path $shared $generation) '.compact.incomplete') -Value ''
            Assert-Equal $false (Test-HasPack $shared)

            $said = @(Move-LegacyCache $old (Split-Path -Parent $shared) $sameDrive)
            Assert-Equal 1 $said.Count
            Assert-Equal $true ($said[0].Contains($(if ($sameDrive) { 'moved' } else { 'copied' })))
            Assert-Equal $false (Test-Path -LiteralPath (Join-Path (Join-Path $shared $generation) '.compact.incomplete'))
            Assert-Equal 'shaders.data,shaders.index' ((@(Get-ChildItem -LiteralPath (Join-Path $shared $generation) -Force | ForEach-Object { $_.Name }) | Sort-Object) -join ',')
            foreach ($name in 'shaders.data', 'shaders.index') {
                Assert-Equal "legacy-generation-$name" (Get-Content -LiteralPath (Join-Path (Join-Path $shared $generation) $name))
                Assert-Equal "legacy-$name" (Get-Content -LiteralPath (Join-Path $shared $name))
            }
            Assert-Equal $true (Test-HasPack $shared)
            Assert-Equal 0 @(Get-ChildItem -LiteralPath $shared -Force -Filter '.staging-*').Count
            Assert-Equal 0 @(Move-LegacyCache $old (Split-Path -Parent $shared) $sameDrive).Count
        }
    }

    Test-Case 'cache-v06 migration moves nothing when a legacy pack appears after the scan beside a shared pack that already exists' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        foreach ($name in 'Select-RunCache', 'Test-LegacyPackLeft', 'Move-LegacyCache', 'Get-MissingCacheItems', 'Test-HasPack', 'Get-PackScopes',
            'Test-CompleteGenerationDir', 'Publish-CacheItem', 'Copy-ToStaging', 'Move-CacheItem', 'Resolve-RealPath') {
            . (Get-TestFunction $tracks $name)
        }
        $realScopes = ${function:Get-PackScopes}
        $realMigrate = ${function:Move-LegacyCache}
        $root = Join-Path $temp 'cache-v06-late-legacy-pack-shared-packed'
        $names = 'shaders.data', 'shaders.index'
        foreach ($sameDrive in $true, $false) {
            $own = Join-Path (Join-Path $root "install-$sameDrive") 'cache-v06'
            $legacy = Join-Path $own 'shaders'
            $shared = Join-Path $root "shared-$sameDrive"
            New-Item -ItemType Directory -Force $legacy, (Join-Path $own 'pipelines'), (Join-Path $shared 'shaders') | Out-Null
            Set-Content -LiteralPath (Join-Path (Join-Path $own 'pipelines') 'list.txt') -Value 'legacy-list'
            foreach ($name in $names) { Set-Content -LiteralPath (Join-Path (Join-Path $shared 'shaders') $name) -Value "shared-$name" }
            $script:gameStarts = $true
            function Get-PackScopes([string]$dir, [bool]$withLocks = $false) {
                $starts = $script:gameStarts
                $script:gameStarts = $false
                & $realScopes $dir $withLocks
                if ($starts) { foreach ($name in $names) { Set-Content -LiteralPath (Join-Path $legacy $name) -Value "game-$name" } }
            }
            function Move-LegacyCache([string]$from, [string]$to, [hashtable]$outcome = @{}) { & $realMigrate $from $to $sameDrive $outcome }
            $outcome = @{}
            $said = @(Move-LegacyCache $own $shared $outcome)
            Assert-Equal 1 $said.Count
            Assert-Equal $true ($said[0].Contains('a game started a pack'))
            Assert-Equal $true $outcome.Refused
            Assert-Equal 'shaders,shaders.data,shaders.index' ((@(Get-ChildItem -LiteralPath $shared -Recurse -Force | ForEach-Object { $_.Name }) | Sort-Object) -join ',')
            foreach ($name in $names) {
                Assert-Equal "game-$name" (Get-Content -LiteralPath (Join-Path $legacy $name))
                Assert-Equal "shared-$name" (Get-Content -LiteralPath (Join-Path (Join-Path $shared 'shaders') $name))
            }
            Assert-Equal 'legacy-list' (Get-Content -LiteralPath (Join-Path (Join-Path $own 'pipelines') 'list.txt'))
            Assert-Equal $false (Test-Path -LiteralPath (Join-Path $own '.velo-copied'))

            $script:gameStarts = $true
            Remove-Item -LiteralPath (Join-Path $legacy 'shaders.data'), (Join-Path $legacy 'shaders.index')
            $dir, $why = Select-RunCache $own $shared 'shared'
            Assert-Equal $own $dir
            Assert-Equal 'legacy-list' (Get-Content -LiteralPath (Join-Path (Join-Path $own 'pipelines') 'list.txt'))
            Assert-Equal $false (Test-Path -LiteralPath (Join-Path $shared 'pipelines'))
        }
        Remove-Item function:Move-LegacyCache
        . (Get-TestFunction $tracks 'Get-PackScopes')
    }

    Test-Case 'a generation folder without a data file never counts as a complete pack, and a cleanup that cannot finish keeps its incomplete marker' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        foreach ($name in 'Select-RunCache', 'Test-LegacyPackLeft', 'Move-LegacyCache', 'Get-MissingCacheItems', 'Test-HasPack', 'Get-PackScopes',
            'Test-CompleteGenerationDir', 'Publish-CacheItem', 'Copy-ToStaging', 'Move-CacheItem', 'Resolve-RealPath') {
            . (Get-TestFunction $tracks $name)
        }
        $mig = Join-Path $temp 'migrate-empty-generation'
        $generation = 'shaders-generation-0000000000000001'
        foreach ($sameDrive in $true, $false) {
            $old = Join-Path $mig "old-$sameDrive"
            $legacy = Join-Path $old 'shaders'
            $shared = Join-Path (Join-Path $mig "shared-$sameDrive") 'shaders'
            New-Item -ItemType Directory -Force (Join-Path $legacy $generation), (Join-Path $shared $generation) | Out-Null
            foreach ($name in 'shaders.data', 'shaders.index') {
                Set-Content -LiteralPath (Join-Path $legacy $name) -Value "legacy-$name"
                Set-Content -LiteralPath (Join-Path (Join-Path $legacy $generation) $name) -Value "legacy-generation-$name"
            }
            Assert-Equal $true (Test-CompleteGenerationDir (Join-Path $legacy $generation))
            Assert-Equal $false (Test-CompleteGenerationDir (Join-Path $shared $generation))
            Assert-Equal $false (Test-HasPack $shared)

            $said = @(Move-LegacyCache $old (Split-Path -Parent $shared) $sameDrive)
            Assert-Equal 1 $said.Count
            Assert-Equal $true ($said[0].Contains($(if ($sameDrive) { 'moved' } else { 'copied' })))
            foreach ($name in 'shaders.data', 'shaders.index') {
                Assert-Equal "legacy-generation-$name" (Get-Content -LiteralPath (Join-Path (Join-Path $shared $generation) $name))
                Assert-Equal "legacy-$name" (Get-Content -LiteralPath (Join-Path $shared $name))
            }
            Assert-Equal $true (Test-HasPack $shared)
            Assert-Equal 0 @(Get-ChildItem -LiteralPath $shared -Force -Filter '.removing-*').Count
            Assert-Equal 0 @(Get-ChildItem -LiteralPath $shared -Force -Filter '.staging-*').Count

            $old = Join-Path $mig "held-old-$sameDrive"
            $legacy = Join-Path $old 'shaders'
            $shared = Join-Path (Join-Path $mig "held-shared-$sameDrive") 'shaders'
            $half = Join-Path $shared $generation
            New-Item -ItemType Directory -Force (Join-Path $legacy $generation), $half | Out-Null
            foreach ($name in 'shaders.data', 'shaders.index') {
                Set-Content -LiteralPath (Join-Path $legacy $name) -Value "legacy-$name"
                Set-Content -LiteralPath (Join-Path (Join-Path $legacy $generation) $name) -Value "legacy-generation-$name"
            }
            Set-Content -LiteralPath (Join-Path $half 'shaders.data') -Value 'half-written'
            Set-Content -LiteralPath (Join-Path $half '.compact.incomplete') -Value ''
            $outcome = @{}
            $holder = [IO.File]::Open((Join-Path $half 'shaders.data'), [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
            $realMove = ${function:Move-CacheItem}
            if ($env:OS -ne 'Windows_NT') {
                # Unix can rename an open file's parent. Inject the Windows sharing refusal here.
                function Move-CacheItem([string]$from, [string]$to) {
                    if ($from -eq $half -and (Split-Path -Leaf $to) -like '.removing-*') { throw 'sharing violation' }
                    & $realMove $from $to
                }
            }
            try {
                $said = @(Move-LegacyCache $old (Split-Path -Parent $shared) $sameDrive $outcome)
            } finally {
                $holder.Dispose()
                Set-Item -LiteralPath function:Move-CacheItem -Value $realMove
            }
            Assert-Equal 1 $said.Count
            Assert-Equal $true ($said[0].Contains('not moved'))
            Assert-Equal $true $outcome.Failed
            Assert-Equal '.compact.incomplete,shaders.data' ((@(Get-ChildItem -LiteralPath $half -Force | ForEach-Object { $_.Name }) | Sort-Object) -join ',')
            Assert-Equal $false (Test-CompleteGenerationDir $half)
            Assert-Equal $false (Test-HasPack $shared)
            foreach ($name in 'shaders.data', 'shaders.index') { Assert-Equal "legacy-generation-$name" (Get-Content -LiteralPath (Join-Path (Join-Path $legacy $generation) $name)) }

            $said = @(Move-LegacyCache $old (Split-Path -Parent $shared) $sameDrive)
            Assert-Equal 1 $said.Count
            Assert-Equal $true ($said[0].Contains($(if ($sameDrive) { 'moved' } else { 'copied' })))
            Assert-Equal 'shaders.data,shaders.index' ((@(Get-ChildItem -LiteralPath $half -Force | ForEach-Object { $_.Name }) | Sort-Object) -join ',')
            Assert-Equal $true (Test-HasPack $shared)
        }
    }

    Test-Case 'a launch stays on this install''s cache-v06 when its pack was refused, another launcher was migrating, or it rolled back, even beside a shared pack' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        foreach ($name in 'Select-RunCache', 'Test-LegacyPackLeft', 'Move-LegacyCache', 'Get-MissingCacheItems', 'Test-HasPack', 'Get-PackScopes',
            'Test-CompleteGenerationDir', 'Publish-CacheItem', 'Copy-ToStaging', 'Move-CacheItem', 'Resolve-RealPath') {
            . (Get-TestFunction $tracks $name)
        }
        $realMove = ${function:Move-CacheItem}
        $realMigrate = ${function:Move-LegacyCache}
        $root = Join-Path $temp 'cache-v06-stopped'
        $names = 'shaders.data', 'shaders.index', 'shaders.shard-7.bin'
        $gameShare = [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete
        function New-Case([string]$tag) {
            $own = Join-Path (Join-Path $root "install-$tag") 'cache-v06'
            $shared = Join-Path $root "shared-$tag"
            New-Item -ItemType Directory -Force (Join-Path $own 'shaders'), (Join-Path $own 'pipelines'), (Join-Path $shared 'shaders') | Out-Null
            foreach ($name in $names) { Set-Content -LiteralPath (Join-Path (Join-Path $own 'shaders') $name) -Value "own-$name" }
            Set-Content -LiteralPath (Join-Path (Join-Path $own 'pipelines') 'list.txt') -Value 'own-list'
            Set-Content -LiteralPath (Join-Path (Join-Path $shared 'shaders') 'shaders.data') -Value 'shared-pack'
            @($own, $shared)
        }
        function Assert-OwnKept([string]$own, [string]$shared) {
            foreach ($name in $names) { Assert-Equal "own-$name" (Get-Content -LiteralPath (Join-Path (Join-Path $own 'shaders') $name)) }
            Assert-Equal 'own-list' (Get-Content -LiteralPath (Join-Path (Join-Path $own 'pipelines') 'list.txt'))
            Assert-Equal 'shared-pack' (Get-Content -LiteralPath (Join-Path (Join-Path $shared 'shaders') 'shaders.data'))
            Assert-Equal $false (Test-Path -LiteralPath (Join-Path $shared 'pipelines'))
        }
        foreach ($sameDrive in $true, $false) {
            function Move-LegacyCache([string]$from, [string]$to, [hashtable]$outcome = @{}) { & $realMigrate $from $to $sameDrive $outcome }

            $own, $shared = New-Case "refused-$sameDrive"
            $game = [IO.File]::Open((Join-Path (Join-Path $shared 'shaders') 'shaders.lock'), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, $gameShare)
            try { $dir, $why = Select-RunCache $own $shared 'shared' } finally { $game.Dispose() }
            Assert-Equal $own $dir
            Assert-Equal $true ($why.Contains('cache-v06'))
            Assert-OwnKept $own $shared

            $own, $shared = New-Case "migrating-$sameDrive"
            $other = [IO.FileStream]::new((Join-Path $shared '.velo-migrate.lock'), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None, 1, [IO.FileOptions]::DeleteOnClose)
            try {
                $outcome = @{}
                $said = @(Move-LegacyCache $own $shared $outcome)
                $dir, $why = Select-RunCache $own $shared 'shared'
            } finally { $other.Dispose() }
            Assert-Equal 1 $said.Count
            Assert-Equal $true ($said[0].Contains('another launcher'))
            Assert-Equal $true $outcome.Refused
            Assert-Equal $own $dir
            Assert-OwnKept $own $shared

            $own, $shared = New-Case "rolled-back-$sameDrive"
            function Move-CacheItem([string]$from, [string]$to) {
                if ((Split-Path -Leaf $to) -eq 'pipelines') { throw 'the launcher was closed' }
                & $realMove $from $to
            }
            $dir, $why = Select-RunCache $own $shared 'shared'
            Assert-Equal $own $dir
            Assert-OwnKept $own $shared
            function Move-CacheItem([string]$from, [string]$to) { & $realMove $from $to }

            $own, $shared = New-Case "free-$sameDrive"
            $dir, $why = Select-RunCache $own $shared 'shared'
            Assert-Equal $shared $dir
            Assert-Equal 'shared' $why
            Assert-Equal 'own-list' (Get-Content -LiteralPath (Join-Path (Join-Path $shared 'pipelines') 'list.txt'))
            Assert-Equal 'shared-pack' (Get-Content -LiteralPath (Join-Path (Join-Path $shared 'shaders') 'shaders.data'))
        }
        Remove-Item function:Move-CacheItem, function:Move-LegacyCache
    }

    Test-Case 'cache-v06 migration rolls back a folder it published along with the pack shards when a shard fails, and the launch stays on this install''s cache-v06' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        foreach ($name in 'Select-RunCache', 'Test-LegacyPackLeft', 'Move-LegacyCache', 'Get-MissingCacheItems', 'Test-HasPack', 'Get-PackScopes',
            'Test-CompleteGenerationDir', 'Publish-CacheItem', 'Copy-ToStaging', 'Move-CacheItem', 'Resolve-RealPath') {
            . (Get-TestFunction $tracks $name)
        }
        $realMove = ${function:Move-CacheItem}
        $realMigrate = ${function:Move-LegacyCache}
        $root = Join-Path $temp 'cache-v06-unified-rollback'
        $names = 'shaders.data', 'shaders.index', 'shaders.shard-7.bin', 'shaders.shard-8.bin'
        foreach ($sameDrive in $true, $false) {
            $own = Join-Path (Join-Path $root "install-$sameDrive") 'cache-v06'
            $shared = Join-Path $root "shared-$sameDrive"
            New-Item -ItemType Directory -Force (Join-Path $own 'shaders'), (Join-Path $own 'pipelines') | Out-Null
            foreach ($name in $names) { Set-Content -LiteralPath (Join-Path (Join-Path $own 'shaders') $name) -Value "own-$name" }
            Set-Content -LiteralPath (Join-Path (Join-Path $own 'pipelines') 'list.txt') -Value 'own-list'
            function Move-LegacyCache([string]$from, [string]$to, [hashtable]$outcome = @{}) { & $realMigrate $from $to $sameDrive $outcome }
            $script:published = @()
            function Move-CacheItem([string]$from, [string]$to) {
                if ((Split-Path -Leaf $to) -eq 'shaders.shard-8.bin') { throw 'the launcher was closed' }
                & $realMove $from $to
                $script:published += Split-Path -Leaf $to
            }
            $dir, $why = Select-RunCache $own $shared 'shared'
            Assert-Equal 'pipelines,shaders.shard-7.bin' ($script:published -join ',')
            Assert-Equal $own $dir
            foreach ($name in $names) { Assert-Equal "own-$name" (Get-Content -LiteralPath (Join-Path (Join-Path $own 'shaders') $name)) }
            Assert-Equal 'own-list' (Get-Content -LiteralPath (Join-Path (Join-Path $own 'pipelines') 'list.txt'))
            Assert-Equal $false (Test-Path -LiteralPath (Join-Path $shared 'pipelines'))
            Assert-Equal $false (Test-HasPack (Join-Path $shared 'shaders'))
            Assert-Equal '' (@(Get-ChildItem -LiteralPath (Join-Path $shared 'shaders') -Force | Where-Object { $_.Name -ne 'shaders.lock' } | ForEach-Object { $_.Name }) -join ',')
            Assert-Equal $false (Test-Path -LiteralPath (Join-Path $own '.velo-copied'))

            function Move-CacheItem([string]$from, [string]$to) { & $realMove $from $to }
            $dir, $why = Select-RunCache $own $shared 'shared'
            Assert-Equal $shared $dir
            foreach ($name in $names) { Assert-Equal "own-$name" (Get-Content -LiteralPath (Join-Path (Join-Path $shared 'shaders') $name)) }
            Assert-Equal 'own-list' (Get-Content -LiteralPath (Join-Path (Join-Path $shared 'pipelines') 'list.txt'))
        }
        Remove-Item function:Move-CacheItem, function:Move-LegacyCache
    }

    Test-Case 'cache-v06 migration never imports or counts a generation folder left mid-compaction' {
        $tracks = Read-ScriptAst 'tracks.ps1'
        . (Get-TestFunction $tracks 'Move-LegacyCache')
        . (Get-TestFunction $tracks 'Get-MissingCacheItems')
        . (Get-TestFunction $tracks 'Get-PackScopes')
        . (Get-TestFunction $tracks 'Test-HasPack')
        . (Get-TestFunction $tracks 'Test-CompleteGenerationDir')
        . (Get-TestFunction $tracks 'Publish-CacheItem')
        . (Get-TestFunction $tracks 'Copy-ToStaging')
        . (Get-TestFunction $tracks 'Move-CacheItem')
        . (Get-TestFunction $tracks 'Resolve-RealPath')
        $mig = Join-Path $temp 'migrate-incomplete'
        $generation = 'shaders-generation-0000000000000001'
        $foreignGeneration = 'shaders-generation-0000000000000002'
        foreach ($sameDrive in $true, $false) {
            $old = Join-Path $mig "old-$sameDrive"
            $legacy = Join-Path $old 'shaders'
            $shared = Join-Path (Join-Path $mig "shared-$sameDrive") 'shaders'
            New-Item -ItemType Directory -Force (Join-Path $legacy $generation), (Join-Path $shared $foreignGeneration) | Out-Null
            foreach ($name in 'shaders.data', 'shaders.index') { Set-Content -LiteralPath (Join-Path $legacy $name) -Value "legacy-$name" }
            Set-Content -LiteralPath (Join-Path (Join-Path $legacy $generation) 'shaders.data') -Value 'half-compacted'
            Set-Content -LiteralPath (Join-Path (Join-Path $legacy $generation) '.compact.incomplete') -Value ''
            Set-Content -LiteralPath (Join-Path (Join-Path $shared $foreignGeneration) '.compact.incomplete') -Value ''
            Assert-Equal $false (Test-HasPack $shared)
            Remove-Item -LiteralPath (Join-Path $legacy 'shaders.data'), (Join-Path $legacy 'shaders.index')
            Assert-Equal $false (Test-HasPack $legacy)
            foreach ($name in 'shaders.data', 'shaders.index') { Set-Content -LiteralPath (Join-Path $legacy $name) -Value "legacy-$name" }
            Assert-Equal 'shaders.data,shaders.index' ((@(Get-MissingCacheItems $old (Split-Path -Parent $shared) | ForEach-Object { Split-Path -Leaf $_.To }) | Sort-Object) -join ',')

            $said = @(Move-LegacyCache $old (Split-Path -Parent $shared) $sameDrive)
            Assert-Equal 1 $said.Count
            Assert-Equal $true ($said[0].Contains($(if ($sameDrive) { 'moved' } else { 'copied' })))
            foreach ($name in 'shaders.data', 'shaders.index') { Assert-Equal "legacy-$name" (Get-Content -LiteralPath (Join-Path $shared $name)) }
            Assert-Equal $false (Test-Path -LiteralPath (Join-Path $shared $generation))
            Assert-Equal 'half-compacted' (Get-Content -LiteralPath (Join-Path (Join-Path $legacy $generation) 'shaders.data'))
            Assert-Equal 0 @(Move-LegacyCache $old (Split-Path -Parent $shared) $sameDrive).Count
        }
    }

    Test-Case 'Series S and Low-End (6 GB) presets avoid kept_textures bloat and configure 6 GB cleanly' {
        . (Get-TestFunction $launch 'Read-PresetSnapshot')
        $seriesS = Read-PresetSnapshot (Join-Path $LauncherRoot 'bin/presets/launcher/Series S.ini')
        Assert-Equal $true ($seriesS.Lines -ccontains 'launcher.kept_textures = default')
        Assert-Equal $false ($seriesS.Lines -ccontains 'launcher.kept_textures = 2048')
        Assert-Equal $true ($seriesS.Lines -ccontains 'vram_limit = off')
        Assert-Equal $false ($seriesS.Lines -ccontains 'vram_limit = 85%')

        $lowEnd = Read-PresetSnapshot (Join-Path $LauncherRoot 'bin/presets/launcher/Low-End (6 GB).ini')
        foreach ($expected in @(
            'launcher._console = s',
            'launcher.resolution = 1920x1080',
            'launcher.stream_budget = default',
            'launcher.kept_textures = default',
            'launcher.stream_pool_12g = off',
            'launcher.ui_half = off',
            'resolution = 1920x1080',
            'frame_rate = 30',
            'frame_generation = off',
            'upscaler_mode = performance',
            'vram_limit = off'
        )) {
            Assert-Equal $true ($lowEnd.Lines -ccontains $expected)
        }
        [IO.File]::WriteAllLines($optsIni, @('ui_half = on'))
        $o = Read-TestOptions $optsIni
        Assert-Equal 'default' $o.Values['ui_half']
    }

    Test-Case 'T-LAUNCH: full VRAM x RAM x cores grid preserves >16 GB high-end defaults and engine-owned preload caps' {
        . (Get-TestFunction $launch 'Resolve-AutoPreset')
        . (Get-TestFunction $launch 'Resolve-StreamPool12G')
        . (Get-TestFunction $launch 'Resolve-SubrenderWorkers')
        . (Get-TestFunction $launch 'Resolve-MimallocPurgeDelay')
        . (Get-TestFunction $launch 'Resolve-DstorageCacheGb')
        . (Get-TestFunction $launch 'Resolve-FrameGeneratorGuard')

        $vramPoints = @(4096, 6144, 6656, 8192, 8704, 12288, 16384, 24576)
        $ramPoints = @(8192, 12288, 16384, 32768)
        $corePoints = @(4, 8, 12, 16, 32)
        foreach ($vram in $vramPoints) {
            $expectedPreset = if ($vram -le 6656) { 'Low-End (6 GB)' } elseif ($vram -le 8704) { 'Series S' } else { '' }
            Assert-Equal $expectedPreset (Resolve-AutoPreset $vram '')
            # Saved user preset is NEVER overwritten regardless of VRAM.
            Assert-Equal 'High End PC' (Resolve-AutoPreset $vram 'High End PC')
            $isSeriesS = ($expectedPreset -in @('Low-End (6 GB)', 'Series S'))
            $expectedPool12g = if (-not $isSeriesS -and $vram -ge 11000) { '1' } else { '0' }
            Assert-Equal $expectedPool12g (Resolve-StreamPool12G $isSeriesS 'default' $vram)
            foreach ($ram in $ramPoints) {
                $expectedMi = if ($ram -le 16384) { '10' } else { '' }
                Assert-Equal $expectedMi (Resolve-MimallocPurgeDelay $ram '')
                Assert-Equal '50' (Resolve-MimallocPurgeDelay $ram '50')
                foreach ($cores in $corePoints) {
                    $expectedWorkers = if ($cores -le 12) { '5' } elseif ($cores -lt 16) { '6' } else { '8' }
                    Assert-Equal $expectedWorkers (Resolve-SubrenderWorkers $cores 'on')
                }
            }
        }
        # High-end >16 GB RAM / >8.5 GB VRAM cell: zero auto-preset, 12G pool ON, 8 workers, no forced mimalloc override.
        Assert-Equal '' (Resolve-AutoPreset 24576 '')
        Assert-Equal '1' (Resolve-StreamPool12G $false 'default' 24576)
        Assert-Equal '' (Resolve-MimallocPurgeDelay 32768 '')
        Assert-Equal '8' (Resolve-SubrenderWorkers 32 'on')
        # Engine owns RAM preload caps: launcher must NOT set VELO_PRELOAD_THREADS when compile_threads = default.
        $preloadStmt = Get-TestStatement $launch 'if \(\$opt\[''compile_threads''\] -ne ''default''\)'
        Assert-Equal $true ($preloadStmt.ToString().Contains('VELO_PRELOAD_THREADS'))

        foreach ($cpu in @(
            @{ Model = '13600K / 14600KF'; LPs = 20; Workers = '8' },
            @{ Model = '13900K / 14900K'; LPs = 32; Workers = '8' },
            @{ Model = '285K'; LPs = 24; Workers = '8' },
            @{ Model = '185H'; LPs = 22; Workers = '8' },
            @{ Model = '13400'; LPs = 16; Workers = '8' },
            @{ Model = '245K'; LPs = 14; Workers = '6' },
            @{ Model = '5800X / 9800X3D / 9850X3D'; LPs = 16; Workers = '8' },
            @{ Model = '5900X / 7900X3D'; LPs = 24; Workers = '8' },
            @{ Model = '9950X3D'; LPs = 32; Workers = '8' },
            @{ Model = '5600X / 12400F'; LPs = 12; Workers = '5' }
        )) {
            Assert-Equal "$($cpu.Model) $($cpu.Workers)" "$($cpu.Model) $(Resolve-SubrenderWorkers $cpu.LPs 'on')"
            Assert-Equal '8' (Resolve-SubrenderWorkers $cpu.LPs 'off')
        }
        Assert-Equal 'fast' (Read-TestOptions $bundled).Values.cpu_cores
        Assert-Equal 'on' (Read-TestOptions $bundled).Values.threads_auto

        # Disk-aware DirectStorage cache cap stays unset at >=64 GiB free (high-end parity) and caps only when tight.
        Assert-Equal '' (Resolve-DstorageCacheGb 500 '')
        Assert-Equal '' (Resolve-DstorageCacheGb 120 '')
        Assert-Equal '' (Resolve-DstorageCacheGb 64 '')
        Assert-Equal '' (Resolve-DstorageCacheGb -1 '')
        Assert-Equal '40' (Resolve-DstorageCacheGb 50 '')
        Assert-Equal '15' (Resolve-DstorageCacheGb 25 '')
        Assert-Equal '0' (Resolve-DstorageCacheGb 8 '')
        Assert-Equal '32' (Resolve-DstorageCacheGb 15 '32')

        # The RTX 20/30 3x+ guard only changes automatic selection without an unlocker.
        Assert-Equal 'mvfg' (Resolve-FrameGeneratorGuard 'NVIDIA GeForce RTX 3070' '3x' 'default' '')
        Assert-Equal '' (Resolve-FrameGeneratorGuard 'NVIDIA GeForce RTX 3070' '3x' 'dlss' '')
        Assert-Equal 'mvfg' (Resolve-FrameGeneratorGuard 'NVIDIA GeForce RTX 2060' '4x' 'default' '')
        Assert-Equal '' (Resolve-FrameGeneratorGuard 'NVIDIA GeForce RTX 3070' '2x' 'dlss' '')
        Assert-Equal '' (Resolve-FrameGeneratorGuard 'NVIDIA GeForce RTX 4090' '3x' 'dlss' '')
        Assert-Equal '' (Resolve-FrameGeneratorGuard 'NVIDIA GeForce RTX 5090' '4x' 'skodar' '')
        Assert-Equal 'fsr' (Resolve-FrameGeneratorGuard 'NVIDIA GeForce RTX 3070' '3x' 'dlss' 'fsr')
    }

    Test-Case 'T-PAGEFILE: pagefile and commit warnings fire on missing/low commit and nowhere else' {
        . (Get-TestFunction $setup 'Get-PagefileStatus')
        # none (16 GB RAM, 0 pagefile)
        $rNone = Get-PagefileStatus -RamMb 16384 -CommitMb 16384 -PagefileMb 0 -HasExistingPagefile $false
        Assert-Equal $true $rNone.Missing
        Assert-Equal $false $rNone.LowCommit
        Assert-Equal $true ($rNone.Warning.Length -gt 0)

        # 512 MB pagefile (< 1024 MB)
        $r512 = Get-PagefileStatus -RamMb 16384 -CommitMb 16896 -PagefileMb 512 -HasExistingPagefile $true
        Assert-Equal $true $r512.Missing
        Assert-Equal $true ($r512.Warning.Length -gt 0)

        # 16 GB RAM + 8 GB pagefile (24 GB commit < 28 GB threshold for <= 17 GB RAM)
        $r16_8 = Get-PagefileStatus -RamMb 16384 -CommitMb 24576 -PagefileMb 8192 -HasExistingPagefile $true
        Assert-Equal $false $r16_8.Missing
        Assert-Equal $true $r16_8.LowCommit
        Assert-Equal $true ($r16_8.Warning.Length -gt 0)

        # 16 GB RAM + 16 GB pagefile (32 GB commit >= 28 GB -> healthy)
        $r16_16 = Get-PagefileStatus -RamMb 16384 -CommitMb 32768 -PagefileMb 16384 -HasExistingPagefile $true
        Assert-Equal $false $r16_16.Missing
        Assert-Equal $false $r16_16.LowCommit
        Assert-Equal '' $r16_16.Warning

        # 32 GB RAM + 0 pagefile (missing)
        $r32_0 = Get-PagefileStatus -RamMb 32768 -CommitMb 32768 -PagefileMb 0 -HasExistingPagefile $false
        Assert-Equal $true $r32_0.Missing
        Assert-Equal $true ($r32_0.Warning.Length -gt 0)

        # 32 GB RAM + system-managed pagefile (healthy, zero warning)
        $r32_ok = Get-PagefileStatus -RamMb 32768 -CommitMb 37888 -PagefileMb 5120 -HasExistingPagefile $true
        Assert-Equal $false $r32_ok.Missing
        Assert-Equal $false $r32_ok.LowCommit
        Assert-Equal '' $r32_ok.Warning
    }

    Test-Case 'T-PAGEFILE unknown state: WMI/CIM failure returns Unknown instead of false Missing warning' {
        . (Get-TestFunction $setup 'Get-PagefileStatus')
        function Get-CimInstance { throw 'simulated WMI failure' }
        $rErr = Get-PagefileStatus
        Assert-Equal $true $rErr.Unknown
        Assert-Equal $false $rErr.Missing
        Assert-Equal $false $rErr.LowCommit
        Assert-Equal '' $rErr.Warning

        # Verify threshold alignment: 16384 MiB (16 GiB) RAM with 24576 MiB commit -> LowCommit;
        # 16385 MiB (>16 GiB) RAM with 24576 MiB commit (>=24 GiB overall) -> healthy.
        $r16 = Get-PagefileStatus -RamMb 16384 -CommitMb 24576 -PagefileMb 8192 -HasExistingPagefile $true
        Assert-Equal $false $r16.Unknown
        Assert-Equal $true $r16.LowCommit
        $rOver16 = Get-PagefileStatus -RamMb 16385 -CommitMb 24576 -PagefileMb 8192 -HasExistingPagefile $true
        Assert-Equal $false $rOver16.LowCommit
        Assert-Equal '' $rOver16.Warning
    }

    Test-Case 'GUI launcher.ps1 built-in preset list preserves Low-End (6 GB) and launch.ps1 resolves migrated copies' {
        $guiAst = Read-ScriptAst 'launcher.ps1'
        $guiText = $guiAst.Extent.Text
        Assert-Equal $true ($guiText.Contains("`$builtInLauncherPresets = @('High End PC', 'PS5 Pro', 'XSX', 'Series S', 'Low-End (6 GB)', 'Default')"))
        Assert-Equal $true ($guiText.Contains("`$hero = @('High End PC', 'PS5 Pro', 'XSX', 'Series S', 'Low-End (6 GB)', 'Default')"))
        Assert-Equal $true ($guiText.Contains("Add-Choice 'ui_half'"))
        Assert-Equal $true ($guiText.Contains('Off explicitly uses full-resolution UI.'))
        Assert-Equal $false ($guiText.Contains('~200 MB VRAM'))

        . (Get-TestFunction $launch 'Resolve-PresetFile')
        $fakeRoot = Join-Path $temp 'gui-preset-check'
        $fakeBin = Join-Path $fakeRoot 'bin'
        $fakePackagedDir = Join-Path (Join-Path $fakeBin 'presets') 'launcher'
        $fakeUserDir = Join-Path $fakeRoot 'presets'
        New-Item -ItemType Directory -Force $fakePackagedDir, $fakeUserDir | Out-Null

        # Packaged copy stays in bin\presets\launcher when built-in list includes Low-End (6 GB).
        $packagedIni = Join-Path $fakePackagedDir 'Low-End (6 GB).ini'
        Copy-Item -LiteralPath (Join-Path $LauncherRoot 'bin/presets/launcher/Low-End (6 GB).ini') -Destination $packagedIni
        $builtIn = @('High End PC', 'PS5 Pro', 'XSX', 'Series S', 'Low-End (6 GB)', 'Default')
        $toMove = @(Get-ChildItem -LiteralPath $fakePackagedDir -Filter *.ini | Where-Object { $_.BaseName -notin $builtIn })
        Assert-Equal 0 $toMove.Count
        Assert-Equal $packagedIni (Resolve-PresetFile $fakeBin $fakeRoot 'Low-End (6 GB)')

        # Even if an earlier build already migrated Low-End (6 GB).ini into presets\, launch.ps1 still resolves it!
        $migratedIni = Join-Path $fakeUserDir 'Low-End (6 GB).ini'
        Move-Item -LiteralPath $packagedIni -Destination $migratedIni
        Assert-Equal $migratedIni (Resolve-PresetFile $fakeBin $fakeRoot 'Low-End (6 GB)')

        # Verify Apply-LaunchProfileOptions on PS5 Pro preserves unanimous user overrides and resets game keys when switching back to XSX.
        . (Get-TestFunction $launch 'Read-PresetSnapshot')
        . (Get-TestFunction $launch 'Apply-LaunchProfileOptions')
        $specBlockPs5 = Get-TestStatement $launch '^\$spec = \[ordered\]@\{'
        $spec = $null
        . $specBlockPs5
        [IO.File]::WriteAllLines($optsIni, @('aniso_16 = off', 'hair_tile_shadows = off'))
        $parsedPs5 = Read-TestOptions $optsIni
        $appliedPs5 = Apply-LaunchProfileOptions 'PS5 Pro' $Bin $LauncherRoot $false 'explicit' $parsedPs5.Values $spec $parsedPs5.Explicit $false
        Assert-Equal $false $appliedPs5.SeriesS
        Assert-Equal 'off' $parsedPs5.Values['aniso_16']
        Assert-Equal 'off' $parsedPs5.Values['hair_tile_shadows']
        Assert-Equal 'off' $parsedPs5.Values['rt_experimental']
        Assert-Equal 'ultra' $appliedPs5.ProfileGame['bvh_quality']
        Assert-Equal 'high' $appliedPs5.ProfileGame['global_illumination_quality']
        Assert-Equal 'off' $appliedPs5.ProfileGame['vrs_enabled']
        Assert-Equal 'off' $appliedPs5.ProfileGame['async_compute_enabled']
        Assert-Equal 'default' $appliedPs5.ProfileGame['sync_interval']
        # Switching back to XSX resets PS5 Pro-specific game keys back to template defaults.
        $parsedXsx = Read-TestOptions $optsIni
        $appliedXsx = Apply-LaunchProfileOptions 'XSX' $Bin $LauncherRoot $false 'explicit' $parsedXsx.Values $spec $parsedXsx.Explicit $false
        Assert-Equal 'default' $appliedXsx.ProfileGame['bvh_quality']
        Assert-Equal 'default' $appliedXsx.ProfileGame['global_illumination_quality']
    }

    Test-Case 'First-run auto-pick never overwrites existing customized settings and persists across consecutive starts' {
        . (Get-TestFunction $launch 'Resolve-AutoPreset')
        . (Get-TestFunction $launch 'Resolve-StartupProfile')

        # 1. Fresh install on 6 GB GPU -> auto-picks Low-End (6 GB) and asks to persist auto-profile.txt.
        $r1 = Resolve-StartupProfile '' $false $false $true '' '' 6144
        Assert-Equal 'Low-End (6 GB)' $r1.Profile
        Assert-Equal 'first-run-auto' $r1.Source
        Assert-Equal $true $r1.PersistAuto

        # 2. Second identical no-flag launch -> restores persisted Low-End (6 GB) so --console series-s & ui_half stay active!
        $r2 = Resolve-StartupProfile '' $false $false $false 'Low-End (6 GB)' 'Low-End (6 GB)' 6144
        Assert-Equal 'Low-End (6 GB)' $r2.Profile
        Assert-Equal 'persisted-auto' $r2.Source
        Assert-Equal $false $r2.PersistAuto

        # 3. Pre-existing customized install (settings.ini/options.ini present, NO profile-applied.txt) -> NEVER overwrites!
        $rExisting = Resolve-StartupProfile '' $false $false $false '' '' 6144
        Assert-Equal '' $rExisting.Profile
        Assert-Equal 'existing-user' $rExisting.Source
        Assert-Equal $false $rExisting.PersistAuto

        # 4. Explicit -Profile clears stale auto-profile.txt; explicit -SeriesS respects explicit console.
        $rExplicit = Resolve-StartupProfile 'XSX' $false $false $false 'Low-End (6 GB)' '' 6144
        Assert-Equal 'XSX' $rExplicit.Profile
        Assert-Equal $true $rExplicit.ClearAuto
        $rSeriesS = Resolve-StartupProfile '' $true $false $true '' '' 6144
        Assert-Equal '' $rSeriesS.Profile

        # 5. High-end 32 GB GPU fresh install stays completely untouched.
        $rHigh = Resolve-StartupProfile '' $false $false $true '' '' 32768
        Assert-Equal '' $rHigh.Profile
        Assert-Equal 'default' $rHigh.Source

        # 6. Explicit GUI supersede (-NoAutoPreset / SuppressAuto) clears persisted auto-profile.
        $rSup = Resolve-StartupProfile '' $false $false $false 'Low-End (6 GB)' '' 6144 $true
        Assert-Equal '' $rSup.Profile
        Assert-Equal $true $rSup.ClearAuto
    }

    Test-Case 'Untouched packaged tree: wizard Auto -> recommended display -> Play, migrated overrides, and F10 edits' {
        . (Join-Path $LauncherRoot 'bin/gamesettings.ps1')
        . (Get-TestFunction $launch 'Test-GameSettingsPristine')
        . (Get-TestFunction $launch 'Test-ProfileOptionsPristine')
        . (Get-TestFunction $launch 'Read-PresetSnapshot')
        . (Get-TestFunction $launch 'Resolve-AutoPreset')
        . (Get-TestFunction $launch 'Resolve-StartupProfile')
        . (Get-TestFunction $launch 'Resolve-PresetFile')
        . (Get-TestFunction $launch 'Apply-LaunchProfileOptions')

        $specBlock = Get-TestStatement $launch '^\$spec = \[ordered\]@\{'
        $spec = $null
        . $specBlock

        # Helper executing launch.ps1's real pristine checks, startup resolver, and Apply-LaunchProfileOptions
        # against an isolated bundle copy under ErrorActionPreference = 'Stop'.
        function Invoke-SimulatedLaunch([string]$PkgRoot, [int64]$VramMb, [bool]$SuppressAuto = $false) {
            $pkgBin = Join-Path $PkgRoot 'bin'
            $pkgIni = Join-Path $PkgRoot 'options.ini'
            $gameIni = Get-GameSettingsPath $PkgRoot
            $savedStamp = Join-Path (Split-Path -Parent $gameIni) 'profile-applied.txt'
            $autoStamp = Join-Path (Split-Path -Parent $gameIni) 'auto-profile.txt'
            $gamePristine = Test-GameSettingsPristine $gameIni
            $hadStamp = [bool](Test-Path -LiteralPath $savedStamp)

            $parsedOpts = Read-TestOptions $pkgIni
            $opt = $parsedOpts.Values
            $fromIni = $parsedOpts.Explicit
            $pristine = Test-ProfileOptionsPristine $opt $spec
            $fresh = $gamePristine -and (-not $hadStamp) -and $pristine
            $savedName = if (Test-Path -LiteralPath $savedStamp) { (([string](Get-Content -LiteralPath $savedStamp -TotalCount 1)).Trim() -split "`t", 2)[0].Trim() } else { '' }
            $autoName = if (Test-Path -LiteralPath $autoStamp) { ([string](Get-Content -LiteralPath $autoStamp -TotalCount 1)).Trim() } else { '' }
            $res = Resolve-StartupProfile '' $false $false $fresh $autoName $savedName $VramMb $SuppressAuto
            if ($res.ClearAuto -and (Test-Path -LiteralPath $autoStamp)) { Remove-Item -LiteralPath $autoStamp -Force }
            $seriesS = $false
            $profName = $res.Profile
            $keptMsgs = @()
            if ($profName) {
                $applied = Apply-LaunchProfileOptions $profName $pkgBin $PkgRoot $false $res.Source $opt $spec $fromIni $false
                if ($applied) {
                    $seriesS = $applied.SeriesS
                    $snap = $applied.ProfileSnap
                    $profGame = $applied.ProfileGame
                    $keptMsgs = $applied.KeptMessages
                    $mark = "$profName`t$($snap.Hash)"
                    $fileMark = "$profName $($snap.Hash)"
                    $kept = (Test-Path -LiteralPath $gameIni) -and (Test-Path -LiteralPath $savedStamp) -and (([string](Get-Content -LiteralPath $savedStamp -TotalCount 1)).Trim() -eq $mark) -and ((Get-ProfileMarker $gameIni) -eq $fileMark)
                    if (-not $kept -and $profGame.Count -gt 0) {
                        Write-GameSettings $gameIni $profGame -ProfileMarker $fileMark
                        New-Item -ItemType Directory -Force (Split-Path -Parent $savedStamp) | Out-Null
                        Set-Content -LiteralPath $savedStamp -Value $mark -Encoding ascii
                    }
                    if ($res.PersistAuto) {
                        New-Item -ItemType Directory -Force (Split-Path -Parent $autoStamp) | Out-Null
                        Set-Content -LiteralPath $autoStamp -Value $profName -Encoding ascii
                    }
                }
            }
            [pscustomobject]@{
                Source       = $res.Source
                Profile      = $profName
                SeriesS      = $seriesS
                UiHalf       = $opt['ui_half']
                KeptTextures = $opt['kept_textures']
                Resolution   = $opt['resolution']
                KeptMessages = $keptMsgs
                GameIni      = $gameIni
                AutoFile     = $autoStamp
            }
        }

        function New-UntouchedPackageCopy([string]$Name) {
            $dst = Join-Path $temp $Name
            $dstBin = Join-Path $dst 'bin'
            $dstPresets = Join-Path (Join-Path $dstBin 'presets') 'launcher'
            New-Item -ItemType Directory -Force $dstPresets | Out-Null
            # Copy the REAL checked-in shipped options.ini, settings-template.ini, and packaged presets!
            Copy-Item -LiteralPath (Join-Path $LauncherRoot 'options.ini') -Destination (Join-Path $dst 'options.ini')
            Copy-Item -LiteralPath (Join-Path $LauncherRoot 'bin/settings-template.ini') -Destination (Join-Path $dstBin 'settings-template.ini')
            Get-ChildItem -LiteralPath (Join-Path $LauncherRoot 'bin/presets/launcher') -Filter '*.ini' | Copy-Item -Destination $dstPresets
            $dst
        }

        # --- Scenario A: Two consecutive no-flag starts from untouched packaged tree (6 GB VRAM) ---
        $cliPkg = New-UntouchedPackageCopy 'pkg-cli-6gb'
        Assert-Equal $true (Test-Path -LiteralPath (Join-Path $cliPkg 'options.ini'))
        $c1 = Invoke-SimulatedLaunch $cliPkg 6144
        Assert-Equal 'first-run-auto' $c1.Source
        Assert-Equal 'Low-End (6 GB)' $c1.Profile
        Assert-Equal $true $c1.SeriesS
        Assert-Equal 'off' $c1.UiHalf
        Assert-Equal $true (Test-Path -LiteralPath $c1.AutoFile)
        # Simulate user editing frame_rate = 40 in F10 (leaves profile marker intact).
        Write-GameSettings $c1.GameIni ([ordered]@{ frame_rate = '40' })
        $c2 = Invoke-SimulatedLaunch $cliPkg 6144
        Assert-Equal 'persisted-auto' $c2.Source
        Assert-Equal 'Low-End (6 GB)' $c2.Profile
        Assert-Equal $true $c2.SeriesS
        Assert-Equal 'off' $c2.UiHalf
        $frAfter = ((Read-GameSettings $c2.GameIni) | Where-Object { $_.Key -eq 'frame_rate' } | Select-Object -First 1).Value
        Assert-Equal '40' $frAfter

        # --- Scenario B: Real wizard Auto -> Borderless fullscreen (recommended) -> Play sequence ---
        $guiAst = Read-ScriptAst 'launcher.ps1'
        . (Get-TestFunction $guiAst 'Build-LaunchArguments')
        . (Get-TestFunction $guiAst 'Test-SupersedingGameEdit')
        . (Get-TestFunction $guiAst 'Get-GameSettingsToWrite')
        . (Get-TestFunction $guiAst 'Set-WizardConsole')
        . (Get-TestFunction $guiAst 'Set-WizardDisplay')
        Assert-Equal $true ($guiAst.Extent.Text.Contains('if ($script:userSupersededPreset) {'))
        Assert-Equal $true ($guiAst.Extent.Text.Contains('$wzAuto = New-WizardButton'))
        Assert-Equal $true ($guiAst.Extent.Text.Contains('$script:profileOwnedLauncherKeys'))

        # Verify Build-LaunchArguments NEVER emits null or empty elements (Windows PowerShell 5.1 Start-Process safety!).
        $argvAuto = Build-LaunchArguments (Join-Path $temp 'bin') (Join-Path $temp 'prog.txt') 'x' $false
        Assert-Equal 7 $argvAuto.Count
        foreach ($arg in $argvAuto) { Assert-Equal $true ($null -ne $arg -and $arg.Length -gt 0) }
        Assert-Equal $false ($argvAuto -contains '-SeriesS')
        Assert-Equal $false ($argvAuto -contains '-NoAutoPreset')

        $argvSeriesS = Build-LaunchArguments (Join-Path $temp 'bin') (Join-Path $temp 'prog.txt') 's' $false
        Assert-Equal 8 $argvSeriesS.Count
        foreach ($arg in $argvSeriesS) { Assert-Equal $true ($null -ne $arg -and $arg.Length -gt 0) }
        Assert-Equal $true ($argvSeriesS -contains '-SeriesS')

        $argvSuperseded = Build-LaunchArguments (Join-Path $temp 'bin') (Join-Path $temp 'prog.txt') 'x' $true
        Assert-Equal 8 $argvSuperseded.Count
        foreach ($arg in $argvSuperseded) { Assert-Equal $true ($null -ne $arg -and $arg.Length -gt 0) }
        Assert-Equal $true ($argvSuperseded -contains '-NoAutoPreset')

        # Exercise the REAL Set-WizardConsole + Set-WizardDisplay + Save-Choices supersession logic!
        $script:nonSupersedingGameKeys = @('borderless', 'language', 'vehicle_camera')
        $script:profileOwnedLauncherKeys = @('_console', 'resolution', 'stream_budget', 'kept_textures', 'ui_half', 'rt_experimental', 'rr_rt_blend', 'stream_pool_12g')
        $script:wzAutoConsole = $true
        $script:wzDisplaySetResolution = $false
        $script:userSupersededPreset = $false
        $script:loading = $false
        $simChoices = [ordered]@{
            _console        = 'x'
            resolution      = 'default'
            stream_budget   = 'default'
            kept_textures   = 'default'
            ui_half         = 'default'
            rt_experimental = 'off'
            rr_rt_blend     = 'off'
            stream_pool_12g = 'default'
        }
        $gameChoices = [ordered]@{ borderless = 'default' }
        $simInitialGame = [ordered]@{ borderless = 'default' }
        function Set-ChoiceValue([string]$key, [string]$val) {
            $changed = ($simChoices[$key] -ne $val)
            $simChoices[$key] = $val
            if ($changed -and -not $script:loading -and $key -in $script:profileOwnedLauncherKeys) {
                $script:userSupersededPreset = $true
                if ($key -eq '_console') { $script:wzAutoConsole = $false }
            }
        }
        function Set-GameChoice([string]$key, [string]$val) { $gameChoices[$key] = $val }
        function Get-WizardNext { 'done' }
        function Show-WizardStep([string]$step) { $null = $step }

        # Step 1: Click Auto on console page, then click Borderless fullscreen (recommended) on display page!
        Set-WizardConsole 'auto'
        Set-WizardDisplay 'on'
        Assert-Equal 'default' $simChoices['resolution']
        Assert-Equal 'on' $gameChoices['borderless']
        Assert-Equal $true $script:wzAutoConsole
        Assert-Equal $false $script:userSupersededPreset

        # Step 2: Simulate Save-Choices writing options.ini and settings.ini (only borderless changed -> non-superseding!).
        $guiPkg = New-UntouchedPackageCopy 'pkg-gui-6gb'
        $changedGame = [ordered]@{}
        foreach ($gk in $gameChoices.Keys) { if ($gameChoices[$gk] -ne $simInitialGame[$gk]) { $changedGame[$gk] = $gameChoices[$gk] } }
        if ($changedGame.Count -gt 0) {
            $supersedingGameEdit = Test-SupersedingGameEdit $changedGame.Keys
            if ($supersedingGameEdit) { $script:userSupersededPreset = $true }
            $guiGameIni = Get-GameSettingsPath $guiPkg
            $toWrite = Get-GameSettingsToWrite $guiGameIni $changedGame $supersedingGameEdit
            Write-GameSettings $guiGameIni $toWrite
        }
        Assert-Equal $false $script:userSupersededPreset
        $guiSavedLines = @()
        foreach ($ck in $simChoices.Keys) { if ($ck -ne '_console') { $guiSavedLines += "$ck = $($simChoices[$ck])" } }
        [IO.File]::WriteAllLines((Join-Path $guiPkg 'options.ini'), $guiSavedLines)

        # Step 3: Click Play -> Build-LaunchArguments emits 7 args (NO -NoAutoPreset) -> launch.ps1 auto-picks Low-End (6 GB) AND preserves borderless = on!
        $argvWizardPlay = Build-LaunchArguments (Join-Path $guiPkg 'bin') (Join-Path $temp 'prog.txt') $simChoices['_console'] ([bool]$script:userSupersededPreset)
        Assert-Equal 7 $argvWizardPlay.Count
        Assert-Equal $false ($argvWizardPlay -contains '-NoAutoPreset')
        $g1 = Invoke-SimulatedLaunch $guiPkg 6144 ($argvWizardPlay -contains '-NoAutoPreset')
        Assert-Equal 'first-run-auto' $g1.Source
        Assert-Equal 'Low-End (6 GB)' $g1.Profile
        Assert-Equal $true $g1.SeriesS
        Assert-Equal 'off' $g1.UiHalf
        $g1Rows = Read-GameSettings $g1.GameIni
        Assert-Equal 'on' (($g1Rows | Where-Object { $_.Key -eq 'borderless' } | Select-Object -First 1).Value)
        Assert-Equal '30' (($g1Rows | Where-Object { $_.Key -eq 'frame_rate' } | Select-Object -First 1).Value)
        Assert-Equal 'off' (($g1Rows | Where-Object { $_.Key -eq 'frame_generation' } | Select-Object -First 1).Value)

        # Step 4: GUI Start #2 via Home Play (untouched -> still no -NoAutoPreset, persisted-auto active).
        $g2 = Invoke-SimulatedLaunch $guiPkg 6144 ($argvWizardPlay -contains '-NoAutoPreset')
        Assert-Equal 'persisted-auto' $g2.Source
        Assert-Equal 'Low-End (6 GB)' $g2.Profile
        Assert-Equal $true $g2.SeriesS
        Assert-Equal 'off' $g2.UiHalf

        # Step 5: Explicit Series X in wizard -> Borderless fullscreen sets resolution=monitor & supersedes Auto (-NoAutoPreset).
        Set-WizardConsole 'x'
        Set-WizardDisplay 'on'
        Assert-Equal 'monitor' $simChoices['resolution']
        Assert-Equal $false $script:wzAutoConsole
        Assert-Equal $true $script:userSupersededPreset
        $argvExplicitX = Build-LaunchArguments (Join-Path $guiPkg 'bin') (Join-Path $temp 'prog.txt') $simChoices['_console'] ([bool]$script:userSupersededPreset)
        Assert-Equal $true ($argvExplicitX -contains '-NoAutoPreset')
        $g3 = Invoke-SimulatedLaunch $guiPkg 6144 ($argvExplicitX -contains '-NoAutoPreset')
        Assert-Equal 'explicit-console' $g3.Source
        Assert-Equal '' $g3.Profile
        Assert-Equal $false $g3.SeriesS
        Assert-Equal $false (Test-Path -LiteralPath $g3.AutoFile)

        # --- Scenario C: Pre-existing customized options.ini OR settings.ini is NEVER overwritten ---
        $custPkg = New-UntouchedPackageCopy 'pkg-custom-6gb'
        [IO.File]::WriteAllLines((Join-Path $custPkg 'options.ini'), @('kept_textures = 512', 'resolution = default'))
        $cu = Invoke-SimulatedLaunch $custPkg 6144 $false
        Assert-Equal 'existing-user' $cu.Source
        Assert-Equal '' $cu.Profile
        Assert-Equal $false $cu.SeriesS

        $custGamePkg = New-UntouchedPackageCopy 'pkg-custom-gameini-6gb'
        Write-GameSettings (Get-GameSettingsPath $custGamePkg) ([ordered]@{ frame_rate = '60' })
        Assert-Equal $false (Test-GameSettingsPristine (Get-GameSettingsPath $custGamePkg))
        $cug = Invoke-SimulatedLaunch $custGamePkg 6144 $false
        Assert-Equal 'existing-user' $cug.Source
        Assert-Equal '' $cug.Profile
        Assert-Equal $false $cug.SeriesS

        # --- Scenario D: Migrated-only Low-End (6 GB) in presets\ + persisted auto + options.ini overrides ---
        # Must NOT throw null-array indexing error under ErrorActionPreference = 'Stop' and keeps valid explicit texture overrides.
        $migPkg = New-UntouchedPackageCopy 'pkg-migrated-lowend-6gb'
        $migUserDir = Join-Path $migPkg 'presets'
        New-Item -ItemType Directory -Force $migUserDir | Out-Null
        Move-Item -LiteralPath (Join-Path $migPkg 'bin/presets/launcher/Low-End (6 GB).ini') -Destination (Join-Path $migUserDir 'Low-End (6 GB).ini')
        Assert-Equal $false (Test-Path -LiteralPath (Join-Path $migPkg 'bin/presets/launcher/Low-End (6 GB).ini'))
        Assert-Equal $true (Test-Path -LiteralPath (Join-Path $migUserDir 'Low-End (6 GB).ini'))
        $mig1 = Invoke-SimulatedLaunch $migPkg 6144 $false
        Assert-Equal 'first-run-auto' $mig1.Source
        Assert-Equal 'Low-End (6 GB)' $mig1.Profile
        Assert-Equal $true $mig1.SeriesS
        Assert-Equal 'off' $mig1.UiHalf
        # Restore options.ini with a legacy UI choice and an explicit texture budget.
        [IO.File]::WriteAllLines((Join-Path $migPkg 'options.ini'), @('ui_half = on', 'kept_textures = 512'))
        $mig2 = Invoke-SimulatedLaunch $migPkg 6144 $false
        Assert-Equal 'persisted-auto' $mig2.Source
        Assert-Equal 'Low-End (6 GB)' $mig2.Profile
        Assert-Equal $true $mig2.SeriesS
        Assert-Equal 'off' $mig2.UiHalf
        Assert-Equal '512' $mig2.KeptTextures
        Assert-Equal $true (@($mig2.KeptMessages | Where-Object { $_ -like '*kept_textures = 512*' }).Count -ge 1)
        # Even if the migrated preset itself omits launcher.ui_half (absent from all presets), guard never indexes null!
        $migIniPath = Join-Path $migUserDir 'Low-End (6 GB).ini'
        $strippedLines = @([IO.File]::ReadAllLines($migIniPath) | Where-Object { $_ -notmatch '^\s*launcher\.ui_half\s*=' })
        [IO.File]::WriteAllLines($migIniPath, $strippedLines)
        $mig3 = Invoke-SimulatedLaunch $migPkg 6144 $false
        Assert-Equal 'persisted-auto' $mig3.Source
        Assert-Equal 'default' $mig3.UiHalf
    }

    Test-Case 'RTX 20/30 FG guard reads individual rows from real Read-GameSettings collection' {
        . (Join-Path $LauncherRoot 'bin/gamesettings.ps1')
        . (Get-TestFunction $launch 'Get-GameFrameGenSettings')
        . (Get-TestFunction $launch 'Resolve-FrameGeneratorGuard')
        $fgIni = Join-Path $temp 'fg-guard-settings.ini'
        Write-GameSettings $fgIni ([ordered]@{ frame_generation = '3x'; frame_generator = 'dlss' })
        $parsed = Get-GameFrameGenSettings $fgIni
        Assert-Equal '3x' $parsed.FrameGeneration
        Assert-Equal 'dlss' $parsed.FrameGenerator
        Assert-Equal '' (Resolve-FrameGeneratorGuard 'NVIDIA GeForce RTX 3080' $parsed.FrameGeneration $parsed.FrameGenerator '')
        Assert-Equal '' (Resolve-FrameGeneratorGuard 'NVIDIA GeForce RTX 5090' $parsed.FrameGeneration $parsed.FrameGenerator '')
    }

    Test-Case 'Intel alderlake CPUID auto-select uses PS 5.1 constants, guards x64, and falls back safely' {
        . (Get-TestFunction $launch 'Test-IntelAlderLakeFeatures')
        . (Get-TestFunction $launch 'Resolve-CpuBinary')
        $allAdlEcx = [uint32](0x100 -bor 0x200 -bor 0x400)
        $allAdlEax1 = [uint32]0x10
        Assert-Equal $true (Test-IntelAlderLakeFeatures 'GenuineIntel' $allAdlEcx $allAdlEax1)
        Assert-Equal $false (Test-IntelAlderLakeFeatures 'AuthenticAMD' $allAdlEcx $allAdlEax1)
        Assert-Equal $false (Test-IntelAlderLakeFeatures 'GenuineIntel' $allAdlEcx ([uint32]0))
        # M2: zero RWX VirtualAlloc shellcode in PowerShell; probe delegates to `& $v3Exe cpu-variant`.
        Assert-Equal $false ($launch.Extent.Text.Contains('VirtualAlloc'))
        Assert-Equal $false ($setup.Extent.Text.Contains('VirtualAlloc'))
        Assert-Equal $true ($launch.Extent.Text.Contains("'cpu-variant'"))
        Assert-Equal $true ($setup.Extent.Text.Contains("'cpu-variant'"))
        . (Get-TestFunction $launch 'Parse-CpuVariantOutput')
        Assert-Equal 'znver5' (Parse-CpuVariantOutput "znver5`r`n" 0)
        Assert-Equal 'alderlake' (Parse-CpuVariantOutput 'alderlake' 0)
        Assert-Equal 'x86-64-v3' (Parse-CpuVariantOutput 'x86-64-v3' 0)
        Assert-Equal 'x86-64-v3' (Parse-CpuVariantOutput 'znver5' 1)
        Assert-Equal 'x86-64-v3' (Parse-CpuVariantOutput 'unknown-arch' 0)
        Assert-Equal 'x86-64-v3' (Parse-CpuVariantOutput '' 0)

        $pickPresent = Resolve-CpuBinary $temp '' $false $true $false $true
        Assert-Equal (Join-Path $temp 'velo-alderlake.exe') $pickPresent.Exe
        $pickAbsent = Resolve-CpuBinary $temp '' $false $false $false $true
        Assert-Equal (Join-Path $temp 'velo.exe') $pickAbsent.Exe
        $pickForcedAbsent = Resolve-CpuBinary $temp 'alderlake' $false $false $false $true
        Assert-Equal (Join-Path $temp 'velo.exe') $pickForcedAbsent.Exe
        $pickZen5 = Resolve-CpuBinary $temp '' $true $true $true $false
        Assert-Equal (Join-Path $temp 'velo-znver5.exe') $pickZen5.Exe
        # Unrecognized variant falls through to auto-probe (Zen 5 high-end parity).
        $pickUnrec = Resolve-CpuBinary $temp 'bogus-variant' $true $false $true $false
        Assert-Equal (Join-Path $temp 'velo-znver5.exe') $pickUnrec.Exe
    }

    Test-Case 'Zen 5 hardware CPUID/XCR0 auto-select rejects Zen 4 7800X3D and unknown CPUs, selects 9800X3D' {
        . (Get-TestFunction $launch 'Test-AmdZen5Features')
        . (Get-TestFunction $launch 'Resolve-CpuBinary')
        $l1 = (1L -shl 12) -bor (1L -shl 22) -bor (1L -shl 23) -bor (1L -shl 27) -bor (1L -shl 28) -bor (1L -shl 29)
        $l7b = (1L -shl 3) -bor (1L -shl 5) -bor (1L -shl 8) -bor (1L -shl 16) -bor (1L -shl 17) -bor (1L -shl 30) -bor (1L -shl 31)
        $l7c = (1L -shl 10) -bor (1L -shl 11)
        $l7dZen5 = 1L -shl 8
        $l71aZen5 = 1L -shl 4
        $ext1c = 1L -shl 5

        # Zen 4 (Ryzen 7 7800X3D): Family 25, lacks AVX-VNNI and AVX-512 VP2INTERSECT -> MUST fall back to velo.exe.
        $is7800x3d = Test-AmdZen5Features 'AuthenticAMD' 25 0xE7L $true $l1 $l7b $l7c 0L 0L $ext1c
        Assert-Equal $false $is7800x3d
        Assert-Equal (Join-Path $temp 'velo.exe') (Resolve-CpuBinary $temp '' $true $false $is7800x3d $false).Exe

        # Zen 5 (Ryzen 7 9800X3D): Family 26 + OS AVX-512 + XCR0 0xE7 + full ISA -> selects velo-znver5.exe.
        $is9800x3d = Test-AmdZen5Features 'AuthenticAMD' 26 0xE7L $true $l1 $l7b $l7c $l7dZen5 $l71aZen5 $ext1c
        Assert-Equal $true $is9800x3d
        Assert-Equal (Join-Path $temp 'velo-znver5.exe') (Resolve-CpuBinary $temp '' $true $false $is9800x3d $false).Exe

        # Zen 5 with OS XCR0 lacking AVX-512 (0x07) or OsAvx512=$false -> safe fallback to velo.exe.
        Assert-Equal $false (Test-AmdZen5Features 'AuthenticAMD' 26 0x07L $true $l1 $l7b $l7c $l7dZen5 $l71aZen5 $ext1c)
        Assert-Equal $false (Test-AmdZen5Features 'AuthenticAMD' 26 0xE7L $false $l1 $l7b $l7c $l7dZen5 $l71aZen5 $ext1c)
        # Missing AVX-VNNI or VP2INTERSECT even on Family 26 -> safe fallback to velo.exe.
        Assert-Equal $false (Test-AmdZen5Features 'AuthenticAMD' 26 0xE7L $true $l1 $l7b $l7c 0L $l71aZen5 $ext1c)
        Assert-Equal $false (Test-AmdZen5Features 'AuthenticAMD' 26 0xE7L $true $l1 $l7b $l7c $l7dZen5 0L $ext1c)
        # Unknown / Intel vendor -> safe fallback to velo.exe.
        $isUnknown = Test-AmdZen5Features '' 0 0L $false 0L 0L 0L 0L 0L 0L
        Assert-Equal $false $isUnknown
        Assert-Equal (Join-Path $temp 'velo.exe') (Resolve-CpuBinary $temp '' $true $false $isUnknown $false).Exe
        Assert-Equal $false (Test-AmdZen5Features 'GenuineIntel' 26 0xE7L $true $l1 $l7b $l7c $l7dZen5 $l71aZen5 $ext1c)
        # WMI string regex must no longer be used for Zen 5 CPU binary selection.
        Assert-Equal $false ($launch.Extent.Text.Contains('Family 26\b'))
    }

    Test-Case 'kbm_controls, vsync, no_tearing, and background_fps validate cleanly and respect env.ini (#48, #73, #31)' {
        . (Get-TestFunction $launch 'Set-DisplayAndInputEnvironment')
        foreach ($v in 'VELO_CONTROLS', 'VELO_VSYNC', 'VELO_NO_TEARING', 'VELO_UNFOCUSED_FPS') {
            [Environment]::SetEnvironmentVariable($v, $null)
        }
        # Packaged defaults leave all four env vars unset (zero impact on existing presets & automated benches).
        $def = Read-TestOptions $bundled
        Assert-Equal 'off' $def.Values['kbm_controls']
        Assert-Equal 'default' $def.Values['vsync']
        Assert-Equal 'default' $def.Values['no_tearing']
        Assert-Equal 'default' $def.Values['background_fps']
        Set-DisplayAndInputEnvironment $def.Values
        Assert-Equal $null $env:VELO_CONTROLS
        Assert-Equal $null $env:VELO_VSYNC
        Assert-Equal $null $env:VELO_NO_TEARING
        Assert-Equal $null $env:VELO_UNFOCUSED_FPS

        # Explicit options export VELO_CONTROLS=mnk, VELO_VSYNC, VELO_NO_TEARING, VELO_UNFOCUSED_FPS.
        [IO.File]::WriteAllLines($optsIni, @(
            'kbm_controls = on',
            'vsync = on',
            'no_tearing = on',
            'background_fps = 15'
        ))
        $onOpts = Read-TestOptions $optsIni
        Set-DisplayAndInputEnvironment $onOpts.Values
        Assert-Equal 'mnk' $env:VELO_CONTROLS
        Assert-Equal '1' $env:VELO_VSYNC
        Assert-Equal '1' $env:VELO_NO_TEARING
        Assert-Equal '15' $env:VELO_UNFOCUSED_FPS

        # Explicit off values export '0' (and kbm_controls = off leaves VELO_CONTROLS unset).
        foreach ($v in 'VELO_CONTROLS', 'VELO_VSYNC', 'VELO_NO_TEARING', 'VELO_UNFOCUSED_FPS') {
            [Environment]::SetEnvironmentVariable($v, $null)
        }
        [IO.File]::WriteAllLines($optsIni, @(
            'kbm_controls = off',
            'vsync = off',
            'no_tearing = off',
            'background_fps = off'
        ))
        $offOpts = Read-TestOptions $optsIni
        Set-DisplayAndInputEnvironment $offOpts.Values
        Assert-Equal $null $env:VELO_CONTROLS
        Assert-Equal '0' $env:VELO_VSYNC
        Assert-Equal '0' $env:VELO_NO_TEARING
        Assert-Equal '0' $env:VELO_UNFOCUSED_FPS

        # M5: shell VELO_CONTROLS override is preserved and not clobbered by kbm_controls = on.
        $env:VELO_CONTROLS = 'auto'
        Set-DisplayAndInputEnvironment $onOpts.Values
        Assert-Equal 'auto' $env:VELO_CONTROLS
        Assert-Equal $true ($launch.Extent.Text.Contains("'VELO_CONTROLS'"))

        # env.ini takes final precedence over options.ini and shell.
        Assert-Equal $true ($launch.Extent.Text.IndexOf('Set-DisplayAndInputEnvironment $opt') -lt $launch.Extent.Text.IndexOf('Set-EnvIni (Join-Path'))
        [IO.File]::WriteAllLines($envIni, @(
            'VELO_CONTROLS = pad',
            'VELO_VSYNC = 1',
            'VELO_NO_TEARING = 1',
            'VELO_UNFOCUSED_FPS = 30'
        ))
        Set-EnvIni $envIni
        Assert-Equal 'pad' $env:VELO_CONTROLS
        Assert-Equal '1' $env:VELO_VSYNC
        Assert-Equal '1' $env:VELO_NO_TEARING
        Assert-Equal '30' $env:VELO_UNFOCUSED_FPS
    }

    Test-Case 'launcher exposes wired frame_pacing (#72) and mixed_input (#66), strips unwired $dsLabels keys, and exposes VRR/background options' {
        $text = $launcher.Extent.Text
        # Display tab exposes vsync, no_tearing, background_fps, frame_pacing, pacing_fps and hides only dlss_unlocked.
        Assert-Equal $true ($text.Contains("Add-Choice 'vsync'"))
        Assert-Equal $true ($text.Contains("Add-Choice 'no_tearing'"))
        Assert-Equal $true ($text.Contains("Add-Choice 'background_fps'"))
        $dispStart = $text.IndexOf("Add-Choice 'background_fps'")
        $hiddenStart = $text.IndexOf('Start-Group', $dispStart)
        $hiddenStop = $text.IndexOf('Set-GroupVisible (Stop-Group) $false', $hiddenStart)
        $fpAt = $text.IndexOf("Add-Choice 'frame_pacing'", $dispStart)
        $pfAt = $text.IndexOf("Add-Choice 'pacing_fps'", $dispStart)
        $duAt = $text.IndexOf("Add-Choice 'dlss_unlocked'", $dispStart)
        Assert-Equal $true ($fpAt -gt $dispStart -and $fpAt -lt $hiddenStart)
        Assert-Equal $true ($pfAt -gt $fpAt -and $pfAt -lt $hiddenStart)
        Assert-Equal $true ($duAt -gt $hiddenStart -and $duAt -lt $hiddenStop)
        # Wizard includes wired 'pacing' step.
        $wzOrderStmt = Get-TestStatement $launcher '^\$wzOrder ='
        Assert-Equal $true ($wzOrderStmt.ToString().Contains("'pacing'"))

        # $dsLabels keeps only the 6 wired DualSense keys and omits all 9 unwired keys (#19).
        $dsHash = $launcher.Find({
            param($node)
            $node -is [AssignmentStatementAst] -and $node.Left -is [VariableExpressionAst] -and $node.Left.VariablePath.UserPath -eq 'dsLabels'
        }, $true)
        $dsKeys = @([regex]::Matches($dsHash.Extent.Text, '(?m)^\s*([a-z0-9_]+)\s*=') | ForEach-Object { $_.Groups[1].Value })
        Assert-Equal 6 $dsKeys.Count
        foreach ($dead in @('ds_speed_limiter', 'ds_full_power', 'ds_touchpad', 'ds_pad', 'ds_ps5_drive', 'ds_haptics_layers', 'ds_haptics_band', 'ds_lightbar_idle', 'ds_create')) {
            Assert-Equal $false ($dsKeys -contains $dead)
        }
        Assert-Equal $false ($text.Contains('pad speaker'))

        # Mixed-input option is exposed on the Input tab (#66).
        $inputStart = $text.IndexOf("New-Page 'Input'")
        $mixedAt = $text.IndexOf("Add-Choice 'mixed_input'", $inputStart)
        Assert-Equal $true ($mixedAt -gt $inputStart)
    }

    Test-Case 'opt-in default-OFF DLC toggles and owned_addons export VELO_OWNED only when set (#23)' {
        . (Get-TestFunction $launch 'Resolve-OwnedAddons')
        . (Get-TestFunction $launch 'Set-OwnedAddonsEnvironment')
        [Environment]::SetEnvironmentVariable('VELO_OWNED', $null)

        # Default packaged options never enable any DLC and leave VELO_OWNED unset.
        $def = Read-TestOptions $bundled
        Assert-Equal 'none' $def.Values['owned_addons']
        Set-OwnedAddonsEnvironment $def.Values
        Assert-Equal $null $env:VELO_OWNED

        # Explicit owned_addons deduplicates and uppercases store product IDs.
        [Environment]::SetEnvironmentVariable('VELO_OWNED', $null)
        [IO.File]::WriteAllLines($optsIni, @(
            'owned_addons = 9example0001,9custom12345,9EXAMPLE0001'
        ))
        Set-OwnedAddonsEnvironment (Read-TestOptions $optsIni).Values
        Assert-Equal '9EXAMPLE0001,9CUSTOM12345' $env:VELO_OWNED

        # Shell VELO_OWNED is preserved and not overwritten by options.ini; env.ini still takes final precedence.
        $env:VELO_OWNED = '9SHELL000001'
        Set-OwnedAddonsEnvironment (Read-TestOptions $optsIni).Values
        Assert-Equal '9SHELL000001' $env:VELO_OWNED
        Assert-Equal $true ($launch.Extent.Text.IndexOf('Set-OwnedAddonsEnvironment $opt') -lt $launch.Extent.Text.IndexOf('Set-EnvIni (Join-Path'))
        [IO.File]::WriteAllText($envIni, 'VELO_OWNED = 9ENVINI00001')
        Set-EnvIni $envIni
        Assert-Equal '9ENVINI00001' $env:VELO_OWNED
        [IO.File]::WriteAllText($envIni, 'VELO_OWNED =')
        Set-EnvIni $envIni
        Assert-Equal $null $env:VELO_OWNED

        # UI controls default off/none and explain content must already exist in game files.
        $text = $launcher.Extent.Text
        Assert-Equal $true ($text.Contains("Add-Choice 'owned_addons'"))
        Assert-Equal $true ($text.Contains('Only activates content already in your game files'))
    }

    Test-Case 'frame pacing options export VELO_FRAME_PACING and VELO_FRAME_PACING_FPS cleanly (#72)' {
        . (Get-TestFunction $launch 'Set-FramePacingEnvironment')
        try {
            # Default packaged options leave both unset (cap mode).
            $def = Read-TestOptions $bundled
            Assert-Equal 'cap' $def.Values['frame_pacing']
            Assert-Equal 'auto' $def.Values['pacing_fps']
            Set-FramePacingEnvironment $def.Values
            Assert-Equal $null $env:VELO_FRAME_PACING
            Assert-Equal $null $env:VELO_FRAME_PACING_FPS

            # Smooth mode exports VELO_FRAME_PACING=smooth and leaves FPS unset.
            [IO.File]::WriteAllLines($optsIni, @('frame_pacing = smooth', 'pacing_fps = 60'))
            Set-FramePacingEnvironment (Read-TestOptions $optsIni).Values
            Assert-Equal 'smooth' $env:VELO_FRAME_PACING
            Assert-Equal $null $env:VELO_FRAME_PACING_FPS

            # Static mode with auto exports VELO_FRAME_PACING=static only.
            [Environment]::SetEnvironmentVariable('VELO_FRAME_PACING', $null)
            [IO.File]::WriteAllLines($optsIni, @('frame_pacing = static', 'pacing_fps = auto'))
            Set-FramePacingEnvironment (Read-TestOptions $optsIni).Values
            Assert-Equal 'static' $env:VELO_FRAME_PACING
            Assert-Equal $null $env:VELO_FRAME_PACING_FPS

            # Static mode with numeric FPS exports both VELO_FRAME_PACING=static and VELO_FRAME_PACING_FPS.
            [Environment]::SetEnvironmentVariable('VELO_FRAME_PACING', $null)
            [IO.File]::WriteAllLines($optsIni, @('frame_pacing = static', 'pacing_fps = 59.94'))
            Set-FramePacingEnvironment (Read-TestOptions $optsIni).Values
            Assert-Equal 'static' $env:VELO_FRAME_PACING
            Assert-Equal '59.94' $env:VELO_FRAME_PACING_FPS

            # Pre-set shell overrides are preserved, while env.ini wins last.
            $env:VELO_FRAME_PACING = 'smooth'
            $env:VELO_FRAME_PACING_FPS = '72'
            [IO.File]::WriteAllLines($optsIni, @('frame_pacing = static', 'pacing_fps = 60'))
            Set-FramePacingEnvironment (Read-TestOptions $optsIni).Values
            Assert-Equal 'smooth' $env:VELO_FRAME_PACING
            Assert-Equal '72' $env:VELO_FRAME_PACING_FPS
            Assert-Equal $true ($launch.Extent.Text.IndexOf('Set-FramePacingEnvironment $opt') -lt $launch.Extent.Text.IndexOf('Set-EnvIni (Join-Path'))
            [IO.File]::WriteAllLines($envIni, @('VELO_FRAME_PACING = cap', 'VELO_FRAME_PACING_FPS ='))
            Set-EnvIni $envIni
            Assert-Equal 'cap' $env:VELO_FRAME_PACING
            Assert-Equal $null $env:VELO_FRAME_PACING_FPS
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_FRAME_PACING', $null)
            [Environment]::SetEnvironmentVariable('VELO_FRAME_PACING_FPS', $null)
        }
    }

    Test-Case 'VELO_FRAME_CAP passes the inherited filter, stays unset by default and from a dormant options.ini line, and env.ini decides last' {
        $filter = Get-TestStatement $launch '^Get-ChildItem env:VELO_\*'
        $runtimeDefaults = @{}
        Get-ChildItem env:VELO_* | Where-Object Name -NotIn 'VELO_FRAME_CAP', 'VELO_ZZ_FILTER_PROBE' | ForEach-Object { $runtimeDefaults[$_.Name] = $true }
        try {
            $env:VELO_FRAME_CAP = '144.5'
            $env:VELO_ZZ_FILTER_PROBE = '1'
            . $filter
            Assert-Equal '144.5' $env:VELO_FRAME_CAP
            Assert-Equal $null $env:VELO_ZZ_FILTER_PROBE

            [Environment]::SetEnvironmentVariable('VELO_FRAME_CAP', $null)
            . $filter
            Assert-Equal $null $env:VELO_FRAME_CAP

            [IO.File]::WriteAllLines($optsIni, @('frame_cap = 120'))
            $dormant = Read-TestOptions $optsIni
            Assert-Equal '120' $dormant.Values['frame_cap']
            . $filter
            [IO.File]::WriteAllLines($envIni, @('VELO_VSYNC = 1'))
            Set-EnvIni $envIni
            Assert-Equal $null $env:VELO_FRAME_CAP
            $writers = $launch.FindAll({
                param($node)
                $node -is [AssignmentStatementAst] -and $node.Left.Extent.Text -match 'VELO_FRAME_CAP'
            }, $true)
            Assert-Equal 0 @($writers).Count

            $env:VELO_FRAME_CAP = '60'
            . $filter
            [IO.File]::WriteAllLines($envIni, @('VELO_FRAME_CAP = auto'))
            Set-EnvIni $envIni
            Assert-Equal 'auto' $env:VELO_FRAME_CAP
            [IO.File]::WriteAllLines($envIni, @('VELO_FRAME_CAP ='))
            Set-EnvIni $envIni
            Assert-Equal $null $env:VELO_FRAME_CAP
            Assert-Equal $true ($launch.Extent.Text.IndexOf($filter.ToString()) -lt $launch.Extent.Text.IndexOf('Set-EnvIni (Join-Path'))
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_FRAME_CAP', $null)
            [Environment]::SetEnvironmentVariable('VELO_ZZ_FILTER_PROBE', $null)
            [Environment]::SetEnvironmentVariable('VELO_VSYNC', $null)
        }
    }

    Test-Case 'opt-in flicker and RR denoiser A/B overrides pass the inherited filter and stay unset by default' {
        $filter = Get-TestStatement $launch '^Get-ChildItem env:VELO_\*'
        $kept = [ordered]@{
            VELO_RR_DENOISER = 'stock'
            VELO_DLSS_JITTER_32 = '1'
            VELO_SECONDARY_MIP_BIAS = '-0.5'
            VELO_ALLOW_TREE_TESSELLATION = '1'
        }
        $runtimeDefaults = @{}
        Get-ChildItem env:VELO_* | Where-Object Name -NotIn (@($kept.Keys) + 'VELO_ZZ_FILTER_PROBE') | ForEach-Object { $runtimeDefaults[$_.Name] = $true }
        try {
            foreach ($name in $kept.Keys) { [Environment]::SetEnvironmentVariable($name, $kept[$name]) }
            $env:VELO_ZZ_FILTER_PROBE = '1'
            . $filter
            foreach ($name in $kept.Keys) { Assert-Equal $kept[$name] ([Environment]::GetEnvironmentVariable($name)) }
            Assert-Equal $null $env:VELO_ZZ_FILTER_PROBE

            foreach ($name in $kept.Keys) { [Environment]::SetEnvironmentVariable($name, $null) }
            . $filter
            foreach ($name in $kept.Keys) { Assert-Equal $null ([Environment]::GetEnvironmentVariable($name)) }
        } finally {
            foreach ($name in $kept.Keys) { [Environment]::SetEnvironmentVariable($name, $null) }
            [Environment]::SetEnvironmentVariable('VELO_ZZ_FILTER_PROBE', $null)
        }
    }

    Test-Case 'perf A/B overrides for the bind plan, frame ring, DSP, copy, cache, save and wait paths pass the inherited filter and stay unset by default' {
        $filter = Get-TestStatement $launch '^Get-ChildItem env:VELO_\*'
        $kept = [ordered]@{
            VELO_BIND_PLAN = '0'
            VELO_FRAME_RING_PAGES = '8'
            VELO_FRAME_RING_PAGE_KB = '256'
            VELO_DSP_SILENCE_SKIP = '1'
            VELO_DSP_FAST = '1'
            VELO_SAFECOPY_VEX128 = '1'
            VELO_DESC_BATCH_32 = '1'
            VELO_CONST_RAW_SRV_CACHE = '0'
            VELO_PLACED_WORDS_FAST = '0'
            VELO_DSTORAGE_ZLIB_PERSIST = '1'
            VELO_ASYNC_PRELUDE_SPLIT = '0'
            VELO_DSTORAGE_ZLIB_CAP_MB = '512'
            VELO_KEEP_MIN_FREE_MB = '4096'
            VELO_RT_NVAPI_NATIVE = '0'
            VELO_RT_NVAPI_ELIDE_COPIES = '0'
            VELO_RR_RT_BLEND = '0.5'
            VELO_DESC_WAIT_ON_ADDR = '0'
            VELO_DXCACHE_PROBE = '1'
            VELO_OWNED_SLAB = '0'
            VELO_BATCH_REMAKE = '1'
            VELO_PLACED_BUFFER_FAST = '0'
            VELO_STORE_PROVENANCE = '1'
            VELO_TUPDATE_HLE = '1'
            VELO_SYSDEP_WAIT_MODE = 'hybrid'
            VELO_SYSDEP_SPIN_ITERS = '128'
            VELO_OPT_FENCE_WAIT = '0'
            VELO_DSTORAGE_STAGING_MB = '128'
            VELO_TABLE_REUSE_V3 = '1'
            VELO_ASYNC_GAMESAVE = '0'
            VELO_CARD_SUBHEAPS = '0'
            VELO_OWNED_SLAB_BUDGET = '1'
            VELO_TEXEVENT_THREADS = '1'
            VELO_REBAR_UPLOADED = '0'
            VELO_BIND_SPARE_TRIM = '0'
        }
        $pruned = @('VELO_OPUS_CACHE', 'VELO_OPUS_CACHE_MB', 'VELO_STAGED_MEMO')
        try {
            foreach ($name in $kept.Keys) { [Environment]::SetEnvironmentVariable($name, $kept[$name]) }
            foreach ($name in $pruned) { [Environment]::SetEnvironmentVariable($name, '1') }
            $env:VELO_ZZ_FILTER_PROBE = '1'
            . $filter
            foreach ($name in $kept.Keys) { Assert-Equal $kept[$name] ([Environment]::GetEnvironmentVariable($name)) }
            Assert-Equal $null $env:VELO_ZZ_FILTER_PROBE
            foreach ($name in $pruned) { Assert-Equal $null ([Environment]::GetEnvironmentVariable($name)) }

            foreach ($name in $kept.Keys) { [Environment]::SetEnvironmentVariable($name, $null) }
            . $filter
            foreach ($name in $kept.Keys) { Assert-Equal $null ([Environment]::GetEnvironmentVariable($name)) }
        } finally {
            foreach ($name in $kept.Keys) { [Environment]::SetEnvironmentVariable($name, $null) }
            [Environment]::SetEnvironmentVariable('VELO_ZZ_FILTER_PROBE', $null)
            foreach ($name in $pruned) { [Environment]::SetEnvironmentVariable($name, $null) }
        }
    }

    Test-Case 'VELO_CORES passes the inherited filter and stays unset by default' {
        $filter = Get-TestStatement $launch '^Get-ChildItem env:VELO_\*'
        $runtimeDefaults = @{}
        Get-ChildItem env:VELO_* | Where-Object Name -NE 'VELO_CORES' | ForEach-Object { $runtimeDefaults[$_.Name] = $true }
        try {
            $env:VELO_CORES = 'tiers'
            . $filter
            Assert-Equal 'tiers' $env:VELO_CORES
            [Environment]::SetEnvironmentVariable('VELO_CORES', $null)
            . $filter
            Assert-Equal $null $env:VELO_CORES
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_CORES', $null)
        }
    }

    Test-Case 'mixed_input defaults on leaving VELO_MIXED_INPUT unset for F10 mutability, exports 0 on off, and honors shell/env.ini (#66)' {
        . (Get-TestFunction $launch 'Set-DisplayAndInputEnvironment')
        try {
            [Environment]::SetEnvironmentVariable('VELO_MIXED_INPUT', $null)
            $def = Read-TestOptions $bundled
            Assert-Equal 'on' $def.Values['mixed_input']
            Set-DisplayAndInputEnvironment $def.Values
            Assert-Equal $null $env:VELO_MIXED_INPUT

            [IO.File]::WriteAllText($optsIni, 'mixed_input = off')
            Set-DisplayAndInputEnvironment (Read-TestOptions $optsIni).Values
            Assert-Equal '0' $env:VELO_MIXED_INPUT

            # Pre-set shell value preserved.
            $env:VELO_MIXED_INPUT = '1'
            Set-DisplayAndInputEnvironment (Read-TestOptions $optsIni).Values
            Assert-Equal '1' $env:VELO_MIXED_INPUT

            # env.ini takes final precedence.
            [IO.File]::WriteAllText($envIni, 'VELO_MIXED_INPUT = 0')
            Set-EnvIni $envIni
            Assert-Equal '0' $env:VELO_MIXED_INPUT
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_MIXED_INPUT', $null)
            [Environment]::SetEnvironmentVariable('VELO_CONTROLS', $null)
            [Environment]::SetEnvironmentVariable('VELO_VSYNC', $null)
            [Environment]::SetEnvironmentVariable('VELO_NO_TEARING', $null)
            [Environment]::SetEnvironmentVariable('VELO_UNFOCUSED_FPS', $null)
        }
    }

    Test-Case 'Test-Hags and Get-HagsStatus handle HwSchMode=2, 1, and absent on Win10 vs Win11 (#112)' {
        . (Get-TestFunction $setup 'Get-WindowsBuildNumber')
        . (Get-TestFunction $setup 'Get-HagsStatus')
        . (Get-TestFunction $setup 'Test-Hags')

        $offMsg = 'Off: DLSS frame generation needs it (turn on, then restart Windows)'

        # Explicit HwSchMode = 2 -> On on both Win10 and Win11.
        Assert-Equal $true (Test-Hags -HwSchMode 2 -OsBuild 19045)
        Assert-Equal $true (Test-Hags -HwSchMode 2 -OsBuild 26100)
        $s2 = Get-HagsStatus -HwSchMode 2 -OsBuild 26100
        Assert-Equal $true $s2.Enabled
        Assert-Equal $true $s2.Explicit
        Assert-Equal 'On' $s2.StatusText

        # Explicit HwSchMode = 1 or 0 -> Off even on Win11.
        Assert-Equal $false (Test-Hags -HwSchMode 1 -OsBuild 26100)
        Assert-Equal $false (Test-Hags -HwSchMode 0 -OsBuild 26100)
        $s1 = Get-HagsStatus -HwSchMode 1 -OsBuild 26100
        Assert-Equal $false $s1.Enabled
        Assert-Equal $true $s1.Explicit
        Assert-Equal $offMsg $s1.StatusText

        # Absent HwSchMode ($null): Off on Windows 10, On (Windows 11 default) on Windows 11 (>= 22000).
        Assert-Equal $false (Test-Hags -HwSchMode $null -OsBuild 19045)
        $s10 = Get-HagsStatus -HwSchMode $null -OsBuild 19045
        Assert-Equal $false $s10.Enabled
        Assert-Equal $false $s10.Explicit
        Assert-Equal $offMsg $s10.StatusText

        foreach ($build in 22000, 22631, 26100, 26300) {
            Assert-Equal $true (Test-Hags -HwSchMode $null -OsBuild $build)
            $s11 = Get-HagsStatus -HwSchMode $null -OsBuild $build
            Assert-Equal $true $s11.Enabled
            Assert-Equal $false $s11.Explicit
            Assert-Equal 'On (Windows 11 default)' $s11.StatusText
        }
    }

    Test-Case 'updater guards empty UpdateApi and release cards never hang on checking... (#102)' {
        $updater = Read-ScriptAst 'updater.ps1'
        . (Get-TestFunction $updater 'Test-UpdateApiConfigured')
        $UpdateApi = ''
        Assert-Equal $false (Test-UpdateApiConfigured)
        Assert-Equal $false (Test-UpdateApiConfigured '   ')
        Assert-Equal $true (Test-UpdateApiConfigured 'https://example.invalid/api')

        $text = $launcher.Extent.Text
        # Release cards must never initialize to stuck 'checking...' when UpdateApi is empty.
        Assert-Equal $false ($text.Contains("Title = Add-CardText `$c 'checking...'"))
        Assert-Equal $true ($text.Contains('Test-UpdateApiConfigured'))
        # Startup calls Start-ReleaseCards and Start-UpdateCheck safely.
        Assert-Equal $true ($text.Contains("Start-UpdateCheck`n    Start-ReleaseCards"))
    }

    Test-Case 'save discovery, single-pass import, legacy containers, and initial setup preservation (#113)' {
        function Get-TitleId { '1234ABCD' }
        . (Join-Path $Bin 'saves.ps1')
        # The file fixtures run without a live game or Windows CIM.
        function Get-CimInstance($ClassName, $Filter) {
            Assert-Equal 'Win32_Process' $ClassName
        }

        $saveTestRoot = Join-Path $temp 'saves-113'
        $stageDir = Join-Path $saveTestRoot 'stage'
        New-Item -ItemType Directory -Force $saveTestRoot, $stageDir | Out-Null

        # 1. Legacy un-hashed legacy container + alternate XUID + read-only file + sibling storage.
        $scid = '00000000-0000-0000-0000-00001234abcd'
        $otherPkg = Join-Path $saveTestRoot 'velo-legacy-pkg'
        $altConfig = Join-Path $otherPkg "data\1234ABCD\saves\0009000000009999\$scid"
        $slotDir = Join-Path $altConfig 'SARC0000'
        $profDir = Join-Path $altConfig 'SettingsProfileSettings'
        $storageDir = Join-Path $otherPkg 'data\1234ABCD\storage'
        New-Item -ItemType Directory -Force $slotDir, $profDir, $storageDir | Out-Null
        [IO.File]::WriteAllText((Join-Path $slotDir '.display'), 'Chapter 1')
        [IO.File]::WriteAllText((Join-Path $slotDir 'slot.bin'), 'save-bytes')
        [IO.File]::SetAttributes((Join-Path $slotDir 'slot.bin'), [IO.FileAttributes]::ReadOnly)
        [IO.File]::WriteAllText((Join-Path $profDir 'profile.bin'), 'brightness-configured')
        [IO.File]::WriteAllText((Join-Path $storageDir 'extra.dat'), 'storage-data')

        # 2. Empty default user dir beside a populated alternate user dir: Resolve-SaveSource skips empty!
        $emptyDefUser = Join-Path $otherPkg "data\1234ABCD\saves\0009000000000001\$scid"
        New-Item -ItemType Directory -Force $emptyDefUser | Out-Null

        Assert-Equal $true (Test-SaveContainerDir (Get-Item -LiteralPath $slotDir))
        Assert-Equal $true (Test-SaveContainerDir (Get-Item -LiteralPath $profDir))

        $resolved = Resolve-SaveSource $otherPkg $stageDir
        Assert-Equal $true ([bool]$resolved)
        Assert-Equal $true (Test-Path -LiteralPath (Join-Path $resolved "saves\0009000000000001\$scid\SARC0000\slot.bin"))

        # Fresh install import: succeeds on FIRST try, normalizes to 0009000000000001, KEEPS SettingsProfileSettings & storage, leaves settings.ini untouched.
        $freshInstall = Join-Path $saveTestRoot 'frontier-fresh'
        $freshSettings = Join-Path $freshInstall 'data\1234ABCD\settings.ini'
        New-Item -ItemType Directory -Force (Split-Path -Parent $freshSettings) | Out-Null
        [IO.File]::WriteAllText($freshSettings, "upscaler = dlss-rr`n")

        $res1 = @(Import-VeloSaves $freshInstall $resolved)
        Assert-Equal $true ($res1.Count -ge 1)
        Assert-Equal $true (Test-Path -LiteralPath (Join-Path $freshInstall "data\1234ABCD\saves\0009000000000001\$scid\SARC0000\slot.bin"))
        Assert-Equal $true (Test-Path -LiteralPath (Join-Path $freshInstall "data\1234ABCD\saves\0009000000000001\$scid\SettingsProfileSettings\profile.bin"))
        Assert-Equal $true (Test-Path -LiteralPath (Join-Path $freshInstall 'data\1234ABCD\storage\extra.dat'))
        Assert-Equal $false (Test-Path -LiteralPath (Join-Path $freshInstall 'data\1234ABCD\saves\saves'))
        Assert-Equal "upscaler = dlss-rr`n" ([IO.File]::ReadAllText($freshSettings))

        # Self-import is rejected cleanly.
        $selfErr = try { Import-VeloSaves $freshInstall (Join-Path $freshInstall 'data\1234ABCD'); '' } catch { $_.Exception.Message }
        Assert-Equal "that folder is already this install's saves" $selfErr

        # Existing install with its own SettingsProfileSettings preserves its own profile while importing new saves.
        $existingInstall = Join-Path $saveTestRoot 'frontier-existing'
        $localProf = Join-Path $existingInstall "data\1234ABCD\saves\0009000000000001\$scid\SettingsProfileSettings~1111111111111111"
        New-Item -ItemType Directory -Force $localProf | Out-Null
        [IO.File]::WriteAllText((Join-Path $localProf 'local.bin'), 'my-existing-profile')
        $res2 = @(Import-VeloSaves $existingInstall $resolved)
        Assert-Equal $true ($res2.Count -ge 1)
        Assert-Equal $true (Test-Path -LiteralPath (Join-Path $existingInstall "data\1234ABCD\saves\0009000000000001\$scid\SettingsProfileSettings~1111111111111111\local.bin"))
        Assert-Equal $false (Test-Path -LiteralPath (Join-Path $existingInstall "data\1234ABCD\saves\0009000000000001\$scid\SettingsProfileSettings\profile.bin"))
        Assert-Equal $true (Test-Path -LiteralPath (Join-Path $existingInstall "data\1234ABCD\saves\0009000000000001\$scid\SARC0000\slot.bin"))

        # Slot import into a fresh install also brings missing SettingsProfileSettings & storage.
        if ([IO.Path]::DirectorySeparatorChar -eq '\') {
            $slotInstall = Join-Path $saveTestRoot 'frontier-slot'
            New-Item -ItemType Directory -Force $slotInstall | Out-Null
            $slots = @(Get-SaveSlots (Join-Path $resolved 'saves'))
            Assert-Equal 1 $slots.Count
            $res3 = @(Import-VeloSaveSlots $slotInstall $resolved @($slots[0].Path))
            Assert-Equal $true ($res3.Count -ge 1)
            Assert-Equal $true (Test-Path -LiteralPath (Join-Path $slotInstall "data\1234ABCD\saves\0009000000000001\$scid\SARC0000\slot.bin"))
            Assert-Equal $true (Test-Path -LiteralPath (Join-Path $slotInstall "data\1234ABCD\saves\0009000000000001\$scid\SettingsProfileSettings\profile.bin"))
            Assert-Equal $true (Test-Path -LiteralPath (Join-Path $slotInstall 'data\1234ABCD\storage\extra.dat'))
        } else {
            Write-Host 'SKIP selective save import requires Windows path semantics'
        }

        # Find-VeloSaves discovers sibling package relative to $freshInstall.
        $found = @(Find-VeloSaves $freshInstall '')
        Assert-Equal $true (@($found | Where-Object { $_.Path -ieq (Join-Path $otherPkg 'data\1234ABCD') }).Count -ge 1)
    }

    Test-Case 'Custom launcher data_dir in launcher.ini is discovered and imports on the first pass (#113)' {
        function Get-TitleId { '1234ABCD' }
        . (Join-Path $Bin 'saves.ps1')
        function Get-CimInstance($ClassName, $Filter) { Assert-Equal 'Win32_Process' $ClassName }

        $fixture = Join-Path $temp 'configured-custom-113'
        $data = Join-Path $fixture 'other drive [saves]\data'
        $title = Join-Path $data $SaveTitle
        $profile = Join-Path $title "saves\$SaveUser\$SaveScid"
        $slot = Join-Path $profile 'SARC0000~1111111111111111\v1'
        $settings = Join-Path $profile 'SettingsProfileSettings~2222222222222222\v1'
        $frontier = Join-Path $fixture 'near\frontier'
        $local = Join-Path $fixture 'local'
        $customLauncherDir = Join-Path $local 'velo-launcher'
        New-Item -ItemType Directory -Force $slot, $settings, $frontier, $customLauncherDir | Out-Null
        [IO.File]::WriteAllText((Join-Path $slot '1'), 'career')
        [IO.File]::WriteAllText((Join-Path $settings '1'), 'brightness')
        $launcherIni = Join-Path $customLauncherDir 'launcher.ini'
        $iniContents = "cache_dir=must-ignore`ndata_dir=$($data.Replace('\', '\\'))`n"
        [IO.File]::WriteAllText($launcherIni, $iniContents)
        $oldLocal = $env:LOCALAPPDATA; $oldLauncher = $env:VELO_LAUNCHER_DIR
        try {
            $env:LOCALAPPDATA = $local
            [Environment]::SetEnvironmentVariable('VELO_LAUNCHER_DIR', $null)
            $detected = @(Find-VeloSaves $frontier '' | Where-Object Path -eq $title)
            Assert-Equal 1 $detected.Count
            Assert-Equal 'Custom launcher data folder' $detected[0].Build
            Assert-Equal 1 $detected[0].Count
            $null = Import-VeloSaves $frontier $detected[0].Path
            $imported = Join-Path $frontier "data\$SaveTitle\saves\$SaveUser\$SaveScid"
            Assert-Equal 'career' ([IO.File]::ReadAllText((Join-Path $imported 'SARC0000~1111111111111111\v1\1')))
            Assert-Equal 'brightness' ([IO.File]::ReadAllText((Join-Path $imported 'SettingsProfileSettings~2222222222222222\v1\1')))
            Assert-Equal $iniContents ([IO.File]::ReadAllText($launcherIni))

            $customLauncher = Join-Path $fixture 'custom launcher state'
            Move-Item -LiteralPath $customLauncherDir -Destination $customLauncher
            $env:VELO_LAUNCHER_DIR = $customLauncher
            Assert-Equal 1 @(Find-VeloSaves $frontier '' | Where-Object Path -eq $title).Count
        } finally {
            [Environment]::SetEnvironmentVariable('LOCALAPPDATA', $oldLocal)
            [Environment]::SetEnvironmentVariable('VELO_LAUNCHER_DIR', $oldLauncher)
        }
    }

    Test-Case 'launcher saves HDR on and off from the wizard and Display, then launch exports the saved choices' {
        foreach ($name in 'Get-Choice', 'Set-ChoiceValue', 'Read-Options', 'Write-Options', 'Get-LauncherOptionValues', 'Save-Choices', 'Write-LauncherState', 'Update-HdrGroup', 'Set-GroupVisible') {
            . (Get-TestFunction $launcher $name)
        }
        . (Get-TestFunction (Read-ScriptAst 'tracks.ps1') 'Get-InstallOptionNames')
        function Save-Keys {}
        function Save-Env {}
        function Set-SaveState($text, $bad) { if ($bad) { throw $text } }
        function Get-WizardNext { 'hdrtone' }
        function Show-WizardStep($step) { Assert-Equal 'hdrtone' $step }

        $Root = Join-Path $temp 'HDR [fresh install]'
        $binDir = Join-Path $Root 'bin'
        $null = New-Item -ItemType Directory -Force -Path $binDir
        Copy-Item -LiteralPath (Join-Path $Bin 'launch.ps1') -Destination $binDir
        $ini = Join-Path $Root 'options.ini'
        Copy-Item -LiteralPath $bundled -Destination $ini
        $state = Join-Path $Root 'launcher.ini'
        $gameIni = Get-GameSettingsPath $Root
        $gameChoices = [ordered]@{}
        $script:zoom = 1.0
        $choices = [ordered]@{
            _console = @{ Tag = ,@('Series X', 'x'); SelectedIndex = 0 }
            hdr = @{ Tag = @(@('SDR', 'off'), @('HDR10', 'on')); SelectedIndex = 0 }
            hdr_auto = @{ Tag = ,@('Leave Windows HDR', 'off'); SelectedIndex = 0 }
            hdr_paper_white = @{ Tag = ,@('250 nits', '250'); SelectedIndex = 0 }
            hdr_tonemap = @{ Tag = ,@('ACES', 'aces'); SelectedIndex = 0 }
            hdr_max_nits = @{ Tag = ,@('1000 nits', '1000'); SelectedIndex = 0 }
        }
        $hdrGroup = @(@{ Visible = $false })
        $hdrOffNote = @{ Visible = $true }
        $script:savedLauncherOptions = (Read-Options)
        $script:presetGameRows = $false
        $script:userSupersededPreset = $false
        $hdrEnv = @('VELO_HDR', 'VELO_HDR_AUTO', 'VELO_HDR_PAPER_WHITE', 'VELO_HDR_MAX_NITS', 'VELO_HDR_TONEMAP')
        try {
            $wizardClick = $launcher.Find({
                param($node)
                $node -is [ScriptBlockExpressionAst] -and $node.Extent.Text -like "{ Set-ChoiceValue 'hdr' 'on';*"
            }, $true)
            $click = $wizardClick.Extent.Text
            & ([scriptblock]::Create($click.Substring(1, $click.Length - 2)))
            Update-HdrGroup
            Assert-Equal $true $hdrGroup[0].Visible
            Assert-Equal $false $hdrOffNote.Visible
            Assert-Equal $true (Save-Choices)
            Assert-Equal $false (Test-Path -LiteralPath $gameIni)
            Assert-Equal 'on' (Read-Options)['hdr']
            Set-HdrEnvironment (Read-TestOptions $ini).Values
            Assert-Equal '1' $env:VELO_HDR
            Assert-Equal '0' $env:VELO_HDR_AUTO
            Assert-Equal '250' $env:VELO_HDR_PAPER_WHITE
            Assert-Equal '1000' $env:VELO_HDR_MAX_NITS
            Assert-Equal 'aces' $env:VELO_HDR_TONEMAP

            $choices['hdr'].SelectedIndex = 0
            Update-HdrGroup
            Assert-Equal $false $hdrGroup[0].Visible
            Assert-Equal $true $hdrOffNote.Visible
            Assert-Equal $true (Save-Choices)
            foreach ($name in $hdrEnv) { [Environment]::SetEnvironmentVariable($name, $null) }
            Set-HdrEnvironment (Read-TestOptions $ini).Values
            Assert-Equal $null $env:VELO_HDR

            $env:VELO_HDR = '1'
            $runtimeDefaults = @{}
            function Get-ChildItem { Get-Item Env:VELO_HDR }
            . (Get-TestStatement $launch '^Get-ChildItem env:VELO_\*')
            Set-HdrEnvironment (Read-TestOptions $ini).Values
            Assert-Equal '1' $env:VELO_HDR
            [IO.File]::WriteAllText($envIni, 'VELO_HDR = 0')
            Set-EnvIni $envIni
            Assert-Equal '0' $env:VELO_HDR
        } finally {
            foreach ($name in $hdrEnv) { [Environment]::SetEnvironmentVariable($name, $null) }
        }
    }

    Test-Case 'a first launcher settings edit and both preset shortcuts create settings.ini from an empty data tree' {
        foreach ($name in 'Get-GameChoice', 'Get-GameSettingsToWrite', 'Test-SupersedingGameEdit', 'Save-Choices') {
            . (Get-TestFunction $launcher $name)
        }
        function Save-Keys {}
        function Save-Env {}
        function Get-LauncherOptionValues { [ordered]@{} }
        function Write-LauncherState {}
        function Set-SaveState($text, $bad) { if ($bad) { throw $text } }
        $gameIni = Get-GameSettingsPath (Join-Path $temp 'fresh [GUI]')
        $gameChoices = [ordered]@{ borderless = @{ AccessibleName = 'default'; Tag = ,@('Borderless', 'on'); SelectedIndex = 0 } }
        $script:nonSupersedingGameKeys = @('borderless', 'language', 'vehicle_camera')
        $script:presetGameRows = $false
        $script:userSupersededPreset = $false
        Assert-Equal $false (Test-Path -LiteralPath (Split-Path -Parent $gameIni))
        Assert-Equal $true (Save-Choices)
        Assert-Equal 'on' ((Read-GameSettingsFile $gameIni) | Where-Object Key -eq 'borderless').Value
        Assert-Equal 'default' ((Read-GameSettingsFile $gameIni) | Where-Object Key -eq 'frame_rate').Value

        foreach ($name in 'Apply-LaunchProfileOptions', 'Read-PresetSnapshot', 'Resolve-PresetFile') {
            . (Get-TestFunction $launch $name)
        }
        foreach ($Define in $script:schema) { . $Define }
        $profileBlock = Get-TestStatement $launch '^if \(\$Profile\)'
        $bin = $Bin
        $here = $LauncherRoot
        $tool = $false
        $SeriesS = $false
        $startupProfile = @{ Source = 'explicit'; PersistAuto = $false }
        foreach ($profileCase in @(@('PS5 Pro', 'high'), @('High End PC', 'ultra'))) {
            $Profile, $shadow = $profileCase
            $gameIniPath = Get-GameSettingsPath (Join-Path $temp "fresh [$Profile]")
            $options = Read-TestOptions $bundled
            $opt = $options.Values; $fromIni = $options.Explicit
            Assert-Equal $false (Test-Path -LiteralPath (Split-Path -Parent $gameIniPath))
            . $profileBlock
            Assert-Equal $true (Test-Path -LiteralPath $gameIniPath -PathType Leaf)
            $rows = Read-GameSettingsFile $gameIniPath
            Assert-Equal $shadow ($rows | Where-Object Key -eq 'directional_shadow_quality').Value
            Assert-Equal 'unlimited' ($rows | Where-Object Key -eq 'frame_rate').Value
            Assert-Equal $true ((Get-ProfileMarker $gameIniPath).StartsWith("$Profile "))
        }
    }

    Test-Case 'HDR calibration sets VELO_HDR_SHOTS unconditionally and detects same-count shot changes (#94)' {
        $hdrStmt = Get-TestStatement $launch '^if \(-not \$env:VELO_HDR_SHOTS\)'
        $here = Join-Path $temp 'hdr-install'
        New-Item -ItemType Directory -Force (Join-Path $here 'hdrcalibration') | Out-Null
        try {
            [Environment]::SetEnvironmentVariable('VELO_HDR_SHOTS', $null)
            . $hdrStmt
            Assert-Equal (Join-Path $here 'hdrcalibration') $env:VELO_HDR_SHOTS

            # Pre-set shell VELO_HDR_SHOTS is preserved; env.ini overrides.
            $env:VELO_HDR_SHOTS = 'D:\custom-hdr'
            . $hdrStmt
            Assert-Equal 'D:\custom-hdr' $env:VELO_HDR_SHOTS
            [IO.File]::WriteAllText($envIni, 'VELO_HDR_SHOTS = E:\env-hdr')
            Set-EnvIni $envIni
            Assert-Equal 'E:\env-hdr' $env:VELO_HDR_SHOTS
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_HDR_SHOTS', $null)
        }

        $hdrAst = Read-ScriptAst 'hdrshots.ps1'
        . (Get-TestFunction $hdrAst 'Get-HdrShots')
        . (Get-TestFunction $hdrAst 'Get-HdrShotSignature')
        . (Get-TestFunction $hdrAst 'Test-HdrShotListChanged')
        $shotA = Join-Path $here 'hdrcalibration\hdr-100.lhdr'
        $shotB = Join-Path $here 'hdrcalibration\hdr-200.lhdr'
        [IO.File]::WriteAllText($shotA, 'aaa')
        $list1 = @(Get-HdrShots $here)
        Assert-Equal 1 $list1.Count
        Assert-Equal $false (Test-HdrShotListChanged $list1 @(Get-HdrShots $here))
        # Same-count replacement (delete A, write B) MUST be detected as changed!
        Remove-Item -LiteralPath $shotA -Force
        [IO.File]::WriteAllText($shotB, 'bbbb')
        $list2 = @(Get-HdrShots $here)
        Assert-Equal 1 $list2.Count
        Assert-Equal $true (Test-HdrShotListChanged $list1 $list2)

        Assert-Equal $true ($launcher.Extent.Text.Contains('$wzHdrRefreshBtn'))
        Assert-Equal $true ($launcher.Extent.Text.Contains('Test-HdrShotListChanged'))
    }

    Test-Case 'visual presets preserve vignette/effects (#76) and launcher.cmd protects on-disk High End PC (#45)' {
        $script:visualPresetLauncherKeys = @(
            'vignette', 'aim_vignette', 'depth_of_field', 'weather_fix', 'rain_fix', 'hair_tile_shadows', 'aniso_16',
            'rt_ultra', 'rt_experimental', 'rt_q3_probes', 'rr_rt_blend', 'dlss_preset',
            'stream_pool_12g', 'ui_half', 'lumasharpen', 'vibrance', 'lens_flare', 'letterbox',
            'dark_edges', 'screen_overlay'
        )
        . (Get-TestFunction $launcher 'Build-VisualPresetLines')
        $lVals = [ordered]@{ vignette = 'off'; depth_of_field = 'off'; weather_fix = 'on'; rain_fix = 'on'; rt_ultra = 'crisp' }
        $gVals = [ordered]@{ upscaler = 'dlss-rr'; resolution = '3840x2160'; quality_preset = 'ultra'; water_quality = 'high' }
        $lines = Build-VisualPresetLines 'my-visual' $lVals $gVals @('resolution') @('quality_preset') ([datetime]::new(2026, 12, 15, 10, 0, 0))
        Assert-Equal $true ($lines -contains 'game.* = default')
        Assert-Equal $true ($lines -contains 'launcher.vignette = off')
        Assert-Equal $true ($lines -contains 'launcher.depth_of_field = off')
        Assert-Equal $true ($lines -contains 'launcher.weather_fix = on')
        Assert-Equal $true ($lines -contains 'launcher.rain_fix = on')
        Assert-Equal $true ($launch.Extent.Text.Contains("'VELO_WEATHER_FIX'"))
        Assert-Equal $true ($launch.Extent.Text.Contains("'VELO_RAIN_FIX'"))
        Assert-Equal $true ($launch.Extent.Text.Contains("if (`$opt['weather_fix'] -eq 'off')"))
        Assert-Equal $true ($launch.Extent.Text.Contains("if (`$opt['rain_fix'] -eq 'off')"))
        Assert-Equal $true ($lines -contains 'launcher.rt_ultra = crisp')
        Assert-Equal $true ($lines -contains 'upscaler = dlss-rr')
        Assert-Equal $true ($lines -contains 'water_quality = high')
        Assert-Equal $false ($lines -contains 'resolution = 3840x2160')
        Assert-Equal $false ($lines -contains 'quality_preset = ultra')

        # $lp and $vp both reset SelectedIndex = 0 so re-picking the same preset after Reset always fires.
        Assert-Equal $true ($launcher.Extent.Text.Contains('$vp.SelectedIndex = 0'))
        Assert-Equal $true ($launcher.Extent.Text.Contains('$lp.SelectedIndex = 0'))

        # #45: existing High End PC profile on disk bypasses first-run setup wizard and suppresses TopEndOffer overwrite.
        . (Get-TestFunction $launcher 'Get-InitialWizardStep')
        . (Get-TestFunction $launcher 'Test-ShouldOfferTopEndTest')
        Assert-Equal 'folder' (Get-InitialWizardStep $false $true)
        Assert-Equal 'saves' (Get-InitialWizardStep $true $false)
        Assert-Equal 'home' (Get-InitialWizardStep $true $true)
        Assert-Equal $false (Test-ShouldOfferTopEndTest $true $false 'High End PC 1234567890abcdef')
        Assert-Equal $false (Test-ShouldOfferTopEndTest $true $true '')
        Assert-Equal $false (Test-ShouldOfferTopEndTest $false $false '')
        Assert-Equal $true (Test-ShouldOfferTopEndTest $true $false '')
    }

    Test-Case 'MFG drop-ins preserve explicit DLSS at 3x and 4x on RTX 30 and RTX 40' {
        $root = Join-Path $temp 'mfg-drop-in'
        $binDir = Join-Path $root 'bin'
        $fgIni = Join-Path $temp 'mfg-drop-in.ini'
        $options = (Read-TestOptions $bundled).Values
        $emptyOverrides = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
        $dlls = @((Join-Path $binDir 'winmm.dll'))
        foreach ($parent in $root, $binDir) {
            foreach ($name in 'winmm.dll', 'MFGUnlocker.dll') { $dlls += Join-Path (Join-Path $parent 'mfg') $name }
        }
        try {
            $runtime = Join-Path $binDir 'streamline'
            $null = New-Item -ItemType Directory -Force -Path $runtime
            foreach ($file in 'sl.interposer.dll', 'sl.common.dll', 'sl.dlss_g.dll', 'sl.reflex.dll', 'sl.pcl.dll') {
                [IO.File]::WriteAllText((Join-Path $runtime $file), '')
            }
            foreach ($dll in $dlls) {
                $null = New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dll)
                [IO.File]::WriteAllText($dll, '')
                foreach ($gpuName in 'NVIDIA GeForce RTX 3090', 'NVIDIA GeForce RTX 4070 SUPER') {
                    foreach ($multiplier in '3x', '4x') {
                        Remove-Item Env:VELO_MFG_UNLOCKER, Env:VELO_FRAME_GENERATOR, Env:VELO_FG_BACKEND -ErrorAction SilentlyContinue
                        [IO.File]::WriteAllLines($fgIni, @("frame_generation = $multiplier", 'frame_generator = dlss'))
                        Assert-Equal $true (Test-MfgUnlockerAvailable $gpuName $binDir)
                        Set-ControllerAndMfgEnvironment $options
                        Set-FrameGenerationEnvironment $options $fgIni $binDir $gpuName $false $emptyOverrides
                        Assert-Equal '1' $env:VELO_MFG_UNLOCKER
                        Assert-Equal $null $env:VELO_FRAME_GENERATOR
                        Assert-Equal 'dlss' (Get-GameFrameGenSettings $fgIni).FrameGenerator
                        Assert-Equal $multiplier (Get-GameFrameGenSettings $fgIni).FrameGeneration

                        # On RTX 30, the unlocked automatic choice also bypasses the fallback.
                        [IO.File]::WriteAllLines($fgIni, @("frame_generation = $multiplier", 'frame_generator = default'))
                        Set-FrameGenerationEnvironment $options $fgIni $binDir $gpuName $false $emptyOverrides
                        Assert-Equal $null $env:VELO_FRAME_GENERATOR
                    }
                }
                Remove-Item -LiteralPath $dll
            }

            $options['mfg_unlocker'] = 'off'
            [IO.File]::WriteAllText((Join-Path $binDir 'winmm.dll'), '')
            Set-ControllerAndMfgEnvironment $options
            Assert-Equal '0' $env:VELO_MFG_UNLOCKER
            Set-FrameGenerationEnvironment $options $fgIni $binDir 'NVIDIA GeForce RTX 3090' $false $emptyOverrides
            Assert-Equal 'mvfg' $env:VELO_FRAME_GENERATOR
            Remove-Item Env:VELO_FRAME_GENERATOR
            $options['mfg_unlocker'] = 'on'
            Set-ControllerAndMfgEnvironment $options
            Set-FrameGenerationEnvironment $options $fgIni $binDir 'NVIDIA GeForce RTX 3090' $false $emptyOverrides
            Assert-Equal $null $env:VELO_FRAME_GENERATOR
        } finally {
            Remove-Item Env:VELO_MFG_UNLOCKER, Env:VELO_FG_BACKEND, Env:VELO_FRAME_GENERATOR -ErrorAction SilentlyContinue
        }
    }

    Test-Case 'MFG conflict requires a selected DLL and a separate bin winmm proxy' {
        $root = Join-Path $temp 'mfg-conflict'
        $binDir = Join-Path $root 'bin'
        $dedicatedDir = Join-Path $binDir 'mfg'
        $fallbackDir = Join-Path $root 'mfg'
        $null = New-Item -ItemType Directory -Force -Path $dedicatedDir, $fallbackDir
        $proxy = Join-Path $binDir 'winmm.dll'
        $dll = Join-Path $dedicatedDir 'MFGUnlocker.dll'
        $fallback = Join-Path $fallbackDir 'winmm.dll'
        $savedLocalAppData = $env:LOCALAPPDATA
        $env:LOCALAPPDATA = Join-Path $root 'LocalAppData'
        try {
            [IO.File]::WriteAllText($proxy, '')
            Assert-Equal $proxy (Find-MfgUnlockerDll $binDir)
            Assert-Equal $null (Get-MfgUnlockerConflict $binDir (Find-MfgUnlockerDll $binDir))
            [IO.File]::WriteAllText($dll, '')
            Assert-Equal $dll (Find-MfgUnlockerDll $binDir)
            Assert-Equal $true ([bool](Get-MfgUnlockerConflict $binDir (Find-MfgUnlockerDll $binDir)))
            $sameProxy = Join-Path $dedicatedDir '..\winmm.dll'
            Assert-Equal $null (Get-MfgUnlockerConflict $binDir (Find-MfgUnlockerDll $binDir $sameProxy))
            Assert-Equal $null (Find-MfgUnlockerDll $binDir (Join-Path $root 'missing.dll'))
            Remove-Item -LiteralPath $proxy
            [IO.File]::WriteAllText($fallback, '')
            Assert-Equal $dll (Find-MfgUnlockerDll $binDir)
            Assert-Equal $null (Get-MfgUnlockerConflict $binDir $dll)
            Remove-Item -LiteralPath $dll, $fallback
            Assert-Equal $null (Find-MfgUnlockerDll $binDir)
        } finally {
            $env:LOCALAPPDATA = $savedLocalAppData
        }
    }

    Test-Case 'the wizard unlock keeps an existing generator and multiplier' {
        . (Get-TestFunction $launcher 'Enable-WizardMfgUnlocker')
        . (Get-TestFunction $launcher 'Get-FgValue')
        $choices = [ordered]@{ mfg_unlocker = 'auto'; streamline = 'off' }
        $values = @{ frame_generator = 'dlss'; frame_generation = '4x' }
        $gameChoices = [ordered]@{ frame_generator = $null; frame_generation = @{ Tag = @(@('Off', 'off'), @('2x', '2x'), @('4x', '4x')) } }
        function Get-GameValue($key) { $values[$key] }
        function Set-GameChoice($key, $value) { $values[$key] = $value }
        function Set-ChoiceValue($key, $value) { $choices[$key] = $value }
        Enable-WizardMfgUnlocker
        Assert-Equal 'on' $choices['mfg_unlocker']
        Assert-Equal 'on' $choices['streamline']
        Assert-Equal 'dlss' $values['frame_generator']
        Assert-Equal '4x' $values['frame_generation']
        $values['frame_generator'] = 'skodar'
        $values['frame_generation'] = '3x'
        Enable-WizardMfgUnlocker
        Assert-Equal 'skodar' $values['frame_generator']
        Assert-Equal '3x' $values['frame_generation']
        $values['frame_generator'] = 'default'
        $values['frame_generation'] = 'off'
        Enable-WizardMfgUnlocker
        Assert-Equal 'dlss' $values['frame_generator']
        Assert-Equal '2x' $values['frame_generation']
    }

    Test-Case 'Developer Mode is read-only and the notice requires enabled FG and a known off state' {
        Assert-Equal $true (Get-WindowsDeveloperMode $true { @{ AllowDevelopmentWithoutDevLicense = 1 } })
        Assert-Equal $false (Get-WindowsDeveloperMode $true { @{ AllowDevelopmentWithoutDevLicense = 0 } })
        Assert-Equal $false (Get-WindowsDeveloperMode $true { @{} })
        Assert-Equal $null (Get-WindowsDeveloperMode $true { throw 'read denied' })
        Assert-Equal $null (Get-WindowsDeveloperMode $false { 1 })
        foreach ($multiplier in '', 'default', 'off', '1x') { Assert-Equal $false (Test-FrameGenerationEnabled $multiplier) }
        Assert-Equal $true (Test-FrameGenerationEnabled '4x')
        Assert-Equal $true (Test-FrameGenerationEnabled 'off' '3')
        function Get-WindowsDeveloperMode { $state }
        foreach ($state in $true, $null) { Assert-Equal $null (Get-DeveloperModeNotice $true) }
        $state = $false
        Assert-Equal $null (Get-DeveloperModeNotice $false)
        Assert-Equal $true ((Get-DeveloperModeNotice $true) -like '*Developer Mode is off*')
        Assert-Equal $true ($launcher.Extent.Text.Contains("Start-Process 'ms-settings:developers'"))
        Assert-Equal $true ($launch.Extent.Text.Contains('Open ms-settings:developers.'))
    }

    Test-Case 'the frame generation guard honors the final env.ini and shell choices' {
        $fgIni = Join-Path $temp 'fg-env-settings.ini'
        [IO.File]::WriteAllLines($fgIni, @('frame_generation = 4x', 'frame_generator = default'))
        $options = (Read-TestOptions $bundled).Values
        $rtx = 'NVIDIA GeForce RTX 3080'
        $mfgDll = Join-Path $temp 'custom-MFGUnlocker.dll'
        [IO.File]::WriteAllText($mfgDll, '')
        $cases = @(
            @{ Lines = @('VELO_MFG_UNLOCKER = 0', 'VELO_MFG_UNLOCKER = true # enable'); Expected = $null },
            @{ Lines = @('VELO_MFG_UNLOCKER = true', 'VELO_MFG_UNLOCKER = off'); Expected = 'mvfg' },
            @{ Lines = @('VELO_MFG_UNLOCKER = true', 'VELO_MFG_UNLOCKER ='); Expected = 'mvfg' },
            @{ Lines = @("VELO_MFG_UNLOCKER_DLL = $mfgDll"); Expected = $null },
            @{ Lines = @('VELO_FRAME_GENERATOR = fsr'); Expected = 'fsr' },
            @{ Lines = @('VELO_FRAME_GENERATOR = dlss', 'VELO_FRAME_GENERATOR ='); Expected = $null }
        )
        try {
            foreach ($case in $cases) {
                Remove-Item Env:VELO_MFG_UNLOCKER, Env:VELO_MFG_UNLOCKER_DLL, Env:VELO_FRAME_GENERATOR, Env:VELO_FG_BACKEND -ErrorAction SilentlyContinue
                $overrides = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
                [IO.File]::WriteAllLines($envIni, [string[]]$case.Lines)
                Set-EnvIni $envIni $overrides
                Set-FrameGenerationEnvironment $options $fgIni $temp $rtx $false $overrides
                Assert-Equal $case.Expected $env:VELO_FRAME_GENERATOR
            }
            $env:VELO_MFG_UNLOCKER = 'on'
            $env:VELO_MFG_UNLOCKER_DLL = $mfgDll
            $env:VELO_FRAME_GENERATOR = 'skodar'
            $runtimeDefaults = @{}
            function Get-ChildItem { Get-Item Env:VELO_MFG_UNLOCKER, Env:VELO_MFG_UNLOCKER_DLL, Env:VELO_FRAME_GENERATOR }
            . (Get-TestStatement $launch '^Get-ChildItem env:VELO_\*')
            Assert-Equal 'on' $env:VELO_MFG_UNLOCKER
            Assert-Equal $mfgDll $env:VELO_MFG_UNLOCKER_DLL
            Assert-Equal 'skodar' $env:VELO_FRAME_GENERATOR
        } finally {
            Remove-Item Env:VELO_MFG_UNLOCKER, Env:VELO_MFG_UNLOCKER_DLL, Env:VELO_FRAME_GENERATOR, Env:VELO_FG_BACKEND -ErrorAction SilentlyContinue
        }
    }

    Test-Case 'mixed-case Frame Warp opt-ins select native FG and disable XeSS FG' {
        $fgIni = Join-Path $temp 'warp-case-settings.ini'
        [IO.File]::WriteAllLines($fgIni, @('frame_generation = 3x', 'frame_generator = dlss'))
        $options = (Read-TestOptions $bundled).Values
        try {
            foreach ($value in 'On', 'TRUE') {
                Remove-Item Env:VELO_FG_BACKEND, Env:VELO_XESS_FG -ErrorAction SilentlyContinue
                $overrides = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
                [IO.File]::WriteAllText($envIni, "VELO_FRAME_WARP = $value")
                Set-EnvIni $envIni $overrides
                Set-FrameGenerationEnvironment $options $fgIni $temp 'NVIDIA GeForce RTX 4090' $true $overrides
                Assert-Equal 'native' $env:VELO_FG_BACKEND
                Assert-Equal 'off' $env:VELO_XESS_FG
            }
        } finally {
            Remove-Item Env:VELO_FRAME_WARP, Env:VELO_FG_BACKEND, Env:VELO_XESS_FG -ErrorAction SilentlyContinue
        }
    }

    Test-Case 'relative settings locks resolve against the PowerShell location' {
        Push-Location $temp
        try {
            $absolute = Join-Path (Join-Path $temp 'new-settings') 'settings.ini'
            $result = Invoke-WithGameSettingsLock (Join-Path 'new-settings' 'settings.ini') {
                Assert-Equal $true ([IO.File]::Exists("$absolute.lock"))
                Invoke-WithGameSettingsLock $absolute { 'reentrant' } 0
            }
            Assert-Equal 'reentrant' $result
        } finally {
            Pop-Location
        }
    }

    Test-Case 'Skodar with MFG uses its own Streamline path with Reflex 2 off' {
        $fgIni = Join-Path $temp 'skodar-settings.ini'
        [IO.File]::WriteAllLines($fgIni, @('frame_generation = 3x', 'frame_generator = dlss', 'frame_generator = Skodar ; user choice'))
        $options = (Read-TestOptions $bundled).Values
        $rtx = 'NVIDIA GeForce RTX 4070 SUPER'
        $binDir = Join-Path $temp 'skodar-bin'
        $streamlineDir = Join-Path $binDir 'streamline'
        $null = New-Item -ItemType Directory -Force -Path $streamlineDir
        try {
            [IO.File]::WriteAllLines($envIni, @('VELO_MFG_UNLOCKER = on', 'VELO_FRAME_WARP = off'))
            $overrides = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
            Set-EnvIni $envIni $overrides
            Set-FrameGenerationEnvironment $options $fgIni $binDir $rtx $false $overrides
            Assert-Equal $null $env:VELO_FG_BACKEND
            foreach ($file in 'sl.interposer.dll', 'sl.common.dll', 'sl.dlss_g.dll', 'sl.reflex.dll', 'sl.pcl.dll') {
                [IO.File]::WriteAllText((Join-Path $streamlineDir $file), '')
            }
            Set-FrameGenerationEnvironment $options $fgIni $binDir $rtx $false $overrides
            Assert-Equal 'native' $env:VELO_FG_BACKEND
            Assert-Equal 'off' $env:VELO_FRAME_WARP
            Assert-Equal $null $env:VELO_FRAME_GENERATOR

            [IO.File]::WriteAllText($fgIni, 'frame_generator = dlss')
            [IO.File]::WriteAllText($envIni, 'VELO_FRAME_GENERATOR = skodar')
            Remove-Item Env:VELO_FG_BACKEND
            Set-EnvIni $envIni $overrides
            Set-FrameGenerationEnvironment $options $fgIni $binDir $rtx $false $overrides
            Assert-Equal 'native' $env:VELO_FG_BACKEND
            Assert-Equal 'skodar' $env:VELO_FRAME_GENERATOR

            [IO.File]::WriteAllText($envIni, 'VELO_FG_BACKEND =')
            Set-EnvIni $envIni $overrides
            Set-FrameGenerationEnvironment $options $fgIni $binDir $rtx $false $overrides
            Assert-Equal $null $env:VELO_FG_BACKEND
            Assert-Equal '' (Resolve-FrameGeneratorGuard 'NVIDIA GeForce RTX 3080' '4x' 'skodar' '')
            Assert-Equal $true ($launcher.Extent.Text.Contains("(Get-GameChoice 'frame_generator') -ne 'skodar'"))
        } finally {
            Remove-Item Env:VELO_MFG_UNLOCKER, Env:VELO_FRAME_WARP, Env:VELO_FRAME_GENERATOR, Env:VELO_FG_BACKEND -ErrorAction SilentlyContinue
        }
    }

    Test-Case 'VELO_RECOMP defaults to 0 and the shell reset preserves recomp and spin-fix overrides (#100)' {
        $recompStmt = Get-TestStatement $launch '^if \(-not \$env:VELO_RECOMP\)'
        try {
            [Environment]::SetEnvironmentVariable('VELO_RECOMP', $null)
            . $recompStmt
            Assert-Equal '0' $env:VELO_RECOMP

            $env:VELO_RECOMP = '1'
            $env:VELO_TTAS_SPINFIX = '0'
            . (Get-TestStatement $launch '^\$runtimeDefaults =')
            $reset = Get-TestStatement $launch '^Get-ChildItem env:VELO_\*'
            function Get-ChildItem { Get-Item env:VELO_RECOMP, env:VELO_TTAS_SPINFIX }
            . $reset
            . $recompStmt
            Assert-Equal '1' $env:VELO_RECOMP
            Assert-Equal '0' $env:VELO_TTAS_SPINFIX

            Assert-Equal $true ($launch.Extent.Text.IndexOf($recompStmt.ToString()) -lt $launch.Extent.Text.IndexOf('Set-EnvIni (Join-Path'))
            [IO.File]::WriteAllText($envIni, 'VELO_RECOMP = 2')
            Set-EnvIni $envIni
            Assert-Equal '2' $env:VELO_RECOMP
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_RECOMP', $null)
            [Environment]::SetEnvironmentVariable('VELO_TTAS_SPINFIX', $null)
        }
    }

    Test-Case 'launcher $heldGame unclamps directional_shadow_quality and shadow_soft_shadows while holding rt_directional_shadows at Low (#116)' {
        $heldStmt = Get-TestStatement $launcher '^\$heldGame ='
        . $heldStmt
        Assert-Equal $false ($heldGame.ContainsKey('directional_shadow_quality'))
        Assert-Equal $false ($heldGame.ContainsKey('shadow_soft_shadows'))
        Assert-Equal $true ($heldGame.ContainsKey('rt_directional_shadows'))
        Assert-Equal 'low' $heldGame['rt_directional_shadows'][0]
        Assert-Equal 'VELO_RT_SUN_ABOVE_LOW' $heldGame['rt_directional_shadows'][1]
        Assert-Equal $false ($launcher.Extent.Text.Contains("elseif (`$r.Key -eq 'shadow_soft_shadows'"))
    }

    Test-Case 'saves.ps1 left-pads an 8-hex title ID to a 12-hex SCID final GUID group' {
        function Get-TitleId { '1A2B3C4D' }
        . (Join-Path $Bin 'saves.ps1')
        Assert-Equal '1A2B3C4D' $SaveTitle
        Assert-Equal '00000000-0000-0000-0000-00001a2b3c4d' $SaveScid
    }

    Test-Case 'VELO_TEXTURE_BIAS defaults to auto while preserving shell and env.ini overrides' {
        $biasStmt = Get-TestStatement $launch '^if \(-not \$env:VELO_TEXTURE_BIAS\)'
        try {
            [Environment]::SetEnvironmentVariable('VELO_TEXTURE_BIAS', $null)
            . $biasStmt
            Assert-Equal 'auto' $env:VELO_TEXTURE_BIAS

            $env:VELO_TEXTURE_BIAS = '0'
            . (Get-TestStatement $launch '^\$runtimeDefaults =')
            $reset = Get-TestStatement $launch '^Get-ChildItem env:VELO_\*'
            function Get-ChildItem { Get-Item env:VELO_TEXTURE_BIAS }
            . $reset
            . $biasStmt
            Assert-Equal '0' $env:VELO_TEXTURE_BIAS

            Assert-Equal $true ($launch.Extent.Text.IndexOf($biasStmt.ToString()) -lt $launch.Extent.Text.IndexOf('Set-EnvIni (Join-Path'))
            [Environment]::SetEnvironmentVariable('VELO_TEXTURE_BIAS', $null)
            . $biasStmt
            Assert-Equal 'auto' $env:VELO_TEXTURE_BIAS
            [IO.File]::WriteAllText($envIni, 'VELO_TEXTURE_BIAS = 0')
            Set-EnvIni $envIni
            Assert-Equal '0' $env:VELO_TEXTURE_BIAS
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_TEXTURE_BIAS', $null)
        }
    }

    Test-Case 'Set-TopEndTest keeps rt_experimental off and Invoke-TopEndOffer/RT notes match' {
        . (Get-TestFunction $launcher 'Set-TopEndTest')
        . (Get-TestFunction $launcher 'Update-RtSafe')
        . (Get-TestFunction $launcher 'Update-WizardRtNote')

        $choiceValues = @{ rt_experimental = 'on'; rt_ultra = 'off' }
        $gameValues = @{}
        $choices = [ordered]@{ rt_experimental = $true; rt_ultra = $true }
        $gameChoices = [ordered]@{
            quality_preset = $true
            volumetrics_raymarch_resolution_unclamped = $true
            rt_preset = $true
            upscaler = $true
            upscaler_mode = $true
            frame_generator = $true
            frame_generation = $true
        }
        $saveState = @{ Saves = 0 }
        function Set-ChoiceValue([string]$key, [string]$v) { $choiceValues[$key] = $v }
        function Set-GameChoice([string]$key, [string]$v) { $gameValues[$key] = $v }
        function Request-Save { $saveState.Saves++ }
        function Sync-MakerPicks { }
        function Update-Ultra { }

        Set-TopEndTest
        Assert-Equal 'off' $choiceValues['rt_experimental']
        Assert-Equal 'max' $choiceValues['rt_ultra']
        Assert-Equal 'ultra' $gameValues['quality_preset']
        Assert-Equal 'on' $gameValues['volumetrics_raymarch_resolution_unclamped']
        Assert-Equal 'ultra' $gameValues['rt_preset']
        Assert-Equal 'dlss' $gameValues['upscaler']
        Assert-Equal 'balanced' $gameValues['upscaler_mode']
        Assert-Equal 'default' $gameValues['frame_generator']
        Assert-Equal '2x' $gameValues['frame_generation']
        Assert-Equal 1 $saveState.Saves

        $offerAst = $launcher.Find({ param($node) $node -is [FunctionDefinitionAst] -and $node.Name -eq 'Invoke-TopEndOffer' }, $false)
        Assert-Equal $true ($null -ne $offerAst)
        Assert-Equal $false ($offerAst.Extent.Text -imatch 'Experimental ray tracing')
        Assert-Equal $true ($offerAst.Extent.Text.Contains('all ray tracing at Ultra, with RT tuning Max'))
        Assert-Equal 0 ([regex]::Matches($launcher.Extent.Text, 'Set-ChoiceValue\s+[''"]rt_experimental[''"]\s+[''"](?:on|default)[''"]', [System.Text.RegularExpressions.RegexOptions]::IgnoreCase).Count)

        $rtSafe = [pscustomobject]@{ Text = '' }
        $currentRtExp = 'on'
        function Get-Choice([string]$key) { if ($key -eq 'rt_experimental') { return $currentRtExp }; '' }
        Update-RtSafe
        Assert-Equal $false ($rtSafe.Text -imatch 'every ray-tracing setting is safe')
        Assert-Equal $true ($rtSafe.Text -imatch 'opt-in')
        Assert-Equal $true ($rtSafe.Text -imatch 'interior mirrors')

        $currentRtExp = 'default'
        Update-RtSafe
        Assert-Equal $true ($rtSafe.Text -imatch 'Auto')
        Assert-Equal $true ($rtSafe.Text -imatch 'interior mirrors')

        $currentRtExp = 'off'
        Update-RtSafe
        Assert-Equal $true ($rtSafe.Text -imatch 'opt-in')
        Assert-Equal $true ($rtSafe.Text -imatch 'interior mirrors')

        $wzRtUltra = [pscustomobject]@{ Checked = $true }
        $wzRtNote = [pscustomobject]@{ Text = '' }
        Update-WizardRtNote
        Assert-Equal $false ($wzRtNote.Text -imatch 'Every ray-tracing option is safe')
        Assert-Equal $true ($wzRtNote.Text -imatch 'opt-in')
        Assert-Equal $true ($wzRtNote.Text -imatch 'interior mirrors')

        $wzRtUltra.Checked = $false
        Update-WizardRtNote
        Assert-Equal $true ($wzRtNote.Text -imatch 'global illumination Ultra runs as High')
    }

    Test-Case 'shell reset preserves explicit VELO_SHADER_REPLACE and defaults unset to off' {
        $shaderStmt = Get-TestStatement $launch '^if \(-not \$env:VELO_SHADER_REPLACE\)'
        $opt = @{ shadow_forms = 'default'; shader_replace = 'off' }
        try {
            [Environment]::SetEnvironmentVariable('VELO_SHADER_REPLACE', $null)
            . $shaderStmt
            Assert-Equal 'off' $env:VELO_SHADER_REPLACE

            $env:VELO_SHADER_REPLACE = 'C:\custom-shaders'
            . (Get-TestStatement $launch '^\$runtimeDefaults =')
            $reset = Get-TestStatement $launch '^Get-ChildItem env:VELO_\*'
            function Get-ChildItem { Get-Item env:VELO_SHADER_REPLACE }
            . $reset
            . $shaderStmt
            Assert-Equal 'C:\custom-shaders' $env:VELO_SHADER_REPLACE
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_SHADER_REPLACE', $null)
        }
    }

    Test-Case 'launcher.ps1 has no dangling $artList reference on first-boot startup' {
        $launcherPath = Join-Path $PSScriptRoot '..\bin\launcher.ps1'
        $content = Get-Content -LiteralPath $launcherPath -Raw
        Assert-Equal $false ($content -match '\$artList\b')
        $tokens = $null; $errors = $null
        [void][System.Management.Automation.Language.Parser]::ParseFile($launcherPath, [ref]$tokens, [ref]$errors)
        Assert-Equal 0 $errors.Count
    }

    Test-Case 'Resolve-ProcessorTopology and Resolve-SubrenderWorkers size hybrid CPUs by P-cores while preserving AMD uniform CPUs' {
        . (Get-TestFunction $launch 'Resolve-ProcessorTopology')
        . (Get-TestFunction $launch 'Resolve-SubrenderWorkers')

        function New-CoreDescriptors([int]$PCores, [int]$PSmt, [int]$ECores) {
            $isHybrid = ($ECores -gt 0)
            $pClass = if ($isHybrid) { 1L } else { 0L }
            $list = [System.Collections.Generic.List[long]]::new()
            for ($i = 0; $i -lt $PCores; $i++) { $list.Add(($pClass -shl 32) -bor [long]$PSmt) }
            for ($i = 0; $i -lt $ECores; $i++) { $list.Add(1L) }
            return $list.ToArray()
        }

        foreach ($cpu in @(
            @{ Model = 'i5-12600K';         PCores = 6; PSmt = 2; ECores = 4;  LPs = 16; Hybrid = $true;  Workers = '5' },
            @{ Model = 'i5-14600KF';        PCores = 6; PSmt = 2; ECores = 8;  LPs = 20; Hybrid = $true;  Workers = '5' },
            @{ Model = 'Core Ultra 9 185H'; PCores = 6; PSmt = 2; ECores = 10; LPs = 22; Hybrid = $true;  Workers = '5' },
            @{ Model = 'Core Ultra 9 285H'; PCores = 6; PSmt = 1; ECores = 10; LPs = 16; Hybrid = $true;  Workers = '5' },
            @{ Model = 'Core Ultra 9 285K'; PCores = 8; PSmt = 1; ECores = 16; LPs = 24; Hybrid = $true;  Workers = '6' },
            @{ Model = 'i9-14900K';         PCores = 8; PSmt = 2; ECores = 16; LPs = 32; Hybrid = $true;  Workers = '8' },
            @{ Model = 'Ryzen 7 9800X3D';   PCores = 8; PSmt = 2; ECores = 0;  LPs = 16; Hybrid = $false; Workers = '8' },
            @{ Model = 'Ryzen 5 5600X';     PCores = 6; PSmt = 2; ECores = 0;  LPs = 12; Hybrid = $false; Workers = '5' }
        )) {
            $topo = Resolve-ProcessorTopology (New-CoreDescriptors $cpu.PCores $cpu.PSmt $cpu.ECores)
            Assert-Equal $cpu.Hybrid $topo.IsHybrid
            Assert-Equal $cpu.PCores $topo.PCores
            Assert-Equal ($cpu.PCores * $cpu.PSmt) $topo.PLps
            Assert-Equal "$($cpu.Model) $($cpu.Workers)" "$($cpu.Model) $(Resolve-SubrenderWorkers $cpu.LPs 'on' $topo.PCores $topo.PLps $topo.IsHybrid)"
            Assert-Equal '8' (Resolve-SubrenderWorkers $cpu.LPs 'off' $topo.PCores $topo.PLps $topo.IsHybrid)
        }
    }

    Test-Case 'launch.ps1 defers VELO_TTAS_SPIN_CAP default to the engine and preserves shell overrides' {
        $content = $launch.Extent.Text
        Assert-Equal $false ($content -match '(?m)^\$env:VELO_TTAS_SPIN_CAP\s*=')
        $prev = [Environment]::GetEnvironmentVariable('VELO_TTAS_SPIN_CAP')
        try {
            $env:VELO_TTAS_SPIN_CAP = '768'
            . (Get-TestStatement $launch '^\$runtimeDefaults =')
            $reset = Get-TestStatement $launch '^Get-ChildItem env:VELO_\*'
            function Get-ChildItem { Get-Item env:VELO_TTAS_SPIN_CAP }
            . $reset
            Assert-Equal '768' $env:VELO_TTAS_SPIN_CAP
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_TTAS_SPIN_CAP', $prev)
        }
    }

    Test-Case 'diag VELO_GPU_TIMING treats 0/off/false/no as off like host.rs' {
        . (Get-TestFunction $launch 'Test-GpuTimingEnabled')
        $stmt = Get-TestStatement $launch '^if \(\$Build -eq ''diag'' -and \(Test-GpuTimingEnabled'
        foreach ($off in @($null, '', '  	', '0', 'off', 'OFF', 'false', 'FALSE', 'no', 'No', ' 0 ')) {
            Assert-Equal $false (Test-GpuTimingEnabled $off)
        }
        foreach ($on in @('1', 'on', 'true', 'yes', '2', 'top', '00', 'offline')) {
            Assert-Equal $true (Test-GpuTimingEnabled $on)
        }
        $prevTiming = $env:VELO_GPU_TIMING
        $prevBatch = $env:VELO_EXEC_BATCH
        $prevHelp = $env:VELO_EXEC_HELP
        try {
            $Build = 'diag'
            $env:VELO_GPU_TIMING = '0'
            $env:VELO_EXEC_BATCH = '1'
            $env:VELO_EXEC_HELP = '1'
            . $stmt
            Assert-Equal '1' $env:VELO_EXEC_BATCH
            Assert-Equal '1' $env:VELO_EXEC_HELP

            $env:VELO_GPU_TIMING = '1'
            . $stmt
            Assert-Equal $true ([string]::IsNullOrEmpty($env:VELO_EXEC_BATCH))
            Assert-Equal $true ([string]::IsNullOrEmpty($env:VELO_EXEC_HELP))
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_GPU_TIMING', $prevTiming)
            [Environment]::SetEnvironmentVariable('VELO_EXEC_BATCH', $prevBatch)
            [Environment]::SetEnvironmentVariable('VELO_EXEC_HELP', $prevHelp)
        }
    }

    Test-Case 'NVIDIA shader heap manual command uses dynamic actual binDir and active exe name' {
        . (Get-TestFunction $setup 'Get-WantedShaderHeapMb')
        . (Get-TestFunction $setup 'Format-ShaderHeapManualCommand')
        . (Get-TestFunction $setup 'Format-ShaderHeapWarningBanner')
        . (Get-TestFunction $setup 'Format-ShaderHeapWarningDialogText')

        Assert-Equal 2048 (Get-WantedShaderHeapMb)
        $SetupBin = 'D:\Custom Path\Velo-Next\bin'
        $cmdV3 = Format-ShaderHeapManualCommand -ExePath 'D:\Custom Path\Velo-Next\bin\velo.exe' -Mb 2048
        Assert-Equal 'Set-Location -LiteralPath "D:\Custom Path\Velo-Next\bin"; .\velo.exe nv-profile --mb 2048' $cmdV3
        $cmdZ5 = Format-ShaderHeapManualCommand -ExePath 'E:\Games\MyInstall\bin\velo-znver5.exe' -Mb 2048
        Assert-Equal 'Set-Location -LiteralPath "E:\Games\MyInstall\bin"; .\velo-znver5.exe nv-profile --mb 2048' $cmdZ5
        $cmdDollar = Format-ShaderHeapManualCommand -ExePath 'C:\My $Dir\bin\velo-alderlake.exe' -Mb 2048
        Assert-Equal "Set-Location -LiteralPath 'C:\My `$Dir\bin'; .\velo-alderlake.exe nv-profile --mb 2048" $cmdDollar

        $banner = Format-ShaderHeapWarningBanner -ExePath 'E:\Games\MyInstall\bin\velo-znver5.exe' -HaveMb 0 -WantMb 2048
        Assert-Equal $true ($banner.Contains('REQUIRED NVIDIA SETUP MISSING'))
        Assert-Equal $true ($banner.Contains('velo-znver5.exe'))
        Assert-Equal $true ($banner.Contains($cmdZ5))
        Assert-Equal $false ($banner.Contains('v0.6.0'))

        $dialog = Format-ShaderHeapWarningDialogText -ExePath 'E:\Games\MyInstall\bin\velo-znver5.exe' -HaveMb 1024 -WantMb 2048
        Assert-Equal $true ($dialog.Contains('YES (Recommended)'))
        Assert-Equal $true ($dialog.Contains('Continue Anyway (Acknowledge Risk)'))
        Assert-Equal $true ($dialog.Contains('CANCEL'))
        Assert-Equal $true ($dialog.Contains($cmdZ5))
    }

    Test-Case 'NVIDIA shader heap guard handles declined UAC: retry, cancel block, acknowledge risk, and bench bypass' {
        . (Get-TestFunction $setup 'Format-ShaderHeapManualCommand')
        . (Get-TestFunction $setup 'Test-ShaderHeapPromptBypass')
        . (Get-TestFunction $setup 'Format-ShaderHeapWarningBanner')
        . (Get-TestFunction $setup 'Invoke-ShaderHeapMissingGuard')
        $heapStmt = Get-TestStatement $launch '(?s)^if \(.*Set-ShaderHeap -Yes -ExePath \$exe'

        $SetupBin = 'D:\UserFolder\bin'
        $exe = 'D:\UserFolder\bin\velo-znver5.exe'
        $prevSkip = $env:VELO_SKIP_NV_PROFILE_PROMPT
        $prevAllow = $env:VELO_ALLOW_LOW_NV_HEAP
        $prevBench = $env:VELO_BENCH_PROFILE
        $prevCi = $env:CI
        try {
            Remove-Item env:VELO_SKIP_NV_PROFILE_PROMPT, env:VELO_ALLOW_LOW_NV_HEAP, env:VELO_BENCH_PROFILE, env:CI -ErrorAction SilentlyContinue

            # 1. Retry succeeds on second attempt -> Applied
            $script:retryCalls = 0
            $resRetry = Invoke-ShaderHeapMissingGuard -ExePath $exe -HaveMb 0 -WantMb 2048 `
                -PromptAction { param($p, $h, $w) 'Retry' } `
                -RetryAction { $script:retryCalls++; $script:retryCalls -ge 2 }
            Assert-Equal 'Applied' $resRetry
            Assert-Equal 2 $script:retryCalls

            # 2. Explicit ContinueAnyway -> does not hard-lock, logs instability warning
            $resContinue = Invoke-ShaderHeapMissingGuard -ExePath $exe -HaveMb 512 -WantMb 2048 `
                -PromptAction { param($p, $h, $w) 'ContinueAnyway' }
            Assert-Equal 'ContinueAnyway' $resContinue

            # 3. Cancel -> stops launch and returns Cancel
            $resCancel = Invoke-ShaderHeapMissingGuard -ExePath $exe -HaveMb 0 -WantMb 2048 `
                -PromptAction { param($p, $h, $w) 'Cancel' }
            Assert-Equal 'Cancel' $resCancel

            # 4. Bench/CI/opt-out env vars bypass interactive prompt cleanly
            $env:VELO_BENCH_PROFILE = 'bench_mix'
            Assert-Equal $true (Test-ShaderHeapPromptBypass)
            $resBench = Invoke-ShaderHeapMissingGuard -ExePath $exe -HaveMb 0 -WantMb 2048 `
                -PromptAction { throw 'must not prompt during bench' }
            Assert-Equal 'Bypassed' $resBench
            Remove-Item env:VELO_BENCH_PROFILE

            $env:VELO_SKIP_NV_PROFILE_PROMPT = '1'
            Assert-Equal $true (Test-ShaderHeapPromptBypass)
            Remove-Item env:VELO_SKIP_NV_PROFILE_PROMPT

            $env:VELO_ALLOW_LOW_NV_HEAP = '1'
            Assert-Equal $true (Test-ShaderHeapPromptBypass)
            Remove-Item env:VELO_ALLOW_LOW_NV_HEAP

            # 5. Live launch.ps1 declined-UAC path: Retry restores VELO_CACHE_DIR; ContinueAnyway sets VELO_ALLOW_LOW_NV_HEAP=1; Cancel sets $heapCancelled
            function Test-Nvidia { $true }
            function Get-WantedShaderHeapMb { 2048 }
            function Get-ShaderHeapMb([string]$ExePath) { 0 }
            $tool = $false
            $onLinux = $false
            $presetCacheDir = ''
            $env:VELO_CACHE_DIR = 'C:\fixture\cache-v06'

            # 5a. Declined initial UAC -> user chooses ContinueAnyway -> sets VELO_ALLOW_LOW_NV_HEAP=1
            function Set-ShaderHeap([switch]$Yes, [string]$ExePath) { $false }
            function Show-ShaderHeapWarningPrompt([string]$ExePath, [int]$HaveMb, [int]$WantMb) { 'ContinueAnyway' }
            . $heapStmt
            Assert-Equal '1' $env:VELO_ALLOW_LOW_NV_HEAP
            Assert-Equal $false $heapCancelled
            Assert-Equal 'C:\fixture\cache-v06' $env:VELO_CACHE_DIR
            Remove-Item env:VELO_ALLOW_LOW_NV_HEAP

            # 5b. Declined initial UAC -> user clicks Retry -> succeeds with VELO_CACHE_DIR cleared during apply
            $script:attempt = 0
            $script:seenCacheOnRetry = 'unset'
            function Set-ShaderHeap([switch]$Yes, [string]$ExePath) {
                $script:attempt++
                if ($script:attempt -eq 1) { return $false }
                $script:seenCacheOnRetry = [string]$env:VELO_CACHE_DIR
                return $true
            }
            function Show-ShaderHeapWarningPrompt([string]$ExePath, [int]$HaveMb, [int]$WantMb) { 'Retry' }
            . $heapStmt
            Assert-Equal 2 $script:attempt
            Assert-Equal '' $script:seenCacheOnRetry
            Assert-Equal 'C:\fixture\cache-v06' $env:VELO_CACHE_DIR
            Assert-Equal $false $heapCancelled
            Assert-Equal $true ([string]::IsNullOrEmpty($env:VELO_ALLOW_LOW_NV_HEAP))

            # 5c. Verify launch.ps1 exits non-zero when user clicks Cancel (never silently launches broken)
            Assert-Equal $true ($launch.Extent.Text.Contains('if ($heapCancelled) { exit 1 }'))
            $cancelScript = Join-Path $temp 'nv-heap-cancel-check.ps1'
            $scriptLines = @(
                '$ErrorActionPreference = ''Stop''',
                (Get-TestFunction $setup 'Format-ShaderHeapManualCommand').ToString(),
                (Get-TestFunction $setup 'Test-ShaderHeapPromptBypass').ToString(),
                (Get-TestFunction $setup 'Format-ShaderHeapWarningBanner').ToString(),
                (Get-TestFunction $setup 'Invoke-ShaderHeapMissingGuard').ToString(),
                'function Test-Nvidia { $true }',
                'function Get-WantedShaderHeapMb { 2048 }',
                'function Get-ShaderHeapMb([string]$ExePath) { 0 }',
                'function Set-ShaderHeap([switch]$Yes, [string]$ExePath) { $false }',
                'function Show-ShaderHeapWarningPrompt([string]$ExePath, [int]$HaveMb, [int]$WantMb) { ''Cancel'' }',
                '$SetupBin = ''D:\UserFolder\bin''',
                '$exe = ''D:\UserFolder\bin\velo-znver5.exe''',
                '$tool = $false',
                '$onLinux = $false',
                '$presetCacheDir = ''''',
                $heapStmt.ToString()
            )
            [IO.File]::WriteAllText($cancelScript, ($scriptLines -join "`n"))
            $psExe = if ($PSVersionTable.PSEdition -eq 'Core') { 'pwsh' } else { 'powershell.exe' }
            $cancelOut = & $psExe -NoProfile -File $cancelScript 2>&1
            Assert-Equal 1 $LASTEXITCODE
            $joinedOut = (($cancelOut | ForEach-Object { "$_" }) -join "`n")
            Assert-Equal $true ($joinedOut.Contains('Set-Location -LiteralPath "D:\UserFolder\bin"; .\velo-znver5.exe nv-profile --mb 2048'))
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_SKIP_NV_PROFILE_PROMPT', $prevSkip)
            [Environment]::SetEnvironmentVariable('VELO_ALLOW_LOW_NV_HEAP', $prevAllow)
            [Environment]::SetEnvironmentVariable('VELO_BENCH_PROFILE', $prevBench)
            [Environment]::SetEnvironmentVariable('CI', $prevCi)
            Remove-Item env:VELO_CACHE_DIR -ErrorAction SilentlyContinue
        }
    }

    Test-Case 'NVIDIA shader heap: launcher Continue Anyway and the skip opt-out survive the shell reset and ask for no second admin prompt' {
        . (Get-TestFunction $setup 'Format-ShaderHeapManualCommand')
        . (Get-TestFunction $setup 'Test-ShaderHeapPromptBypass')
        . (Get-TestFunction $setup 'Format-ShaderHeapWarningBanner')
        . (Get-TestFunction $setup 'Invoke-ShaderHeapMissingGuard')
        $heapStmt = Get-TestStatement $launch '(?s)^if \(.*Set-ShaderHeap -Yes -ExePath \$exe'
        $bypassKeys = @('VELO_ALLOW_LOW_NV_HEAP', 'VELO_SKIP_NV_PROFILE_PROMPT')
        $prev = @{}
        foreach ($name in $bypassKeys + @('VELO_BENCH_PROFILE', 'CI')) { $prev[$name] = [Environment]::GetEnvironmentVariable($name) }
        try {
            Remove-Item env:VELO_BENCH_PROFILE, env:CI -ErrorAction SilentlyContinue
            . (Get-TestStatement $launch '^\$runtimeDefaults =')
            foreach ($name in $bypassKeys) {
                foreach ($other in $bypassKeys) { [Environment]::SetEnvironmentVariable($other, $null) }
                [Environment]::SetEnvironmentVariable($name, '1')
                function Get-ChildItem { Get-Item "env:$name" }
                . (Get-TestStatement $launch '^Get-ChildItem env:VELO_\*')
                Remove-Item function:Get-ChildItem
                Assert-Equal '1' ([Environment]::GetEnvironmentVariable($name))

                function Test-Nvidia { $true }
                function Get-WantedShaderHeapMb { 2048 }
                function Get-ShaderHeapMb([string]$ExePath) { 0 }
                $script:adminPrompts = 0
                function Set-ShaderHeap([switch]$Yes, [string]$ExePath) { $script:adminPrompts++; $false }
                function Show-ShaderHeapWarningPrompt([string]$ExePath, [int]$HaveMb, [int]$WantMb) { throw "$name must not show a second dialog" }
                $tool = $false
                $onLinux = $false
                $presetCacheDir = ''
                $SetupBin = 'D:\UserFolder\bin'
                $exe = 'D:\UserFolder\bin\velo.exe'
                $heapCancelled = $false
                . $heapStmt
                Assert-Equal 0 $script:adminPrompts
                Assert-Equal $false $heapCancelled
            }
        } finally {
            foreach ($name in $prev.Keys) { [Environment]::SetEnvironmentVariable($name, $prev[$name]) }
            Remove-Item env:VELO_CACHE_DIR -ErrorAction SilentlyContinue
        }
    }

    Test-Case 'README.txt leads with unmistakable NVIDIA 2048 MiB warning box before Quick Start' {
        $readmeText = [IO.File]::ReadAllText((Join-Path $LauncherRoot 'README.txt'))
        $warnIdx = $readmeText.IndexOf('!!! REQUIRED FOR NVIDIA GPUS')
        $quickIdx = $readmeText.IndexOf('Quick Start')
        Assert-Equal $true ($warnIdx -ge 0)
        Assert-Equal $true ($quickIdx -gt $warnIdx)
        Assert-Equal $true ($readmeText.Contains('BUILD WILL NOT WORK WITHOUT THIS'))
        Assert-Equal $true ($readmeText.Contains('DO NOT CLICK NO'))
        Assert-Equal $true ($readmeText.Contains('Set-Location -LiteralPath "<your-extracted-folder>\bin"'))
        Assert-Equal $true ($readmeText.Contains('.\velo.exe nv-profile --mb 2048'))
        Assert-Equal $true ($readmeText.Contains('velo-znver5.exe'))
        Assert-Equal $true ($readmeText.Contains('velo-alderlake.exe'))
    }

    Test-Case 'launch.ps1 preserves VELO_PIPELINE_CACHE_DIR, delegates settings resolution to Rust via --title-dir, and handles absent drives safely for precompile' {
        $launchText = $launch.Extent.Text
        Assert-Equal $true ($launchText.Contains("'VELO_PIPELINE_CACHE_DIR'"))
        Assert-Equal $true ($launchText.Contains("'VELO_SHADER_CERT'"))
        $setEnvIdx = $launchText.IndexOf('Set-EnvIni (Join-Path')
        $pcCallIdx = $launchText.IndexOf('Resolve-PrecompileArgs ')
        Assert-Equal $true ($setEnvIdx -ge 0 -and $pcCallIdx -gt $setEnvIdx)
        $heapGuardIdx = $launchText.IndexOf('if ($heapCancelled) { exit 1 }')
        Assert-Equal $true ($heapGuardIdx -ge 0 -and $pcCallIdx -gt $heapGuardIdx)
        . (Get-TestFunction $launch 'Resolve-PrecompileArgs')

        $pcRoot = Join-Path $temp 'precompile-parity'
        $pcCache = Join-Path $pcRoot 'cache'
        $pcGame = Join-Path $pcRoot 'game'
        $pcRedirData = Join-Path $pcRoot 'redir-data'
        New-Item -ItemType Directory -Force $pcCache, $pcGame, $pcRedirData | Out-Null
        [IO.File]::WriteAllText((Join-Path $pcGame 'MicrosoftGame.config'), '<Game xmlns="http://schemas.microsoft.com/gaming/2018/gameconfig" configVersion="1"><TitleId>1234abcd</TitleId></Game>')

        $prevDataDir = [Environment]::GetEnvironmentVariable('VELO_DATA_DIR')
        $prevPipeDir = [Environment]::GetEnvironmentVariable('VELO_PIPELINE_CACHE_DIR')
        try {
            # (a) After env.ini redirects VELO_DATA_DIR, launcher passes --title-dir without --settings
            #     so Rust derives <VELO_DATA_DIR>/<TitleId>/settings.ini identically for namespaced and unnamespaced manifests.
            $envIni = Join-Path $pcRoot 'env.ini'
            [IO.File]::WriteAllLines($envIni, @("VELO_DATA_DIR = $pcRedirData"))
            Set-EnvIni $envIni
            Assert-Equal $pcRedirData $env:VELO_DATA_DIR
            $pcArgs = Resolve-PrecompileArgs $pcCache 'full' $pcGame
            Assert-Equal $true ($pcArgs -contains '--skip-missing-catalog')
            Assert-Equal $false ($pcArgs -contains '--settings')
            $tIdx = [Array]::IndexOf($pcArgs, '--title-dir')
            Assert-Equal $true ($tIdx -ge 0)
            Assert-Equal "`"$pcGame`"" $pcArgs[$tIdx + 1]

            # (b) Absent/unusable drive override never throws under ErrorActionPreference=Stop;
            #     Rust precompile resolves fallback <cache>/pipelines and first-boot skip cleanly.
            $env:VELO_PIPELINE_CACHE_DIR = 'Q:\velo-absent-drive-test\pipelines'
            $absentArgs = Resolve-PrecompileArgs $pcCache 'essential' $pcGame
            Assert-Equal $true ($absentArgs -contains '--skip-missing-catalog')
            Assert-Equal $true ($absentArgs -contains '--cache-dir')
            Assert-Equal $true ($absentArgs -contains '--title-dir')
            Assert-Equal $false ($absentArgs -contains '--settings')
        } finally {
            [Environment]::SetEnvironmentVariable('VELO_DATA_DIR', $prevDataDir)
            [Environment]::SetEnvironmentVariable('VELO_PIPELINE_CACHE_DIR', $prevPipeDir)
        }
    }
} finally {
    foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name, $saved[$name]) }
    Remove-Item -LiteralPath $temp -Recurse -Force
}

Write-Host "$passed launcher tests passed"
