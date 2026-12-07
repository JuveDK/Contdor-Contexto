@echo off
chcp 65001 >NUL
title Antigravity Context HUD (180K)
setlocal

set "PLUGIN_DIR=%USERPROFILE%\.gemini\config\plugins\antigravity-context-hud"
set "PLUGIN_EXE=%PLUGIN_DIR%\context_hud.exe"
set "CACHE_EXE=D:\RustBuildCache\target\release\context_hud.exe"
set "LOCAL_EXE=%~dp0target\release\context_hud.exe"

if exist "%PLUGIN_EXE%" (
    start "" /D "%PLUGIN_DIR%" "%PLUGIN_EXE%"
    exit /b 0
)

if exist "%CACHE_EXE%" (
    start "" /D "D:\RustBuildCache\target\release" "%CACHE_EXE%"
    exit /b 0
)

if exist "%LOCAL_EXE%" (
    start "" /D "%~dp0target\release" "%LOCAL_EXE%"
    exit /b 0
)

echo [Context HUD] Binario no instalado aun. Compilando e instalando...
set "PS_EXE=powershell.exe"
where pwsh.exe >nul 2>nul
if %errorlevel% equ 0 set "PS_EXE=pwsh.exe"

"%PS_EXE%" -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1" -LaunchHud
if %errorlevel% neq 0 (
    echo.
    echo [ERROR] No se pudo iniciar Context HUD.
    pause
    exit /b 1
)
exit /b 0
