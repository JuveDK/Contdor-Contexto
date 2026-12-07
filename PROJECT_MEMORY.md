# ⚡PROJECT_MEMORY: Antigravity Context HUD (180K)⚡
PROTOCOL=LIN.v4.0∧MJO-RA

## ◉TRONCO
- Purpose: Barra flotante arriba-derecha en Rust puro (`context_hud.exe`) + Hook Bridge (`context_hud_hook.exe`) + Sidecar Aux Pane (`context_hud_sidecar.exe`) + Servidor MCP stdio (`context_hud_mcp.exe`) para censar en tiempo real los tokens reales ocupados (`input_tokens + cache_read_tokens`) por chat y evaluar su retención efectiva real por modelo (`ModelContextProfile`), distinguiéndola del tope oculto del checkpointer de Antigravity y de la ventana teórica de API.
- Tech.Stack: Rust@2024 | windows@0.58.0 (Win32 + Direct2D + DirectWrite + DWM + Named Pipes) | notify@6.1 | tiny_http@0.12 | serde_json@1.0
- Build.Env: `CARGO_HOME=D:\.cargo` | `RUSTUP_HOME=D:\.rustup` | `CARGO_TARGET_DIR=D:\RustBuildCache\target`

## ◉RAMAS.PRINCIPALES
◉BR[ID:CORE_MODEL_TRANSCRIPT|TYPE:MAIN|ST:ACT|ROLE:SRC]
├─MAND: "src/transcript.rs"
├─DECOY: ⊗["transcript_full.jsonl", "chunks/*.jsonl", "compaction.CarriedTokens(bytes/4)", "callUsage(+CacheWrite+Output)"]
├─VER: [rustc@1.99.1]
├─DELTA: Parser incremental por byte_offset + `ModelContextProfile` en `src/model.rs` (límites reales por modelo anclados en benchmarks MRCR v2 / NoLiMa / RULER + topes reales `CASCADE_USE_EXPERIMENT_CHECKPOINTER` extraídos de `language_server.exe` + checkpoints empíricos de `transcript.jsonl`) + clamp anti-mtime futuro en `src/transcript.rs` + vigilancia no recursiva selectiva en `src/watcher.rs` (`annotations/`, `brain/`, y `.system_generated/logs/` de chats activos sin vigilar 54K archivos de `chunks/`) + hilo poller rápido en background cada `100 ms` fuera del Mutex/UI + sidecar cada `250 ms` con caché de `chat_models.json` y `active_hook.json`.
├─BLAST: Campos `input_tokens`, `cache_read_tokens`, `output_tokens` residen en eventos `PLANNER_RESPONSE` / `CHECKPOINT` de `transcript.jsonl`; `modelName` llega vía hook de Antigravity (sin grabarse en `transcript.jsonl`).
└─INV: ⊗(Releer todo el archivo en cada modificación; vigilar `brain/` con `RecursiveMode::Recursive`; bloquear el hilo UI con disco o `Shell_NotifyIconW`; confundir `callUsage` o `MaxTokens` de marketing con capacidad real de retención)

