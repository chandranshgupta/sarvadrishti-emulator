# Sarvadrishti.bat ka dimaag. Windows PowerShell 5.1 par chalta hai (har Windows me hota hai).
# Is file me sirf ASCII rakho: PS 5.1 bina BOM wali UTF-8 ko galat padhta hai.
# Niyam: koi bhi download, install ya Windows setting badalne se pehle user se poochho.
# SARVADRISHTI_NONINTERACTIVE=1 -> har sawaal ka jawab "no" (checks/CI ke liye).
param([string]$Mode = 'run')

$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root
$Sarvadrishti = Join-Path $Root 'target\release\sarvadrishti.exe'
$Open = Join-Path $Root 'target\release\sarvadrishti-open.exe'
$Center = Join-Path $Root 'control-center\target\release\sarvadrishti-control-center.exe'
$script:Problems = 0

function Say-Ok($m)   { Write-Host "  [ OK ] $m" -ForegroundColor Green }
function Say-Fix($m)  { Write-Host "  [FIX ] $m" -ForegroundColor Yellow }
function Say-Bad($m)  { Write-Host "  [MISS] $m" -ForegroundColor Red; $script:Problems++ }
function Say-Head($m) { Write-Host ""; Write-Host "== $m" -ForegroundColor Cyan }

function Ask($question) {
    if ($env:SARVADRISHTI_NONINTERACTIVE -or $Mode -eq 'doctor') { return $false }
    return (Read-Host "$question [y/N]") -match '^[yY]'
}

function Have($name) { return [bool](Get-Command $name -ErrorAction SilentlyContinue) }

function Refresh-Path {
    $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' +
        [Environment]::GetEnvironmentVariable('Path', 'User') + ';' + (Join-Path $env:USERPROFILE '.cargo\bin')
}

# winget se ek tool install karo (poochh kar). Winget na ho to link batao.
function Offer-Winget($id, $what, $url, $extra) {
    if ($Mode -eq 'doctor') { return }
    if (-not (Have 'winget')) { Write-Host "         install it from $url, then run this again"; return }
    if (Ask "         Install $what now with winget?") {
        $a = @('install', '--id', $id, '-e', '--accept-source-agreements', '--accept-package-agreements')
        if ($extra) { $a += @('--override', $extra) }
        & winget @a
        Refresh-Path
    }
}

function Test-Msvc {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path $vswhere)) { return $false }
    $p = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    return [bool]$p
}

function Test-WebView2 {
    $key = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
    foreach ($p in "HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\$key",
                   "HKLM:\SOFTWARE\Microsoft\EdgeUpdate\Clients\$key",
                   "HKCU:\Software\Microsoft\EdgeUpdate\Clients\$key") {
        if (Test-Path $p) { return $true }
    }
    return $false
}

