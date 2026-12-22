param([Parameter(Mandatory)][string]$Repo, [Parameter(Mandatory)][string]$OutputFile)
$ErrorActionPreference = 'Stop'
$dist = (Resolve-Path -LiteralPath "$Repo/packaging/frontier-launcher").Path
$src = Get-Content -Raw -LiteralPath "$dist/bin/launch.ps1"
function Block($start,$end) {
    $i = $src.IndexOf($start)
    $j = $src.IndexOf($end,$i+1)
    if ($i -lt 0 -or $j -lt 0) { throw "missing $start or $end" }
    $src.Substring($i,$j-$i)
}
$stock = Get-Content -Raw -LiteralPath "$dist/options.ini"
. "$dist/bin/gamesettings.ps1"
. "$dist/bin/setup.ps1"
Invoke-Expression (Block '$hex = ' '$ini = Join-Path')
Invoke-Expression (Block 'function Test-AmdAdapter' 'function Get-DetectedVramMb')
Invoke-Expression (Block 'function Read-PresetSnapshot' 'function Get-PrimaryRenderAdapter')
$optionsBlock = Block '$opt = @{}' 'function Read-PresetSnapshot'
$plainLaunch = Block 'if (-not $tool -and -not $Profile) {' '# Intel XeSS frame generation:'
$checkRate = $spec.frame_rate[1] -match 'unlimited'
$runtimeBlock = Block 'function Get-Xess {' '$logs = Join-Path'
$finalBlock = Block 'function Set-EnvIni(' '# capture-shadows.cmd'
$argvBlock = Block '$args_ = @(' 'Write-Host "game:'
Invoke-Expression (Block 'function Get-HostRamMb' '$primaryAdapter = Get-PrimaryRenderAdapter $OverrideVramMb')
$reset = Block '$runtimeDefaults = [ordered]' '$hostRamMb = Get-HostRamMb'
Invoke-Expression $reset
$runtimeInputs = ($runtimeDefaults.Keys | ForEach-Object {
    $value = switch ($runtimeDefaults[$_]) { '1' {'0'} '0' {'1'} 'auto' {'pooled'} 'full' {'essential'} default {'off'} }
    "$_=$value"
}) -join ';'
$extraKeys = [regex]::Matches((Block '$_.Name -notin @(' '} | ForEach-Object { Remove-Item'),"'(VELO_\w+)'")
$extras = ($extraKeys | ForEach-Object { $_.Groups[1].Value + '=1' }) -join ';'
$onLinux = $true
$OverrideLogicalProcessors = 16
$OverridePCores = 0
$OverrideRamMb = 16384
$OverrideFreeDiskGb = 44
$gpuVramMb = 16384
$Build = 'release'
$rtx = 'NVIDIA GeForce RTX 3080'
$fg = 'frame_generator=dlss;frame_generation=3x'
$skodar = 'frame_generator=skodar;frame_generation=3x'
$bb7 = $src.Contains('Get-MfgUnlockerConflict $BinDir $mfgDll')
$f10 = $src.Contains('-RrUpscalerOverride')
$memoryMode = $src.Contains('function Get-MemoryModeSummary')
$cases = @(
    @('stock'),
    @('controls-shell','kbm_controls=on','','','VELO_CONTROLS=pad'),
    @('shadow-alt','shadow_forms=alt','','','','bin/shader-replace-alt/test'),
    @('shadow-missing','shadow_forms=alt;shader_replace=on','','','','bin/shader-replace/test'),
    @('shader-stale','','','','','bin/shader-replace/test'),
    @('shader-on','shader_replace=on','','','','bin/shader-replace/test'),
    @('shader-missing','shader_replace=on'),
    @('shader-shell','','','','VELO_SHADER_REPLACE={root}/shell'),
    @('texture-bias-shell','','','','VELO_TEXTURE_BIAS=0.75'),
    @('shader-ini','shader_replace=on','','VELO_SHADER_REPLACE={root}/explicit','VELO_SHADER_REPLACE={root}/shell','bin/shader-replace/test'),
    @('addons','owned_addons=abc123,ABC123,xyz789'),
    @('advanced','aniso_16=off;weather_fix=off;hair_tile_shadows=off;vsync=off;no_tearing=on;fg_hudless=off;heap_first_lane=on;ui_half=off;vram_priority=on;byte_views=off;cull_first=off;ds_triggers=off;ds_haptics=off;opt_copy_batch=off;opt_view_mirror=off;opt_list_reuse=off;opt_release_held=off;fg_target=130;fg_min_fps=40;rt_ultra=crisp;rt_q3_probes=16;rt_experimental=on;ds_trigger_strength=medium;ds_haptics_gain=6;view_distance=1.50;shader_loop_limit=4096;tiled_shadows=pairs;amd_leave_out=on;no_live_quads=all;dlss_preset=m;wave_lanes=64;compile_threads=6;kept_textures=400;cpu_cores=free;pipeline_wait=5;leave_out=0000000000000001;ds_lightbar=amber;audio_priority=off;kbm_controls=on;vignette=off;gpu_debug=on;movies=once;decoders=old;nvapi_cvv=on;ds_trigger_rumble=wall;opt_fast_heap_tables=off;depth_of_field=off;mfg_unlocker=off;audio_buffer=high;stream_pool_12g=off;background_fps=30;hdr=on','frame_generator=dlss;upscaler=dlss-rr;frame_rate=75',''),
    @('skodar','',$skodar),
    @('streamline','','frame_generator=dlss;frame_generation=2x;reflex=boost'),
    @('env-generator','','frame_generator=default','VELO_FRAME_GENERATOR=skodar'),
    @('no-streamline','streamline=off','frame_rate=144','VELO_PREWARM_TIER=full;VELO_TABLE_MEMO=0;VELO_CPU_VARIANT=x86-64-v3;VELO_FRAME_RATE=144;VELO_SENDPREP=;EXTRA_KEY=foo=bar'),
    @('warp','frame_warp=on','frame_generator=dlss'),
    @('xess','xess_fg=2'),
    @('xess-warp','xess_fg=2','','VELO_FRAME_WARP=TrUe'),
    @('xess-explicit','xess_fg=2;frame_warp=on','','VELO_XESS_FG=3;VELO_FG_BACKEND='),
    @('custom','','frame_rate=144'),
    @('auto-empty','mfg_unlocker=auto',$fg,'','', '',$rtx),
    @('auto-bin-winmm','',$fg,'','','bin/mfg/winmm.dll',$rtx),
    @('auto-bin-unlocker','',$fg,'','','bin/mfg/MFGUnlocker.dll',$rtx),
    @('auto-root-winmm','',$fg,'','','mfg/winmm.dll',$rtx),
    @('auto-root-unlocker','',$fg,'','','mfg/MFGUnlocker.dll',$rtx),
    @('unrelated-winmm','',$fg,'','','bin/winmm.dll',$rtx),
    @('auto-shell-off','',$fg,'','VELO_MFG_UNLOCKER=0','mfg/winmm.dll',$rtx),
    @('auto-shell-on','',$fg,'','VELO_MFG_UNLOCKER=On','',$rtx),
    @('explicit-off','mfg_unlocker=off',$fg,'','VELO_MFG_UNLOCKER=1','bin/mfg/winmm.dll',$rtx),
    @('explicit-on','mfg_unlocker=on',$fg,'','VELO_MFG_UNLOCKER=0','',$rtx),
    @('env-unset','mfg_unlocker=on',$fg,'VELO_MFG_UNLOCKER=1;VELO_MFG_UNLOCKER=','', '',$rtx),
    @('env-dll','mfg_unlocker=off',$fg,'VELO_MFG_UNLOCKER_DLL=custom.dll','','',$rtx),
    @('env-delete-guard','',$fg,'VELO_FRAME_GENERATOR=;VELO_FG_BACKEND=','','',$rtx),
    @('unlocked','',$fg,'','','bin/dlss-unlocked/model',$rtx),
    @('unlocked-off','dlss_unlocked=off',$fg,'','','bin/dlss-unlocked/model',$rtx),
    @('skodar-mfg','mfg_unlocker=on',$skodar),
    @('skodar-incomplete','mfg_unlocker=on',$skodar,'','','partial'),
    @('skodar-env','',$fg,'VELO_FRAME_GENERATOR=skodar;VELO_MFG_UNLOCKER=true'),
    @('backend-pinned','frame_warp=on',$fg,'','VELO_FG_BACKEND=streamline'),
    @('priority-unset','','','','VELO_JOIN_WAKE=report'),
    @('priority-shell','','','VELO_JOIN_WAKE=report','VELO_MAIN_PRIO=0'),
    @('priority-ini','','','VELO_JOIN_WAKE=report;VELO_MAIN_PRIO=1'),
    @('priority-delete','','','VELO_MAIN_PRIO=;VELO_JOIN_WAKE=report','VELO_MAIN_PRIO=1'),
    @('priority-case','','','VELO_JOIN_WAKE=Report'),
    @('runtime-shell','','','',"$runtimeInputs;VELO_JUNK=gone"),
    @('allowlist-shell','','','',"$extras;VELO_UNLISTED=gone"),
    @('runtime-ini','','',"$runtimeInputs;VELO_SHADER_TUNE_JSON=named.json",$extras),
    @('tune-absent','','','','','no-json'),
    @('hdr','hdr=on;hdr_auto=off;hdr_max_nits=1000;frame_pacing=static;pacing_fps=59.94;vsync=on','borderless=on'),
    @('hdr-shell','','','','VELO_HDR=TRUE;VELO_HDR_TONEMAP=aces;VELO_HDR_PAPER_WHITE=260'),
    @('hdr-off','hdr=on','','','VELO_HDR=0'),
    @('hdr-override','hdr=on','','VELO_HDR=0;VELO_HDR_TONEMAP='),
    @('budgets','card_budget=16384;stream_budget=2000'),
    @('series-s-wide','resolution=3440x1440','','','','','','','s'),
    @('amd','','','','','','AMD Radeon RX 7900'),
    @('cinematic','','','','','','','High End PC'),
    @('ps5-reset','','sync_interval=2','','','','','PS5 Pro'),
    @('series-x','','','','','','','XSX'),
    @('series-s','','','','','','','Series S'),
    @('low-end','','','','','','','Low-End (6 GB)'),
    @('unknown','','','','','','','','',0),
    @('legacy-on','memory_saver=on;pipeline_hold=all','','','','','','','',65536),
    @('legacy-off','memory_saver=off','','','','','','','',65536),
    @('legacy-32','memory_saver=on','','','','','','','',32500),
    @('auto-below','','','','','','','','',22527),
    @('auto-start','','','','','','','','',22528),
    @('auto-24','','','','','','','','',24576),
    @('low-unknown','low_memory=on','','','','','','','',0),
    @('low-below','low_memory=on','','','','','','','',15359),
    @('low-start','low_memory=on','','','','','','','',15360),
    @('extent-ini','','','VELO_READONLY_EXTENT_CACHE=1'),
    @('removed-shell','','','','VELO_KEEP_DRAWN_PIPELINES=1;VELO_SHADER_DENSE_USER_DATA=1;VELO_SHADER_TUNE_JSON=old','no-json'),
    @('visible','','','','','','','','',32563),
    @('boundary','memory_saver=off;pipeline_hold=all','','','','','','','',32768),
    @('above','','','','','','','','',32769),
    @('drawn','pipeline_hold=drawn','','','','','','','',65536),
    @('all','pipeline_hold=all','','','','','','','',65536),
    @('saver','low_memory=on;pipeline_hold=all','','','','','','','',65536),
    @('saver-shell','low_memory=on','','','VELO_KEEP_LASTING_PIPELINES=1;VELO_PREWARM_TIER=full;VELO_INFLATE_CACHE_MB=256','','','','',65536),
    @('saver-ini','low_memory=on','','VELO_KEEP_LASTING_PIPELINES=0;VELO_PREWARM_TIER=essential;VELO_INFLATE_CACHE_MB=384','VELO_KEEP_LASTING_PIPELINES=1;VELO_PREWARM_TIER=full;VELO_INFLATE_CACHE_MB=256','','','','',65536),
    @('lighting-shell','','','','VELO_LIGHTING_SPLIT_4WAY=1;VELO_LIGHTING_SPLIT=1;VELO_LIGHTING_SPLIT_3WAY=1'),
    @('lighting-ini','','','VELO_LIGHTING_SPLIT_4WAY=1','VELO_LIGHTING_SPLIT_4WAY=0'),
    @('fixup-miss-shell','','','','VELO_FIXUP_MISS_REPORT=1'),
    @('diagnostics','','','VELO_ASYNC_RESIDENT=0;VELO_RAM_TRIM=0;VELO_STACKS_AT_KILL=0;VELO_TITLE_WATCHDOG=0;VELO_FIXUP_MISS_REPORT=0','VELO_ASYNC_RESIDENT=1;VELO_RAM_TRIM=1;VELO_STACKS_AT_KILL=1;VELO_TITLE_WATCHDOG=1;VELO_FIXUP_MISS_REPORT=1'),
    @('half','ui_half=on'),
    @('prewarm-full','launcher_prewarm_tier=full;low_memory=on','','','','','','','',32768,'VELO_PREWARM_TIER=full'),
    @('prewarm-essential','launcher_prewarm_tier=essential','','','','','','','',65536,'VELO_PREWARM_TIER=essential'),
    @('heatwave-on','launcher_heatwave=on'),
    @('heatwave-off','launcher_heatwave=off','','','','','','','',32769,'VELO_SKIP_PIPELINES=0ae87df57872cddb,a9f81cb27f8acf70,731a39171b568298')
)
if ($bb7) {
    $ti = 'NVIDIA GeForce RTX 3060 Ti'
    $auto = 'frame_generator=default;frame_generation=3x'
    $cases += @(
        @('ti-dlss','',$fg,'','','',$ti),
        @('ti-default','',$auto,'','','',$ti),
        @('ti-proxy','',$auto,'','','bin/winmm.dll',$ti),
        @('ti-root','',$auto,'','','mfg/winmm.dll',$ti),
        @('ti-off','mfg_unlocker=off',$auto,'','','bin/winmm.dll',$ti),
        @('ti-on','mfg_unlocker=on',$auto,'','','',$ti),
        @('ti-unlocked','',$auto,'','','bin/dlss-unlocked/model',$ti),
        @('ti-unlocked-off','dlss_unlocked=off',$auto,'','','bin/dlss-unlocked/model',$ti),
        @('ti-generator','',$auto,'VELO_FRAME_GENERATOR=dlss','','',$ti),
        @('ti-shell-generator','',$auto,'','VELO_FRAME_GENERATOR=ditto','',$ti),
        @('ti-multiplier-down','',$auto,'VELO_FRAME_GENERATION=2x','','',$ti),
        @('ti-multiplier-up','','frame_generation=2x','VELO_FRAME_GENERATION=6x','','',$ti),
        @('ti-mfg-disabled','mfg_unlocker=on',$auto,'VELO_MFG_UNLOCKER=0','','bin/winmm.dll',$ti),
        @('ti-dll','mfg_unlocker=off',$auto,'VELO_MFG_UNLOCKER_DLL={root}/other/custom.dll','','other/custom.dll',$ti),
        @('ti-missing','',$auto,'VELO_MFG_UNLOCKER_DLL={root}/missing.dll','','bin/winmm.dll;mfg/winmm.dll',$ti),
        @('ti-dual','',$auto,'','','bin/winmm.dll;bin/mfg/MFGUnlocker.dll',$ti),
        @('ti-dual-override','',$auto,'','VELO_MFG_UNLOCKER_DLL={root}/other/custom.dll','other/custom.dll;bin/winmm.dll',$ti),
        @('ti-same','',$auto,'VELO_MFG_UNLOCKER_DLL={root}/bin/mfg/../winmm.dll','','bin/mfg/winmm.dll;bin/winmm.dll',$ti),
        @('ti-many','',$auto,'','','mfg/winmm.dll;bin/mfg/MFGUnlocker.dll;bin/mfg/winmm.dll',$ti),
        @('ti-local','',$auto,'','','local/velo/mfg-unlocker/MFGUnlocker.dll;local/velo/mfg/winmm.dll',$ti),
        @('2060-empty','','frame_generation=5x','','','','GeForce RTX2060')
    )
    foreach ($gpu in '4090','5090') {
        foreach ($mult in '3x','4x') {
            $cases += ,@("$gpu-$mult",'',"frame_generation=$mult;frame_generator=default",'','','',"NVIDIA GeForce RTX $gpu")
        }
    }
    foreach ($gen in 'dlss','skodar','fsr','ditto','mvfg') {
        $cases += ,@("ti-$gen-6x",'',"frame_generation=6x;frame_generator=$gen",'','','',$ti)
    }
}
if ($f10) {
    foreach ($size in '3840x2160','2560x1440','1920x1080','1664x936','1280x720','3440x1440','5120x2160','1920x1200') {
        $cases += ,@("screen-$size",'resolution=monitor','resolution=default','','','','','','',$null,'',$size)
    }
    $cases += @(
        @('native-pro','','','','','','','PS5 Pro','',$null,'','2560x1440'),
        @('native-default','','','','','','','Default','',$null,'','1920x1080'),
        @('listed-explicit','resolution=1920x1080'),
        @('screen-keep','resolution=monitor','resolution=1280x720','','','','','','',$null,'','2560x1440'),
        @('screen-s','resolution=monitor','','','','','','','s',$null,'','3440x1440'),
        @('rr-runtime','','upscaler=dlss;rr_mode=default','VELO_UPSCALER=dlss-rr'),
        @('rr-explicit','','upscaler=dlss-rr;rr_mode=quality'),
        @('rr-disabled','','upscaler=dlss-rr','VELO_UPSCALER=fsr'),
        @('screen-shell','resolution=3440x1440','upscaler=dlss-rr','','VELO_RESOLUTION=1280x720;VELO_DLSS_RR_SCALE=quality'),
        @('screen-env','resolution=3440x1440','upscaler=dlss-rr','VELO_RESOLUTION=1920x1080;VELO_DLSS_RR_SCALE=native','VELO_RESOLUTION=1280x720;VELO_DLSS_RR_SCALE=quality'),
        @('smt-shell','','','','VELO_SMT_POLICY=custom'),
        @('smt-ini','','','VELO_SMT_POLICY=custom','VELO_SMT_POLICY=other')
    )
    foreach ($lp in 12,13,15,16) {
        $cases += ,@("workers-$lp",'threads_auto=on','','','','','','','',$null,'','',$lp)
    }
    $cases += ,@('hybrid','threads_auto=on','','','','','','','',$null,'','',24,6)
}
if ($src.Contains("'VELO_FRAME_CAP'")) {
    $cases += @(
        @('rc-fast','cpu_cores=fast'),
        @('rc-free','cpu_cores=free','','','VELO_CORES=title'),
        @('rc-title','cpu_cores=title','','','VELO_CORES=free'),
        @('rc-tiers','cpu_cores=tiers'),
        @('rc-shell','cpu_cores=fast','','','VELO_CORES=tiers;VELO_FRAME_CAP=83;VELO_CACHE_DIR={root}/other'),
        @('rc-env','cpu_cores=title','','VELO_CORES=tiers;VELO_FRAME_CAP=90','VELO_CORES=free;VELO_FRAME_CAP=77'),
        @('rc-off','threads_auto=off','','','','','','','',$null,'','',8),
        @('rc-recorder','','','','VELO_RECORDER_WORKERS=3'),
        @('rc-workers','','','','VELO_SUBRENDER_WORKERS=4;VELO_RECORDER_WORKERS=3'),
        @('rc-ini-recorder','','','VELO_RECORDER_WORKERS=7'),
        @('rc-clear','','','VELO_SUBRENDER_WORKERS=','VELO_SUBRENDER_WORKERS=7')
    )
}
$adapterCases = @{}
if ($runtimeDefaults.Contains('VELO_FILL_AT_CLOSE')) {
    foreach ($sample in @(
        @{ id='missing'; vram=0; missing=$true },
        @{ id='unknown'; name='Display Adapter'; vram=16384 },
        @{ id='zero'; name='NVIDIA GeForce RTX 4070'; vram=0 },
        @{ id='12g'; name='Radeon RX 7700 XT'; vram=12288 },
        @{ id='16g'; name='Intel(R) Arc A770'; vram=16384 },
        @{ id='pci'; name='Display Adapter'; vendor=0x10de; vram=8192 },
        @{ id='pci-amd'; name='Display Adapter'; vendor=0x1002; vram=16384 },
        @{ id='shell'; name='Display Adapter'; vram=0; shell='VELO_RT_OWN_COMPACTION=1' }
    )) {
        $id = 'adapter-' + $sample.id
        $adapterCases[$id] = $sample
        $cases += ,@($id,'','','',$sample.shell,'',$sample.name)
    }
}
$coreCases = @{}
if ($src.Contains('function Test-IntelHybridCpu')) {
    Invoke-Expression (Block 'function Test-IntelHybridCpu' 'function Parse-CpuVariantOutput')
    function Get-ProcessorEfficiencyClasses {
        if ($cpu.fail) { throw 'Probe unavailable' }
        $cpu.classes
    }
    $intel = 'Intel64 Family 6 Model 183 Stepping 1, GenuineIntel'
    $hybrid6 = (@(1) * 6) + (@(0) * 8)
    $hybrid8 = (@(2) * 8) + (@(1) * 16)
    foreach ($sample in @(
        @{ id='fast'; option='cpu_cores = fast'; classes=$hybrid6 },
        @{ id='absent' },
        @{ id='empty'; option='cpu_cores =' },
        @{ id='default'; option='cpu_cores = default' },
        @{ id='spread'; option='cpu_cores = spread'; shell='VELO_CORES=title' },
        @{ id='spread-unset'; option='cpu_cores = spread' },
        @{ id='ini-fast'; option='cpu_cores = fast'; shell='VELO_CORES=title'; ini='VELO_CORES=fast' },
        @{ id='ini-lower'; ini='velo_cores = title' },
        @{ id='uniform-unset'; option='cpu_cores = fast'; classes=@(1) * 8 },
        @{ id='shell-empty'; shell='VELO_CORES=' },
        @{ id='uniform'; option='cpu_cores = fast'; classes=@(1) * 8; shell='VELO_CORES=free' },
        @{ id='amd'; option='cpu_cores = fast'; identifier='AMD64 Family 25 Model 97 Stepping 2, AuthenticAMD' },
        @{ id='no-records'; option='cpu_cores = fast'; classes=@() },
        @{ id='linux'; linux=$true },
        @{ id='title'; option='cpu_cores = title'; shell='VELO_CORES=free' },
        @{ id='free'; option='cpu_cores = free' },
        @{ id='inherit'; shell='VELO_CORES=title' },
        @{ id='tool'; shell='VELO_CORES=title'; tool='VELO_CORES=fast' },
        @{ id='tool-empty'; shell='VELO_CORES=title'; tool='VELO_CORES=' },
        @{ id='ini-tool'; tool='VELO_CORES=fast'; ini='velo_cores = title' },
        @{ id='ini-empty'; shell='VELO_CORES=title'; ini='VELO_CORES =' },
        @{ id='failed'; fail=$true },
        @{ id='boundary'; identifier='NotGenuineIntel' },
        @{ id='case'; identifier='x86, genuineINTEL'; option='CPU_CORES = FaSt'; shell='VELO_CORES=TiTlE' },
        @{ id='hash-comment'; option='cpu_cores=title#x' },
        @{ id='semicolon-comment'; option='cpu_cores=fast'; comment='x' },
        @{ id='section'; option='[other];cpu_cores=title' },
        @{ id='last-spread'; option='cpu_cores=fast;cpu_cores=spread' },
        @{ id='last-fast'; option='cpu_cores=spread;cpu_cores=fast' },
        @{ id='last-invalid'; option='cpu_cores=title;cpu_cores=default' },
        @{ id='ini-title'; option='cpu_cores=free'; ini='VELO_CORES=title'; shell='VELO_CORES=fast' },
        @{ id='ini-clear'; option='cpu_cores=title'; ini='VELO_CORES=' }
    )) {
        $name = 'cores-' + $sample.id
        if (!$sample.identifier) { $sample.identifier = $intel }
        if (!$sample.ContainsKey('classes')) { $sample.classes = $hybrid8 }
        $coreCases[$name] = $sample
        $cases += ,@($name,$sample.option,'',$sample.ini,$sample.shell)
    }
}
if ($memoryMode) {
    $cases += @(
        @('auto-15359','','','','','','','','',15359),
        @('auto-16385','','','','','','','','',16385),
        @('low-16','low_memory=on','','','','','','','',16384),
        @('low-32','low_memory=ON','','','','','','','',32768),
        @('low-64','low_memory=on;pipeline_hold=drawn','','','','','','','',65536),
        @('low-new-shell','low_memory=on','','','VELO_SHED_DXIL=0;VELO_TEX_UPLOAD_BOUND_MB=512;VELO_COPY_SLABS_MB=1024;VELO_WC_KEEP=0','','','','',16384),
        @('low-new-ini','low_memory=on','','VELO_SHED_DXIL=0;VELO_TEX_UPLOAD_BOUND_MB=;VELO_COPY_SLABS_MB=32;VELO_WC_KEEP=;VELO_INFLATE_CACHE_MB=;MIMALLOC_PURGE_DELAY=','VELO_TEX_UPLOAD_BOUND_MB=512','','','','',65536),
        @('auto-new-shell','','','','VELO_SHED_DXIL=0;VELO_TEX_UPLOAD_BOUND_MB=512;VELO_COPY_SLABS_MB=1024;VELO_WC_KEEP=0','','','','',65536),
        @('pair-auto','low_memory=off;display_mode=fullscreen;stream_pool_12g=on;hdr=on;threads_auto=on',$fg,'','','',$rtx,'','',16384),
        @('pair-low','low_memory=on;display_mode=fullscreen;stream_pool_12g=on;hdr=on;threads_auto=on',$fg,'','','',$rtx,'','',16384)
    )
}
function Run-Case($case) {
    $id,$extra,$game,$envFile,$shell,$asset,$gpu,$profile,$console,$ram,$equivalent,$screen,$logical,$cores = $case
    if ($logical) { $OverrideLogicalProcessors = $logical }
    if ($cores) { $OverridePCores = $cores }
    if ($null -ne $ram) { $OverrideRamMb = $ram }
    $here = Join-Path $scratch $id
    $env:LOCALAPPDATA = Join-Path $here 'local'
    $bin = Join-Path $here 'bin'
    $dataRoot = $here
    $ini = Join-Path $here 'options.ini'
    $gameIniPath = Join-Path $here 'settings.ini'
    $title = Join-Path $here 'My Game/title.exe'
    $primaryAdapter = @{Name=[string]$gpu}
    $adapter = $adapterCases[$id]
    if ($adapter) {
        $gpuVramMb = $adapter.vram
        $primaryAdapter.VramMb = $gpuVramMb
        if ($adapter.vendor) { $primaryAdapter.DeviceId = 'PCI\VEN_{0:X4}&DEV_0001' -f $adapter.vendor }
        if ($adapter.missing) { $primaryAdapter = $null }
    }
    $SeriesS = $console -eq 's'
    Get-ChildItem Env:VELO_* | Remove-Item
    Remove-Item Env:EXTRA_KEY,Env:MIMALLOC_PURGE_DELAY -ErrorAction SilentlyContinue
    foreach ($kv in ("$shell;$equivalent").Split(';')) {
        if ($kv) { $key,$value = $kv.Split('=',2); Set-Item "env:$key" $value.Replace('{root}',$here) }
    }
    if ($screen) { $env:VELO_LINUX_SCREEN = $screen }
    $files = @('bin/streamline/sl.interposer.dll','bin/xess/libxess_fg.dll','bin/xess/libxell.dll')
    if ($asset -ne 'partial') {
        $files += 'bin/streamline/sl.common.dll','bin/streamline/sl.dlss_g.dll','bin/streamline/sl.reflex.dll','bin/streamline/sl.pcl.dll'
    }
    if ($asset -ne 'no-json') { $files += 'bin/shader_tune_table.json' }
    if ($asset -match '/') { $files += $asset.Split(';') }
    foreach ($file in $files) { New-Item -ItemType File -Force "$here/$file" | Out-Null }
    Copy-Item -LiteralPath "$dist/bin/tracks.ps1" -Destination $bin
    $extra = ([string]$extra).Replace(';',[char]10)
    $envFile = ([string]$envFile).Replace(';',[char]10)
    $game = '[picture]' + [char]10 + ([string]$game).Replace(';',[char]10)
    $cpu = $coreCases[$id]
    if ($cpu) {
        $stock = $stock -replace '(?im)^cpu_cores\s*=.*$', ''
        if ($cpu.comment) { $extra += ';' + $cpu.comment }
        $onLinux = [bool]$cpu.linux
        $env:PROCESSOR_IDENTIFIER = $cpu.identifier
        $ToolEnv = Join-Path $here 'tool-env.ini'
        Set-Content -LiteralPath $ToolEnv ([string]$cpu.tool)
    }
    Set-Content -LiteralPath $ini ($stock + [char]10 + $extra)
    Set-Content -LiteralPath "$here/env.ini" $envFile.Replace('{root}',$here)
    Invoke-Expression $optionsBlock
    $initialGame = $game
    $sync = ''
    if ($profile) {
        $result = Apply-LaunchProfileOptions $profile "$dist/bin" $here $false 'explicit' $opt $spec $fromIni $SeriesS
        $SeriesS = $result.SeriesS
        $sync = [string]$result.ProfileGame['sync_interval']
        $game += [char]10 + (($result.ProfileGame.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" }) -join [char]10)
    }
    Set-Content -LiteralPath $gameIniPath $game
    if ($checkRate -and $id -eq 'stock') {
        $isFreshInstall = $true
        $Profile = ""
        $tool = $false
        Invoke-Expression $plainLaunch
    }
    $appliedRate = foreach ($row in (Read-GameSettingsFile $gameIniPath)) { if ($row.Key -eq "frame_rate") { $row.Value } }
    Invoke-Expression ('$PSScriptRoot = $bin' + [char]10 + $runtimeBlock)
    $warnings = @(Invoke-Expression $finalBlock 3>&1 | Where-Object { $_ -is [Management.Automation.WarningRecord] })
    Invoke-Expression $argvBlock
    $vars = [ordered]@{}
    Get-ChildItem Env: | Where-Object Name -match '^(VELO_|MIMALLOC_PURGE_DELAY|EXTRA_KEY)' | Sort-Object Name | ForEach-Object {
        if (!$cpu -or $_.Name -ne 'VELO_CORES') {
            $vars[$_.Name] = $_.Value.Replace($here,'{root}')
        } elseif ($_.Value -and ($_.Name -ceq 'velo_cores' -or !$vars.Contains('VELO_CORES'))) {
            $vars['VELO_CORES'] = $_.Value
        }
    }
    $argv = @($args_ | ForEach-Object { $_.Trim('"').Replace($here,'{root}') })
    $record = [ordered]@{case=$id;ram=$OverrideRamMb;options=$extra;game=$initialGame;env=$envFile;shell=([string]$shell).Replace(';',[char]10);gpu=[string]$gpu;files=$files;profile=[string]$profile;sync=$sync;seriesS=$SeriesS;args=$argv;expected=$vars}
    if ($adapter) {
        $record.vram = $gpuVramMb
        $record.vendor = $adapter.vendor
    }
    if ($cpu) {
        $record.identifier = $cpu.identifier
        $record.classes = if ($cpu.fail) { $null } else { ,$cpu.classes }
        $record.linux = [bool]$cpu.linux
        $record.tool = [string]$cpu.tool
    }
    if ($f10) {
        $rows = Read-GameSettingsFile $gameIniPath
        $record.screen = [string]$screen
        $record.logical = $OverrideLogicalProcessors
        $record.pcores = $OverridePCores
        $record.savedResolution = [string](Get-GameSettingValue $rows 'resolution')
        $record.savedRr = [string](Get-GameSettingValue $rows 'rr_mode')
    }
    if ($bb7) {
        $record.mfgWarning = [bool]($warnings -like '*Keep one proxy path*')
        $record.selected = "$(Find-MfgUnlockerDll $bin $env:VELO_MFG_UNLOCKER_DLL)".Replace($here,'{root}')
    }
    if ($checkRate -and ($profile -or $id -eq 'stock')) {
        $record.frameRate = $appliedRate
        if (-not $record.frameRate) { throw "missing frame rate for $id" }
    }
    $record
}
$scratch = [IO.Directory]::CreateTempSubdirectory('compat06-').FullName
try {
    $outputs = foreach ($case in $cases) { Run-Case $case }
    if ($outputs.Count -ne $cases.Count) { throw 'unexpected pipeline output' }
    foreach ($choice in 'full','essential','on','off') {
        $key = if ($choice -in 'on','off') { 'launcher_heatwave' } else { 'launcher_prewarm_tier' }
        $probe = Run-Case @("opt-$choice","$key=$choice")
        if (($probe.expected | ConvertTo-Json -Compress) -cne ($outputs[0].expected | ConvertTo-Json -Compress) -or
            ($probe.args -join '|') -cne ($outputs[0].args -join '|')) {
            throw "Frontier did not ignore $key=$choice"
        }
        Write-Host "PASS Frontier ignores $key=$choice"
    }
    foreach ($value in '0.5','') {
        $probe = Run-Case @("texture-bias-ini-$value",'','',"VELO_TEXTURE_BIAS=$value",'VELO_TEXTURE_BIAS=0.75')
        if ($value -and $probe.expected.VELO_TEXTURE_BIAS -cne $value) { throw 'env.ini did not override texture bias' }
        if (!$value -and $probe.expected.Contains('VELO_TEXTURE_BIAS')) { throw 'env.ini did not clear texture bias' }
        Write-Host "PASS Frontier env.ini texture bias '$value'"
    }
    $outputs | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $OutputFile
} finally {
    Remove-Item -LiteralPath $scratch -Recurse -Force
}
