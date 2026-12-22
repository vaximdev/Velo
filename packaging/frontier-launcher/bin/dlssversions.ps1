# DLSS and Streamline versions (Setup tab): read-only inspection of the local NVIDIA DLLs
# shipped in bin\dlss and bin\streamline. Remote unverified DLL downloads are disabled.

$DlssParts = @(
    @{ Key = 'dlss'; Name = 'DLSS Super Resolution'; Folder = 'dlss'; Files = @('nvngx_dlss.dll') },
    @{ Key = 'dlssd'; Name = 'DLSS Ray Reconstruction'; Folder = 'dlss'; Files = @('nvngx_dlssd.dll') },
    @{ Key = 'dlssg'; Name = 'DLSS Frame Generation'; Folder = 'dlss'; Files = @('nvngx_dlssg.dll'); AlsoIn = 'streamline' },
    @{ Key = 'streamline'; Name = 'NVIDIA Streamline'; Folder = 'streamline'; Files = @('sl.interposer.dll', 'sl.common.dll', 'sl.dlss_g.dll', 'sl.reflex.dll', 'sl.pcl.dll') }
)

function Get-DllVersion([string]$path) {
    if (-not (Test-Path -LiteralPath $path)) { return '' }
    $v = (Get-Item -LiteralPath $path).VersionInfo
    $s = if ($v.FileVersion) { $v.FileVersion } else { $v.ProductVersion }
    ([string]$s -replace ',\s*', '.' -replace '\s.*$', '')
}

function Restore-DlssShipped($part) {
    $keep = Join-Path (Join-Path $Bin 'dlss-backup') 'shipped'
    $n = 0
    foreach ($f in $part.Files) {
        $src = Join-Path $keep "$($part.Folder)-$f"
        if (-not (Test-Path -LiteralPath $src)) { continue }
        Copy-Item -LiteralPath $src -Destination (Join-Path (Join-Path $Bin $part.Folder) $f) -Force
        if ($part.AlsoIn -and (Test-Path -LiteralPath (Join-Path $Bin $part.AlsoIn))) {
            Copy-Item -LiteralPath $src -Destination (Join-Path (Join-Path $Bin $part.AlsoIn) $f) -Force
        }
        $n++
    }
    if ($n) { "$($part.Name): the shipped version is back." } else { "$($part.Name): never changed; nothing to put back." }
}

function Get-DlssVersionsText {
    (@($DlssParts | ForEach-Object {
        $v = Get-DllVersion (Join-Path (Join-Path $Bin $_.Folder) $_.Files[0])
        "$(($_.Name -replace '^DLSS ', '' -replace '^NVIDIA ', '')) $(if ($v) { $v } else { 'none' })"
    })) -join ', '
}

function Show-DlssVersions {
    $lines = @($DlssParts | ForEach-Object {
        $v = Get-DllVersion (Join-Path (Join-Path $Bin $_.Folder) $_.Files[0])
        "$($_.Name): $(if ($v) { $v } else { 'not installed' })"
    })
    $msg = ($lines -join "`r`n") + "`r`n`r`nRemote DLL downloads are disabled in this local build. Place verified DLLs in bin\dlss or bin\streamline manually if needed."
    [void][System.Windows.Forms.MessageBox]::Show($msg, 'DLSS and Streamline versions')
}
