//! Servidor MCP (Model Context Protocol, JSON-RPC 2.0 sobre stdio) en Rust puro
//! para consultar y controlar el Context HUD (180K) directamente desde Antigravity.

use antigravity_context_hud::config::{AutoFollowMode, HudConfig};
use antigravity_context_hud::ipc::{
    load_chat_models, load_chat_workspaces, load_last_hook_state, send_pipe_event,
};
use antigravity_context_hud::model::{
    compact_k, format_thousands, now_epoch_ms, workspace_display_name, ChatMetrics, HookIpcMessage,
    PIPE_NAME,
};
use antigravity_context_hud::transcript::{
    find_transcript_for_conv, load_recent_annotations, load_recent_transcripts, TranscriptCursor,
};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Threading::CreateMutexW;

const PROTOCOL_VERSION: &str = "2024-11-05";

fn load_chat_by_id(conv_id: &str) -> Option<ChatMetrics> {
    let (product, tp) = find_transcript_for_conv(conv_id)?;
    let mut cursor =
        TranscriptCursor::new(conv_id.to_string(), tp.to_string_lossy().into_owned(), product);
    cursor.sync_incremental();
    if cursor.metrics.model.is_empty()
        && let Some(model) = load_chat_models().get(conv_id)
    {
        cursor.metrics.model = model.clone();
    }
    if cursor.metrics.workspace.is_empty()
        && let Some(ws) = load_chat_workspaces().get(conv_id)
    {
        cursor.metrics.workspace = ws.clone();
    }
    if let Some(ann) = load_recent_annotations(30)
        .into_iter()
        .find(|a| a.conv_id == conv_id && !a.title.is_empty())
    {
        cursor.metrics.title = ann.title;
    }
    Some(cursor.metrics)
}

fn is_hud_running() -> bool {
    // SAFETY: Comprobación no intrusiva de mutex de instancia única del HUD.
    unsafe {
        if let Ok(h) = CreateMutexW(
            None,
            false,
            w!("Local\\AntigravityContextHud_SingleInstance_v1"),
        ) {
            let exists = GetLastError() == ERROR_ALREADY_EXISTS;
            let _ = CloseHandle(h);
            return exists;
        }
        false
    }
}

fn chat_json(m: &ChatMetrics) -> Value {
    let total = m.exact_context_tokens();
    let prof = m.profile();
    json!({
        "conversation_id": m.conversation_id,
        "short_id": m.short_id(),
        "title": m.title,
        "workspace": m.workspace,
        "model": m.model,
        "model_display": m.display_model_name(),
        "product": m.product,
        "input_tokens": m.input_tokens,
        "cache_read_tokens": m.cache_read_tokens,
        "exact_total_tokens": total,
        "exact_total_formatted": format_thousands(total),
        "output_tokens": m.output_tokens,
        "pending_tokens_est": m.pending_tokens_est,
        "live_total_tokens": m.live_total_tokens(),
        "retention_limit_tokens": prof.real_retention_tokens,
        "retention_limit_formatted": compact_k(prof.real_retention_tokens),
        "critical_limit_tokens": prof.critical_tokens,
        "antigravity_cap_tokens": prof.ag_cap_tokens,
        "api_theoretical_cap_tokens": prof.api_cap_tokens,
        "retention_percent": (m.retention_percent() * 10.0).round() / 10.0,
        "remaining_before_limit": m.remaining_before_limit(),
        "remaining_before_180k": m.remaining_before_limit(),
        "pressure_level": format!("{:?}", m.pressure()),
        "pressure_label": m.pressure_label(),
        "step_count": m.step_count,
        "checkpoint_count": m.checkpoint_count,
        "is_running": m.is_running,
        "active_tool": m.active_tool,
        "last_activity_ms": m.last_activity_ms,
        "transcript_path": m.transcript_path
    })
}

