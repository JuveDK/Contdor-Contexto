# Antigravity Context HUD (Límite 180,000 tokens)

![Antigravity Context HUD](assets/hud_preview.png)

Barra flotante en tiempo real en **Rust puro** (`Win32 + Direct2D + DirectWrite`) para monitorear el uso exacto de tokens del chat activo en **Antigravity**, evitando superar el umbral de retención máxima de **180,000 tokens**.

## Componentes

1. **`context_hud.exe`** (`src/bin/context_hud.rs`):
   - Barra flotante arriba a la derecha (`WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`) que nunca roba foco del teclado.
   - Anclaje automático en la esquina superior derecha de la ventana de Antigravity (o del área de trabajo del monitor) + arrastre libre con persistencia en Registro (`HKCU\Software\AntigravityContextHud`).
   - Vigilancia incremental de `transcript.jsonl` en `~/.gemini/{antigravity,antigravity-ide,antigravity-cli}/brain/*/logs/` + receptor Named Pipe (`\\.\pipe\AntigravityContextHud_v1`).
   - Semáforo de presión relativo a `180,000`:
     - Verde `< 126K` · Azul `< 162K` · Ámbar `< 180K` · Naranja `≥ 180K` · Rojo `≥ 200K`.
   - Alerta única al cruzar `180,000` tokens (globo en bandeja del sistema + sonido suave).
   - Drawer desplegable (`▼`) con desglose (`Nuevo`, `Cache`, `Salida`, `Pasos`, `Checkpoints`) y los 6 chats más recientes (clic para fijar o botón `A`/`P` para volver a seguimiento automático).

2. **`context_hud_hook.exe`** (`src/bin/context_hud_hook.rs`):
   - Bridge ultrarrápido (<2 ms) para `hooks.json` (`SessionStart`, `PreInvocation`, `PreToolUse`, `PostToolUse`, `PostInvocation`, `Stop`). Emite `{"decision":"allow"}` en `PreToolUse` y `{}` en el resto.

3. **`context_hud_sidecar.exe`** (`src/bin/context_hud_sidecar.rs`):
   - Panel auxiliar (`SIDECAR_UI_ENTRYPOINT_AUX_PANE`) para Antigravity que reporta cambios de pestaña (`conversationId`) al HUD flotante en vivo.

4. **`context_hud_mcp.exe`** (`src/bin/context_hud_mcp.rs` + `plugin/mcp_config.json`):
   - Servidor MCP stdio (JSON-RPC 2.0) en Rust puro que expone `context_hud_get_active`, `context_hud_list_chats`, `context_hud_set_focus` y `context_hud_status` para consultar y fijar el chat monitoreado directamente desde Antigravity.

## Instalación y Uso

```powershell
.\install.ps1 -LaunchHud
```

Opcional: agregar `-AddStartupShortcut` para iniciar la barra automáticamente con Windows.

## Instalación desde GitHub (Plugin + MCP)

1. Clona el repositorio y compila/instala en un paso (requiere Rust en Windows):

```powershell
git clone https://github.com/JuveDK/Contdor-Contexto.git
cd Contdor-Contexto
.\install.ps1 -LaunchHud
```

Esto instala los binarios, hooks, sidecar y `mcp_config.json` en `%USERPROFILE%\.gemini\config\plugins\antigravity-context-hud\`.

2. Si solo quieres registrar el servidor MCP manualmente en otro cliente compatible:

```json
{
  "mcpServers": {
    "context-hud": {
      "command": "C:\\Users\\<TU_USUARIO>\\.gemini\\config\\plugins\\antigravity-context-hud\\context_hud_mcp.exe",
      "args": []
    }
  }
}
```
