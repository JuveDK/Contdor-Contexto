<#
.SYNOPSIS
Compila en Release e instala el plugin `antigravity-context-hud` y lanza la barra HUD.
#>
param(
    [switch]$SkipBuild,
    [switch]$LaunchHud,
    [switch]$AddStartupShortcut
)

$ErrorActionPreference = "Stop"
foreach ($cand in @(
    "D:\.rustup\toolchains\stable-x86_64-pc-windows-gnu\bin",
    "D:\.cargo\bin",
    "$env:USERPROFILE\.cargo\bin"
)) {
    if (Test-Path $cand) {
        $env:PATH = "$cand;$env:PATH"
    }
}
$RepoRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$TargetDir = if ($env:CARGO_TARGET_DIR) { Join-Path $env:CARGO_TARGET_DIR "release" } else { Join-Path $RepoRoot "target\release" }
$PluginDest = Join-Path $env:USERPROFILE ".gemini\config\plugins\antigravity-context-hud"
$SidecarDest = Join-Path $PluginDest "sidecars\context_hud"

if (-not $SkipBuild) {
    Push-Location $RepoRoot
    try {
        cargo build --release
    } finally {
        Pop-Location
    }
}

Get-Process -Name "context_hud" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 250

New-Item -ItemType Directory -Force -Path $PluginDest | Out-Null
New-Item -ItemType Directory -Force -Path $SidecarDest | Out-Null

function Install-BinarySafe {
    param([string]$Src, [string]$Dst, [string]$ProcName, [switch]$RestartProc)
    Get-ChildItem -Path "$Dst.old*" -ErrorAction SilentlyContinue | ForEach-Object {
        Remove-Item -Force $_.FullName -ErrorAction SilentlyContinue
    }
    if (Test-Path $Dst) {
        $h1 = (Get-FileHash -Path $Src -Algorithm SHA256).Hash
        $h2 = (Get-FileHash -Path $Dst -Algorithm SHA256).Hash
        if ($h1 -eq $h2) { return }
        if ($ProcName) {
            Get-Process -Name $ProcName -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
            Start-Sleep -Milliseconds 300
        }
    }
    Copy-Item -Force $Src $Dst
}

Copy-Item -Force (Join-Path $RepoRoot "plugin\plugin.json") (Join-Path $PluginDest "plugin.json")
$HookExeEscaped = (Join-Path $PluginDest "context_hud_hook.exe").Replace("\", "\\")
$HooksRaw = [System.IO.File]::ReadAllText((Join-Path $RepoRoot "plugin\hooks.json"))
$HooksUpdated = $HooksRaw.Replace('"context_hud_hook.exe"', "`"$HookExeEscaped`"")
[System.IO.File]::WriteAllText((Join-Path $PluginDest "hooks.json"), $HooksUpdated, [System.Text.UTF8Encoding]::new($false))

$SidecarExePath = Join-Path $SidecarDest "context_hud_sidecar.exe"
$SidecarExeEscaped = $SidecarExePath.Replace("\", "\\")
$SidecarRaw = [System.IO.File]::ReadAllText((Join-Path $RepoRoot "plugin\sidecars\context_hud\sidecar.json"))
$SidecarUpdated = $SidecarRaw.Replace('"./context_hud_sidecar.exe"', "`"$SidecarExeEscaped`"")
[System.IO.File]::WriteAllText((Join-Path $SidecarDest "sidecar.json"), $SidecarUpdated, [System.Text.UTF8Encoding]::new($false))

Install-BinarySafe (Join-Path $TargetDir "context_hud.exe") (Join-Path $PluginDest "context_hud.exe") "context_hud" -RestartProc
Install-BinarySafe (Join-Path $TargetDir "context_hud_hook.exe") (Join-Path $PluginDest "context_hud_hook.exe") "context_hud_hook" -RestartProc
Install-BinarySafe (Join-Path $TargetDir "context_hud_mcp.exe") (Join-Path $PluginDest "context_hud_mcp.exe") "context_hud_mcp"
Install-BinarySafe (Join-Path $TargetDir "context_hud_sidecar.exe") (Join-Path $SidecarDest "context_hud_sidecar.exe") "context_hud_sidecar"

$McpExeEscaped = (Join-Path $PluginDest "context_hud_mcp.exe").Replace("\", "\\")
$McpConfigContent = @"
{
  "mcpServers": {
    "context-hud": {
      "command": "$McpExeEscaped",
      "args": [],
      "tools": {
        "context_hud_get_active": { "eager": true },
        "context_hud_list_chats": { "eager": true },
        "context_hud_set_focus": { "eager": true },
        "context_hud_status": { "eager": true }
      }
    }
  }
}
"@
[System.IO.File]::WriteAllText((Join-Path $PluginDest "mcp_config.json"), $McpConfigContent + "`n", [System.Text.UTF8Encoding]::new($false))

Write-Host "Plugin instalado en: $PluginDest" -ForegroundColor Green

if ($AddStartupShortcut) {
    $StartupDir = [Environment]::GetFolderPath("Startup")
    $ShortcutPath = Join-Path $StartupDir "AntigravityContextHUD.lnk"
    $Wsh = New-Object -ComObject WScript.Shell
    $Sc = $Wsh.CreateShortcut($ShortcutPath)
    $Sc.TargetPath = (Join-Path $PluginDest "context_hud.exe")
    $Sc.WorkingDirectory = $PluginDest
    $Sc.Description = "Antigravity Live Context HUD (180K)"
    $Sc.Save()
    Write-Host "Acceso directo de inicio creado: $ShortcutPath" -ForegroundColor Cyan
}

if ($LaunchHud) {
    $HudExe = Join-Path $PluginDest "context_hud.exe"
    try {
        Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{
            CommandLine = "`"$HudExe`""
            CurrentDirectory = $PluginDest
        } | Out-Null
    } catch {
        Start-Process -FilePath $HudExe -WorkingDirectory $PluginDest
    }
    Write-Host "context_hud.exe iniciado." -ForegroundColor Cyan
}
