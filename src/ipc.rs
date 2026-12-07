//! Puente IPC por Windows Named Pipe (`\\.\pipe\AntigravityContextHud_v1`)
//! con respaldo atómico en `%LOCALAPPDATA%\AntigravityContextHud\active_hook.json`.

use crate::model::{HookIpcMessage, PIPE_NAME};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_WRITE, OPEN_EXISTING, ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};

/// Ruta al archivo de estado persistente del último hook para arranque en frío del HUD.
pub fn active_hook_state_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(
        PathBuf::from(base)
            .join("AntigravityContextHud")
            .join("active_hook.json"),
    )
}

/// Ruta persistente del mapa `conversation_id -> model_name` capturado por hooks.
pub fn chat_models_path() -> Option<PathBuf> {
    local_app_data_file("chat_models.json")
}

/// Ruta persistente del mapa `conversation_id -> workspace` capturado por hooks.
pub fn chat_workspaces_path() -> Option<PathBuf> {
    local_app_data_file("chat_workspaces.json")
}

fn local_app_data_file(name: &str) -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("AntigravityContextHud").join(name))
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct ChatKvStore {
    #[serde(default, alias = "entries")]
    models: std::collections::HashMap<String, ChatKvEntry>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
struct ChatKvEntry {
    #[serde(alias = "value")]
    model_name: String,
    updated_ms: u64,
}

fn load_kv_map(path: Option<PathBuf>) -> std::collections::HashMap<String, String> {
    let Some(path) = path else {
        return std::collections::HashMap::new();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return std::collections::HashMap::new();
    };
    let Ok(store) = serde_json::from_str::<ChatKvStore>(&raw) else {
        return std::collections::HashMap::new();
    };
    store
        .models
        .into_iter()
        .filter(|(k, v)| !k.trim().is_empty() && !v.model_name.trim().is_empty())
        .map(|(k, v)| (k, v.model_name))
        .collect()
}

fn record_kv_entry(path: Option<PathBuf>, conversation_id: &str, value: &str) {
    let conv = conversation_id.trim();
    let val = value.trim();
    if conv.is_empty() || val.is_empty() {
        return;
    }
    let Some(path) = path else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let mut store = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<ChatKvStore>(&raw).ok())
        .unwrap_or_default();

    let now = crate::model::now_epoch_ms();
    let already_same_recent = store
        .models
        .get(conv)
        .is_some_and(|e| e.model_name == val && now.saturating_sub(e.updated_ms) < 30_000);
    if already_same_recent && path.exists() {
        return;
    }

    store.models.insert(
        conv.to_string(),
        ChatKvEntry {
            model_name: val.to_string(),
            updated_ms: now,
        },
    );

    if store.models.len() > 64 {
        let mut entries: Vec<(String, ChatKvEntry)> = store.models.into_iter().collect();
        entries.sort_by(|a, b| b.1.updated_ms.cmp(&a.1.updated_ms));
        entries.truncate(64);
        store.models = entries.into_iter().collect();
    }

    if let Ok(json) = serde_json::to_string_pretty(&store) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok()
            && std::fs::rename(&tmp, &path).is_err()
        {
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

/// Carga el historial persistente de `conversation_id -> model_name`.
pub fn load_chat_models() -> std::collections::HashMap<String, String> {
    load_kv_map(chat_models_path())
}

/// Persiste el último modelo visto para un chat (tope de 64 entradas recientes, escritura atómica).
pub fn record_chat_model(conversation_id: &str, model_name: &str) {
    record_kv_entry(chat_models_path(), conversation_id, model_name);
}

/// Carga el historial persistente de `conversation_id -> workspace`.
pub fn load_chat_workspaces() -> std::collections::HashMap<String, String> {
    load_kv_map(chat_workspaces_path())
}

/// Persiste el workspace asociado a un chat (tope de 64 entradas recientes, escritura atómica).
pub fn record_chat_workspace(conversation_id: &str, workspace: &str) {
    record_kv_entry(chat_workspaces_path(), conversation_id, workspace);
}

/// Guarda atómicamente el último evento de hook en disco (escritura temporal + rename).
pub fn save_last_hook_state(msg: &HookIpcMessage) {
    if !msg.conversation_id.is_empty() {
        if !msg.model_name.is_empty() {
            record_chat_model(&msg.conversation_id, &msg.model_name);
        }
        if let Some(first_ws) = msg.workspace_paths.first() {
            let ws_name = crate::model::workspace_display_name(first_ws);
            if !ws_name.is_empty() {
                record_chat_workspace(&msg.conversation_id, &ws_name);
            }
        }
    }
    let Some(path) = active_hook_state_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let Ok(bytes) = serde_json::to_vec(msg) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if let Ok(mut f) = fs::File::create(&tmp)
        && f.write_all(&bytes).is_ok()
    {
        let _ = fs::rename(&tmp, &path);
    }
}

/// Lee el último estado de hook persistido (usado al iniciar el HUD).
pub fn load_last_hook_state() -> Option<HookIpcMessage> {
    let path = active_hook_state_path()?;
    let data = fs::read(path).ok()?;
    serde_json::from_slice(&data).ok()
}

/// Envía un evento por Named Pipe al HUD en <1 ms. Si el HUD no está corriendo, retorna sin error.
pub fn send_pipe_event(msg: &HookIpcMessage) -> bool {
    let Ok(mut json) = serde_json::to_string(msg) else {
        return false;
    };
    json.push('\n');

    let pipe_w: Vec<u16> = PIPE_NAME.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `pipe_w` es UTF-16 válido terminado en NUL; el handle se cierra inmediatamente tras escribir.
    unsafe {
        let mut handle = HANDLE::default();
        for attempt in 0..3 {
            match CreateFileW(
                PCWSTR(pipe_w.as_ptr()),
                FILE_GENERIC_WRITE.0,
                Default::default(),
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            ) {
                Ok(h) if h != INVALID_HANDLE_VALUE => {
                    handle = h;
                    break;
                }
                _ => {
                    if attempt < 2 && GetLastError() == ERROR_PIPE_BUSY {
                        let _ = WaitNamedPipeW(PCWSTR(pipe_w.as_ptr()), 25);
                        continue;
                    }
                    return false;
                }
            }
        }
        if handle.0.is_null() || handle == INVALID_HANDLE_VALUE {
            return false;
        }

        let bytes = json.as_bytes();
        let mut written = 0u32;
        let ok = WriteFile(handle, Some(bytes), Some(&mut written), None).is_ok();
        let _ = CloseHandle(handle);
        ok
    }
}

/// Inicia dos hilos servidores Named Pipe en paralelo para evitar ventanas sin instancia escuchando.
pub fn spawn_pipe_server<F>(on_message: F)
where
    F: Fn(HookIpcMessage) + Send + Sync + 'static,
{
    let shared_cb = Arc::new(on_message);
    for _ in 0..2 {
        let cb = Arc::clone(&shared_cb);
        std::thread::spawn(move || {
            let pipe_w: Vec<u16> = PIPE_NAME.encode_utf16().chain(std::iter::once(0)).collect();
            loop {
                // SAFETY: Contrato estándar Win32 para Named Pipe síncrono en hilo servidor dedicado.
                unsafe {
                    let h_pipe: HANDLE = CreateNamedPipeW(
                        PCWSTR(pipe_w.as_ptr()),
                        windows::Win32::Storage::FileSystem::PIPE_ACCESS_INBOUND,
                        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                        4,
                        0,
                        8192,
                        0,
                        None,
                    );
                    if h_pipe == INVALID_HANDLE_VALUE {
                        std::thread::sleep(std::time::Duration::from_millis(250));
                        continue;
                    }

                    let connected = match ConnectNamedPipe(h_pipe, None) {
                        Ok(()) => true,
                        Err(e) => e.code().0 as u32 == ERROR_PIPE_CONNECTED.0,
                    };

                    if connected {
                        let mut buf = [0u8; 4096];
                        let mut payload = Vec::new();
                        loop {
                            let mut bytes_read = 0u32;
                            let ok =
                                ReadFile(h_pipe, Some(&mut buf), Some(&mut bytes_read), None).is_ok();
                            if !ok || bytes_read == 0 {
                                break;
                            }
                            payload.extend_from_slice(&buf[..bytes_read as usize]);
                            if payload.len() > 65_536 {
                                break;
                            }
                        }
                        let _ = DisconnectNamedPipe(h_pipe);
                        let _ = CloseHandle(h_pipe);

                        if !payload.is_empty() {
                            let text = String::from_utf8_lossy(&payload);
                            for line in text.lines() {
                                let trimmed = line.trim();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                if let Ok(msg) = serde_json::from_str::<HookIpcMessage>(trimmed) {
                                    cb(msg);
                                }
                            }
                        }
                    } else {
                        let _ = CloseHandle(h_pipe);
                    }
                }
            }
        });
    }
}