fn handle_get_active(args: &Value) -> Value {
    let requested_id = args
        .get("conversation_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let last_hook = load_last_hook_state();
    let cfg = HudConfig::load();
    let latest_ann = load_recent_annotations(1).into_iter().next();

    let resolved_id = requested_id
        .or_else(|| {
            if !cfg.auto_follow {
                cfg.pinned_conv.clone()
            } else {
                None
            }
        })
        .or_else(|| {
            if cfg.auto_mode == AutoFollowMode::ActiveWindow {
                return latest_ann
                    .as_ref()
                    .map(|a| a.conv_id.clone())
                    .or_else(|| last_hook.as_ref().map(|h| h.conversation_id.clone()));
            }
            let hook_ts = last_hook.as_ref().map(|h| h.timestamp_ms).unwrap_or(0);
            match (&last_hook, &latest_ann) {
                (Some(h), Some(a)) if a.last_view_ms > hook_ts => Some(a.conv_id.clone()),
                (Some(h), _) => Some(h.conversation_id.clone()),
                (None, Some(a)) => Some(a.conv_id.clone()),
                (None, None) => None,
            }
        });

    let mut metrics = resolved_id.as_deref().and_then(load_chat_by_id);
    if metrics.is_none() {
        let recent = load_recent_transcripts(5);
        metrics = recent
            .into_values()
            .map(|c| c.metrics)
            .max_by_key(|m| m.last_activity_ms);
    }

    if let Some(ref mut m) = metrics
        && let Some(ref hook) = last_hook
        && hook.conversation_id == m.conversation_id
    {
        if !hook.model_name.is_empty() {
            m.model = hook.model_name.clone();
        }
        if let Some(ws) = hook.workspace_paths.first() {
            let name = workspace_display_name(ws);
            if !name.is_empty() {
                m.workspace = name;
            }
        }
    }

    match metrics {
        Some(m) => json!({
            "hud_running": is_hud_running(),
            "auto_follow": cfg.auto_follow,
            "chat": chat_json(&m)
        }),
        None => json!({
            "hud_running": is_hud_running(),
            "auto_follow": cfg.auto_follow,
            "chat": null,
            "message": "No se encontraron transcripts en ~/.gemini/*/brain/"
        }),
    }
}

fn handle_list_chats(args: &Value) -> Value {
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .map(|n| n.clamp(1, 30) as usize)
        .unwrap_or(8);

    let map = load_recent_transcripts(limit);
    let known_models = load_chat_models();
    let known_workspaces = load_chat_workspaces();
    let mut chats: Vec<ChatMetrics> = map
        .into_values()
        .map(|mut c| {
            if c.metrics.model.is_empty()
                && let Some(model) = known_models.get(&c.metrics.conversation_id)
            {
                c.metrics.model = model.clone();
            }
            if c.metrics.workspace.is_empty()
                && let Some(ws) = known_workspaces.get(&c.metrics.conversation_id)
            {
                c.metrics.workspace = ws.clone();
            }
            c.metrics
        })
        .collect();
    chats.sort_by(|a, b| b.last_activity_ms.cmp(&a.last_activity_ms));

    let items: Vec<Value> = chats.iter().map(chat_json).collect();
    json!({
        "count": items.len(),
        "default_retention_limit_tokens": antigravity_context_hud::model::RETENTION_LIMIT_TOKENS,
        "chats": items
    })
}

fn handle_set_focus(args: &Value) -> Value {
    let auto_follow = args.get("auto_follow").and_then(|v| v.as_bool());
    let requested_mode = args
        .get("auto_mode")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .and_then(|s| match s {
            "window" => Some(AutoFollowMode::ActiveWindow),
            "activity" => Some(AutoFollowMode::Activity),
            _ => None,
        });
    let conv_id = args
        .get("conversation_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    let kind = match auto_follow {
        Some(true) => "auto",
        _ if requested_mode.is_some() => "auto",
        _ if !conv_id.is_empty() => "pin",
        _ => "auto",
    };

    let hook_event_name = match requested_mode {
        Some(m) => format!("McpSetFocus:{}", m.as_str()),
        None => "McpSetFocus".to_string(),
    };

    let msg = HookIpcMessage {
        kind: kind.to_string(),
        conversation_id: conv_id.clone(),
        transcript_path: String::new(),
        workspace_paths: vec![],
        model_name: String::new(),
        hook_event_name,
        tool_name: String::new(),
        termination_reason: String::new(),
        timestamp_ms: now_epoch_ms(),
    };
    let pipe_delivered = send_pipe_event(&msg);

    let mut cfg = HudConfig::load();
    if kind == "auto" {
        cfg.auto_follow = true;
        cfg.pinned_conv = None;
        if let Some(m) = requested_mode {
            cfg.auto_mode = m;
        }
    } else if !conv_id.is_empty() {
        cfg.auto_follow = false;
        cfg.pinned_conv = Some(conv_id.clone());
    }
    cfg.save();

    json!({
        "ok": true,
        "mode": kind,
        "auto_mode": cfg.auto_mode.as_str(),
        "conversation_id": conv_id,
        "pipe_delivered": pipe_delivered,
        "hud_running": is_hud_running()
    })
}

fn handle_status() -> Value {
    let cfg = HudConfig::load();
    json!({
        "hud_running": is_hud_running(),
        "pipe_name": PIPE_NAME,
        "config": {
            "auto_follow": cfg.auto_follow,
            "auto_mode": cfg.auto_mode.as_str(),
            "pinned_conv": cfg.pinned_conv,
            "alert_180k": cfg.alert_180k,
            "auto_compact_180k": cfg.auto_compact_180k,
            "always_on_top": cfg.always_on_top,
            "only_when_foreground": cfg.only_when_foreground
        },
        "last_hook": load_last_hook_state()
    })
}

fn tools_definitions() -> Value {
    json!([
        {
            "name": "context_hud_get_active",
            "description": "Obtiene el conteo exacto de tokens en vivo (input_tokens, cache_read_tokens, total, % sobre el límite real por modelo, restante, tope Antigravity/API, presión y estado) del chat activo o de un conversation_id específico.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "conversation_id": {
                        "type": "string",
                        "description": "UUID opcional del chat a inspeccionar; si se omite, consulta el chat activo actual."
                    }
                }
            }
        },
        {
            "name": "context_hud_list_chats",
            "description": "Lista los chats recientes de Antigravity con su uso de contexto en tokens, porcentaje del límite real según modelo y nivel de presión.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": {
                        "type": "integer",
                        "default": 8,
                        "description": "Número máximo de chats recientes a devolver (1-30)."
                    }
                }
            }
        },
        {
            "name": "context_hud_set_focus",
            "description": "Fija un chat específico en la barra flotante Context HUD o reactiva el modo de seguimiento automático (auto_follow).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "conversation_id": {
                        "type": "string",
                        "description": "UUID del chat a fijar en la barra HUD."
                    },
                    "auto_follow": {
                        "type": "boolean",
                        "description": "Si es true, vuelve al modo AUTO para seguir automáticamente chats activos."
                    },
                    "auto_mode": {
                        "type": "string",
                        "enum": ["window", "activity"],
                        "description": "Opcional: 'window' sigue la ventana y vista abierta en Antigravity (AV); 'activity' sigue cualquier agente procesando (AP)."
                    }
                }
            }
        },
        {
            "name": "context_hud_status",
            "description": "Verifica si la barra flotante context_hud.exe está activa, el estado del Named Pipe y el último evento recibido por hooks.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }
    ])
}

