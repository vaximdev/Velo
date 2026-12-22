# Auto-updates are permanently disabled for local Epoch-3 builds so upstream
# releases can never overwrite the locally built PGO binary.

$UpdateApi = ''
$UpdateDisabledMessage = 'Auto-updates disabled; check GitHub releases.'
$HubDir = Join-Path $env:LOCALAPPDATA 'velo-epoch3-frontier'

function Test-UpdateApiConfigured([string]$ApiUrl = $UpdateApi) {
    -not [string]::IsNullOrWhiteSpace($ApiUrl)
}

function Get-InstalledBuild([string]$root) {
    [pscustomobject]@{
        Version = 'epoch3-frontier'
        ShaderHash = ''
    }
}
function Get-UpdateChannel([string]$setting, $installed) { 'off' }
function Select-TrackRelease([object[]]$releases, [string]$track) { $null }
function Get-PackageAssets($r) { @() }
function Get-ReleaseTime($r) { Get-Date }
function Select-Update([object[]]$releases, $installed, [string]$channel) { $null }
function Get-ShaderVerdict([string]$releaseJson, $installed) { 'same' }
function Get-ShaderShort([string]$verdict) { '' }
function Get-ShaderNote([string]$verdict, [bool]$precompile) { '' }
function Merge-NewOptions([string]$fresh, [string]$mine) { }
function Get-GameProcesses {
    try {
        @(Get-CimInstance Win32_Process -Filter "Name='velo.exe' OR Name='velo-znver5.exe' OR Name='velo-alderlake.exe' OR Name='velo-diag.exe' OR Name='velo-bench.exe'" -ErrorAction SilentlyContinue)
    } catch { @() }
}
function Stop-HdrViewers { }
function Install-Update([string]$root, $release, [scriptblock]$say) {
    throw 'Auto-updates are disabled on this Epoch-3 build.'
}