◉BR[ID:IPC_AND_HOOKS|TYPE:MAIN|ST:ACT|ROLE:SRC]
├─MAND: "src/ipc.rs"
├─DECOY: ⊗["config.json manual edit"]
├─VER: [hooks.json@Antigravity]
├─DELTA: Hook binario Rust (<2ms) escribe en Named Pipe `\\.\pipe\AntigravityContextHud_v1`, respaldo atómico `%LOCALAPPDATA%\AntigravityContextHud\active_hook.json`, historial persistente `conversation_id -> model_name` (`chat_models.json`) y `conversation_id -> workspace` (`chat_workspaces.json`) (máx. 64 chats), y evalúa `PreInvocation` contra `%LOCALAPPDATA%\AntigravityContextHud\auto_compact_ctrl.json` (`src/autocompact.rs`): al cruzar límite real (180K) con auto-compactación ON o ante solicitud manual en curso, devuelve `{"injectSteps":[{"systemMessage":{"systemMessage":"","metadata":{"user_markdown":...}}}],"terminationBehavior":"terminate"}` (0 tokens al modelo) y notifica `kind:"autocompact_pause"` por Named Pipe; emite `{"decision":"allow"}` cuando `hookEventName == "PreToolUse"` y `{}` en el resto.
├─BLAST: Plugin ubicado en `C:\Users\JDK\.gemini\config\plugins\antigravity-context-hud\`.
└─INV: ⊗(Emitir `{}` en `PreToolUse`; imprimir texto no-JSON en stdout de hooks; editar config.json a mano; interceptar turnos `/compact`)

◉BR[ID:MCP_STDIO_SERVER|TYPE:MAIN|ST:ACT|ROLE:SRC]
├─MAND: "src/bin/context_hud_mcp.rs"
├─DECOY: ⊗["stdout logs breaking JSON-RPC"]
├─VER: [mcp_config.json@Antigravity]
├─DELTA: Servidor MCP JSON-RPC 2.0 por stdio con `context_hud_get_active`, `context_hud_list_chats`, `context_hud_set_focus` (`pin`/`auto` + `auto_mode: window|activity` vía Named Pipe) y `context_hud_status` (incluye `auto_compact_180k`), enriquecido con `model_display`, `retention_limit_tokens`, `critical_limit_tokens`, `antigravity_cap_tokens` y `api_theoretical_cap_tokens` por modelo.
├─BLAST: `install.ps1` detiene procesos activos antes de copiar binarios y escribe `mcp_config.json` UTF-8 sin BOM en el directorio del plugin.
└─INV: ⊗(Escribir logs en stdout; dejar BOM UTF-8 en `mcp_config.json`)

◉BR[ID:HUD_WIN32_D2D|TYPE:ATIPICA|ST:ACT|ROLE:SRC]
├─MAND: "src/ui/mod.rs"
├─DECOY: ⊗["Ventana robando foco sin WS_EX_NOACTIVATE", "ControlType.Edit en Electron (la caja de Antigravity es ControlType.ComboBox Name='Message input')"]
├─VER: [windows@0.58.0]
├─DELTA: Usa `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED` (y `WS_EX_TOPMOST` dinámico vía `effective_topmost`: siempre encima con pincho ON, o ligado solo a Antigravity con pincho OFF), bordes Win11 `DWMWCP_ROUND`, `DWMWA_BORDER_COLOR` dinámico por umbral real del modelo activo, escala global `HUD_SCALE = 0.625` sobre base `496×54` / `496×356` (`HUD_WIDTH_DIP=310.0`, `HUD_COLLAPSED_HEIGHT_DIP=33.75`, `HUD_EXPANDED_HEIGHT_DIP=222.5`), 3 botones vectoriales derechos (`HitZone::CompactNow` en `408..432`, `HitZone::ToggleAutoCompact` en `436..460`, `HitZone::ToggleTopmost` en `464..488`), worker dedicado de compactación LIN en `src/autocompact.rs` + `src/ui/mod.rs`: ① detiene al agente activo (`stop_running_agent`), ② ejecuta `lin_compact_rs.exe --compact <transcript.jsonl>` e inyecta el nodo denso LIN v4.0 directamente en `Local\MEMORIAx_SHM` (`store_in_memoriax_shm`, 0 tokens IA), ③ escribe `"/compact"` (sin espacio final ni `VK_ESCAPE`), pulsa `Enter` para seleccionar el `[Slash Command]` `/compact` del menú de Antigravity (lo que dispara el `CHECKPOINT` real con nodos LIN v4.0 y baja el contador de tokens en el HUD) y pulsa `Enter` verificando el despacho (`read_effective_input_text`), ④ mantiene el parpadeo únicamente mientras se ejecuta la compactación y ⑤ al concluir envía `"continúa retomando donde quedaste"` ÚNICAMENTE si el agente estaba trabajando y fue interrumpido (`resume_after_compact`).
├─ATYP: Anclaje arriba-derecha usando bounds visibles DWM + monitor activo (`MonitorFromWindow`/`GetMonitorInfoW`), reservando `160` DIP a la izquierda de `[—][□][×]` (o bajando `48` DIP debajo de la barra de título en ventanas angostas); `HUD_SCALE = 0.625` mapea coordenadas base `496×54` / `496×356` a `310.0×33.75` / `310.0×222.5` DIP sincronizando `hit_test_dip` y `HUD_HEADER_NUMS_X_DIP`.
├─BLAST: Cambiar dimensiones DIP exige sincronizar `hit_test_dip` en `src/ui/renderer.rs`.
└─INV: ⊗(Robar foco de teclado al chat de Antigravity en uso normal; emitir `SendInput` si `GetForegroundWindow()` no es `Antigravity.exe`; pisar texto no vacío en `Message input`)

## Actualización 2026-11-25
- Avisos 180K para todos los chats activos (2 h) y sensado en segundo plano si alert_180k.
- Auto-compactación: ventana destino por workspace (multi-proyecto).
- lin_compact_rs integrado al workspace (Cargo workspace); install.ps1 lo compila e instala junto al plugin; resolución relativa al exe.
- Plugin instalado/registro/%LOCALAPPDATA% = parte de Antigravity, fuera del workspace (se regenera con install.ps1).