fn dispatch_tool(name: &str, args: &Value) -> (Value, bool) {
    match name {
        "context_hud_get_active" => (handle_get_active(args), false),
        "context_hud_list_chats" => (handle_list_chats(args), false),
        "context_hud_set_focus" => (handle_set_focus(args), false),
        "context_hud_status" => (handle_status(), false),
        other => (json!({ "error": format!("Herramienta desconocida: {other}") }), true),
    }
}

fn respond(out: &mut impl Write, id: Value, result: Value) {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    });
    if let Ok(line) = serde_json::to_string(&payload) {
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

fn respond_error(out: &mut impl Write, id: Value, code: i32, message: &str) {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    });
    if let Ok(line) = serde_json::to_string(&payload) {
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

fn main() {
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();

    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let Some(id) = req.get("id").cloned() else {
            // Notificación JSON-RPC (ej. `notifications/initialized`): no emitir respuesta.
            continue;
        };
        let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        match method {
            "initialize" => {
                let client_proto = params
                    .get("protocolVersion")
                    .and_then(|v| v.as_str())
                    .unwrap_or(PROTOCOL_VERSION);
                respond(
                    &mut stdout,
                    id,
                    json!({
                        "protocolVersion": client_proto,
                        "capabilities": { "tools": {} },
                        "serverInfo": {
                            "name": "context-hud",
                            "version": "0.1.0"
                        }
                    }),
                );
            }
            "ping" => respond(&mut stdout, id, json!({})),
            "tools/list" => respond(&mut stdout, id, json!({ "tools": tools_definitions() })),
            "tools/call" => {
                let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let (data, is_err) = dispatch_tool(tool_name, &args);
                let text = serde_json::to_string_pretty(&data).unwrap_or_else(|_| "{}".into());
                respond(
                    &mut stdout,
                    id,
                    json!({
                        "content": [{ "type": "text", "text": text }],
                        "isError": is_err
                    }),
                );
            }
            other => respond_error(
                &mut stdout,
                id,
                -32601,
                &format!("Método no soportado: {other}"),
            ),
        }
    }
}