function Check-Tools {
    Say-Head 'This PC'
    if ([Environment]::Is64BitOperatingSystem -and [Environment]::OSVersion.Version.Major -ge 10) { Say-Ok 'Windows 10/11, 64-bit' }
    else { Say-Bad 'Windows 10 or 11 (64-bit) is required' }

    Refresh-Path
    if (Have 'git') { Say-Ok 'Git' }
    else { Say-Bad 'Git (needed for ARM setup)'; Offer-Winget 'Git.Git' 'Git' 'https://git-scm.com' $null }

    $built = (Test-Path $Sarvadrishti) -and (Test-Path $Center)
    if (Have 'cargo') { Say-Ok "Rust: $(cargo --version)" }
    elseif ($built) { Say-Ok 'Rust not installed (programs are already built)' }
    else { Say-Bad 'Rust (needed to build)'; Offer-Winget 'Rustlang.Rustup' 'Rust' 'https://rustup.rs' $null }

    if (Test-Msvc) { Say-Ok 'Visual Studio C++ build tools' }
    elseif ($built) { Say-Ok 'C++ build tools not found (programs are already built)' }
    else {
        Say-Bad 'Visual Studio C++ build tools (needed to build, a few GB)'
        Offer-Winget 'Microsoft.VisualStudio.2022.BuildTools' 'the C++ build tools' 'https://visualstudio.microsoft.com/downloads/' `
            '--passive --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended'
    }

    if (Test-WebView2) { Say-Ok 'WebView2 runtime' }
    else { Say-Bad 'WebView2 runtime (the Control Center window)'; Offer-Winget 'Microsoft.EdgeWebView2Runtime' 'WebView2' 'https://developer.microsoft.com/microsoft-edge/webview2/' $null }
}

# Source exe se naya ho (ya exe na ho) to build. Chalta hua program overwrite nahi ho sakta.
function Test-Stale($exe, [string[]]$paths) {
    if (-not (Test-Path $exe)) { return $true }
    $built = (Get-Item $exe).LastWriteTimeUtc
    $newer = Get-ChildItem $paths -Recurse -File -ErrorAction SilentlyContinue | Where-Object { $_.LastWriteTimeUtc -gt $built } | Select-Object -First 1
    return [bool]$newer
}

function Build-One($label, $dir, $exe, $procName, [string[]]$sources) {
    if (-not (Test-Stale $exe $sources)) { Say-Ok "$label is up to date"; return }
    if ($Mode -eq 'doctor') { if (Test-Path $exe) { Say-Fix "$label is older than its source" } else { Say-Bad "$label is not built" }; return }
    if (Get-Process $procName -ErrorAction SilentlyContinue) {
        if (Test-Path $exe) { Say-Fix "$label is running; not rebuilding it now"; return }
    }
    if (-not (Have 'cargo')) { Say-Bad "$label needs building but Rust is missing"; return }
    Say-Fix "building $label (the first time takes a few minutes)"
    Push-Location $dir
    $ErrorActionPreference = 'Continue'
    & cargo build --release
    $code = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    Pop-Location
    if ($code -eq 0 -and (Test-Path $exe)) {
        (Get-Item $exe).LastWriteTimeUtc = [DateTime]::UtcNow
        Say-Ok "$label built"
    } else { Say-Bad "$label failed to build (see the messages above)" }
}

function Build-All {
    Say-Head 'Programs'
    Build-One 'sarvadrishti' $Root $Sarvadrishti 'sarvadrishti' @('crates', 'Cargo.toml', 'Cargo.lock')
    Build-One 'Control Center' (Join-Path $Root 'control-center') $Center 'sarvadrishti-control-center' @('control-center\src', 'control-center\ui', 'control-center\Cargo.toml', 'crates\sarvadrishti-trace')
}

function Check-Hypervisor {
    if (-not (Test-Path $Sarvadrishti)) { return }
    Say-Head 'Virtualization'
    $ErrorActionPreference = 'Continue'
    & $Sarvadrishti smp-probe *> $null
    $code = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    if ($code -eq 0) { Say-Ok 'Windows Hypervisor Platform works'; return }
    Say-Bad 'Windows Hypervisor Platform is not working'
    Write-Host '         Also make sure virtualization (VT-x / AMD-V) is ON in your BIOS.'
    if (Ask '         Turn on Windows Hypervisor Platform now? (asks for administrator, needs a reboot)') {
        Start-Process dism.exe -Verb RunAs -Wait -ArgumentList '/online', '/enable-feature', '/featurename:HypervisorPlatform', '/all', '/norestart'
        Write-Host '         Reboot your PC, then run this again.' -ForegroundColor Yellow
    }
}

# Settings na ho to recommended values likho (maujooda phone mile to wahi). Control Center me badal sakte ho.
function Ensure-Settings {
    $file = if ($env:SARVADRISHTI_SETTINGS) { $env:SARVADRISHTI_SETTINGS } else { Join-Path $env:LOCALAPPDATA 'sarvadrishti\settings.conf' }
    if (Test-Path $file) { Say-Ok "settings: $file"; return }
    if ($Mode -eq 'doctor') { Say-Fix 'no settings yet (created on first setup)'; return }
    $info = (& $Sarvadrishti host-info) | ConvertFrom-Json
    $p = $info.presets | Where-Object { $_.id -eq $info.recommended }
    $data = $info.suggested_data_dir
    if (-not $env:SARVADRISHTI_NONINTERACTIVE) {
        $answer = Read-Host "  Where should phone data go? Press Enter for $data"
        if ($answer.Trim()) { $data = $answer.Trim() }
    }
    $lines = @("data_dir=$data")
    if ($info.existing_phone) { $lines += "disks_dir=$($info.existing_phone)" }
    $lines += "memory_mb=$($p.memory_mb)", "vcpus=$($p.vcpus)", 'gpu=host', "max_runs_gb=$($p.max_runs_gb)", 'carve_at_exit=false', 'app_windows=true', 'setup_done=true'
    New-Item -ItemType Directory -Force (Split-Path -Parent $file) | Out-Null
    [IO.File]::WriteAllLines($file, [string[]]$lines)
    Say-Fix "settings written ($($info.recommended) profile, data in $data)"
}

function Format-Size($bytes) {
    if ($bytes -ge 1e9) { return ('{0:N1} GB' -f ($bytes / 1e9)) }
    return ('{0:N0} MB' -f ($bytes / 1e6))
}

function Get-Components { return @(((& $Sarvadrishti setup) | ConvertFrom-Json) | ForEach-Object { $_ }) }

function Install-One($c) {
    Write-Host "  installing $($c.name) ..." -ForegroundColor Yellow
    $ErrorActionPreference = 'Continue'
    & $Sarvadrishti setup install $c.id --yes
    $code = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    if ($code -eq 0) { Say-Ok "$($c.name) installed" } else { Say-Bad "$($c.name) could not be installed" }
    return ($code -eq 0)
}

# Zaroori components (aur app windows) ek hi haan me; ARM alag se, kyunki woh third-party proprietary hai.
function Setup-Components {
    if (-not (Test-Path $Sarvadrishti)) { return }
    Say-Head 'Phone components'
    Ensure-Settings
    $all = Get-Components
    foreach ($c in $all) {
        if ($c.installed) { Say-Ok $c.name }
        elseif ($c.required) { Say-Bad $c.name }
        else { Write-Host "  [ -- ] $($c.name) (optional, not installed)" }
    }
    $need = @($all | Where-Object { -not $_.installed -and ($_.required -or $_.id -eq 'scrcpy') })
    if ($need.Count -gt 0 -and $Mode -ne 'doctor') {
        $total = ($need | Measure-Object bytes -Sum).Sum
        Write-Host ''
        Write-Host "  To install: $($need.Count) item(s), $(Format-Size $total) to download."
        foreach ($c in $need) { Write-Host "    - $($c.name)  [$(Format-Size $c.bytes)]  from $($c.from)  ($($c.licence))" }
        if ($need.id -contains 'phone') { Write-Host '    The new phone also uses about 9 GB of disk.' }
        if (Ask '  Download and set these up now? (this accepts the licences listed)') {
            foreach ($c in $need) {
                if (Install-One $c) { $script:Problems = [Math]::Max(0, $script:Problems - [int]$c.required) }
                elseif ($c.required) { break }
            }
        }
    }
    $arm = Get-Components | Where-Object { $_.id -eq 'arm' }
    $phone = Get-Components | Where-Object { $_.id -eq 'phone' }
    if ($Mode -eq 'setup' -and -not $arm.installed -and $phone.installed) {
        Write-Host ''
        Write-Host '  ARM apps are optional. The translator is a third-party proprietary file with no licence granted.'
        if (Ask "  Download it ($(Format-Size $arm.bytes)) from $($arm.from) and install it on your phone? Your choice and risk") { [void](Install-One $arm) }
    }
}

function Prepare {
    Check-Tools
    Build-All
    Check-Hypervisor
    Setup-Components
}

switch ($Mode.ToLower()) {
    'doctor' {
        Prepare
        Say-Head 'Result'
        if ($script:Problems -eq 0) { Say-Ok 'everything needed is in place' } else { Say-Bad "$($script:Problems) thing(s) missing; run: Sarvadrishti.bat setup" }
        exit [int]($script:Problems -gt 0)
    }
    'setup' {
        Prepare
        exit [int]($script:Problems -gt 0)
    }
    'run' {
        Prepare
        if (-not (Test-Path $Center)) { exit 1 }
        Say-Head 'Starting'
        if (-not $env:SARVADRISHTI_NONINTERACTIVE) { Start-Process $Center }
        Say-Ok 'Control Center'
        exit 0
    }
    'phone' {
        Prepare
        if ($script:Problems -gt 0) { exit 1 }
        & $Sarvadrishti start
        exit $LASTEXITCODE
    }
    'stop'  { if (Test-Path $Sarvadrishti) { & $Sarvadrishti stop; exit $LASTEXITCODE } else { exit 1 } }
    'logs'  { & $Sarvadrishti watch; exit $LASTEXITCODE }
    'test'  { Refresh-Path; $ErrorActionPreference = 'Continue'; & cargo test --workspace; exit $LASTEXITCODE }
    default {
        Write-Host 'usage: Sarvadrishti.bat [run | phone | setup | doctor | stop | logs | test]'
        exit 2
    }
}
