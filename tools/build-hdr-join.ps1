# Regenerates the runtime join body from the standalone pixel shader probe.
# Set DXC to the pinned compiler executable if it is not on PATH.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$dxc = if ($env:DXC) { $env:DXC } else { (Get-Command dxc).Source }
$pinned = '1.10(5607-b6a4228f)(1.10.2611.19)'
$version = (& $dxc --version) -join ' '
if ($LASTEXITCODE -ne 0 -or -not $version.Contains($pinned)) {
    throw "DXC $pinned required. Found $version"
}

$tmp = Join-Path ([IO.Path]::GetTempPath()) ("velo-hdr-join-" + [Guid]::NewGuid())
New-Item -ItemType Directory $tmp | Out-Null
Push-Location (Join-Path $root 'shaders/hdr')
try {
    $ir = Join-Path $tmp 'probe.ll'
    & $dxc -T ps_6_0 -E main -HV 2021 -O3 -Gis -Fc $ir -Fo (Join-Path $tmp 'probe.dxil') join_probe.hlsl
    if ($LASTEXITCODE -ne 0) { throw "DXC exited with $LASTEXITCODE" }
    $source = Get-Content $ir
    $resources = $source | Where-Object { $_ -match '^; \S+\s+(cbuffer|sampler|texture|UAV)\s+\S+\s+\S+\s+(CB|S|T|U)\d+' }
    $inside = $false
    $body = foreach ($line in $source) {
        if ($line -match '^define void @main') { $inside = $true }
        if ($inside) {
            $line = ($line -replace '  ; [A-Za-z_0-9]+\(.*$', '' -replace ' *; preds = .*$', '').TrimEnd()
            if ($line) { $line }
        }
        if ($inside -and $line -eq '}') { break }
    }
    if (!$body -or $body -cmatch ' fast ') { throw 'Missing function or unexpected fast-math flags' }
    $lines = @("; dxc $pinned | -T ps_6_0 -E main -HV 2021 -O3 -Gis") + $resources + $body
    $out = Join-Path $root 'crates/velo-shader/src/emit/join/hdr_join.ll'
    [IO.File]::WriteAllText($out, (($lines -join [char]10) + [char]10))
}
finally {
    Pop-Location
    Remove-Item -Recurse -Force $tmp
}
