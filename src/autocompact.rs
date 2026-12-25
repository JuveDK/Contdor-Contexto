//! Control de auto-compactación LIN en 180K (límite real del modelo) y disparo directo de
//! compactación LIN (`lin_compact_rs` + `Local\MEMORIAx_SHM` + `/compact`) mediante hooks
//! `PreInvocation` (`terminationBehavior: "terminate"`) + Windows UI Automation
//! (`IUIAutomation`) + `SendInput` Unicode (0 tokens de IA, sin tocar el portapapeles).

use crate::model::{compact_k, format_thousands, now_epoch_ms};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};
use windows::core::{PCWSTR, VARIANT};
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
    MEMORY_MAPPED_VIEW_ADDRESS,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_ALL_ACCESS};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, ExpandCollapseState_Expanded, IUIAutomation, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern, IUIAutomationTextPattern,
    IUIAutomationValuePattern, TreeScope_Descendants, UIA_ButtonControlTypeId,
    UIA_ComboBoxControlTypeId, UIA_ControlTypePropertyId, UIA_ExpandCollapsePatternId,
    UIA_InvokePatternId, UIA_NamePropertyId, UIA_TextControlTypeId, UIA_TextPatternId,
    UIA_ValuePatternId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetLastInputInfo, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, LASTINPUTINFO, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEINPUT, VIRTUAL_KEY, VK_A, VK_BACK, VK_CONTROL, VK_D, VK_ESCAPE, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetAncestor, GetClassNameW, GetCursorPos, GetForegroundWindow, IsIconic,
    SendMessageTimeoutW, SetCursorPos, SetForegroundWindow, ShowWindow, GA_ROOTOWNER, OBJID_CLIENT,
    SMTO_ABORTIFHUNG, SW_RESTORE, WM_GETOBJECT,
};

/// Expiración de una solicitud manual de pausa mientras el agente está trabajando.
pub const MANUAL_PAUSE_TTL_MS: u64 = 25_000;
/// Ventana máxima de bypass mientras se ejecuta `/compact` en un chat.
pub const COMPACT_BYPASS_TTL_MS: u64 = 120_000;
/// Cooldown mínimo entre dos interrupciones automáticas sobre el mismo chat.
pub const AUTO_COMPACT_COOLDOWN_MS: u64 = 15_000;

/// Estado atómico compartido entre `context_hud.exe` y `context_hud_hook.exe`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AutoCompactControl {
    /// Habilita la interrupción automática al alcanzar el límite real del modelo (180K).
    #[serde(default)]
    pub enabled: bool,
    /// Chat que solicitó pausa manual inmediata (botón "Compactar ahora" con agente activo).
    #[serde(default)]
    pub manual_pause_conv: Option<String>,
    /// Marca temporal (epoch ms) de la solicitud manual.
    #[serde(default)]
    pub manual_pause_at_ms: u64,
    /// Chat actualmente en curso de `/compact`: `PreInvocation` debe dejarlo pasar.
    #[serde(default)]
    pub bypassing_conv: Option<String>,
    /// Vencimiento (epoch ms) del bypass de compactación.
    #[serde(default)]
    pub bypass_until_ms: u64,
    /// Último `checkpoint_count` en que ya se disparó auto-compactación por chat (anti-bucle).
    #[serde(default)]
    pub paused_at_checkpoint: HashMap<String, u64>,
    /// Última marca temporal de disparo por chat (cooldown anti-reentrada).
    #[serde(default)]
    pub last_trigger_ms: HashMap<String, u64>,
}

/// Decisión tomada por `context_hud_hook.exe` en `PreInvocation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreInvocationDecision {
    Allow,
    PauseForCompact {
        manual: bool,
        exact_tokens: u64,
        real_limit: u64,
    },
}

/// Ruta al archivo atómico `%LOCALAPPDATA%\AntigravityContextHud\auto_compact_ctrl.json`.
pub fn control_file_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(
        PathBuf::from(base)
            .join("AntigravityContextHud")
            .join("auto_compact_ctrl.json"),
    )
}

/// Carga el archivo de control compartido (retorna valores por defecto si no existe o está corrupto).
pub fn load_control() -> AutoCompactControl {
    let Some(path) = control_file_path() else {
        return AutoCompactControl::default();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return AutoCompactControl::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

/// Persiste atómicamente `AutoCompactControl` en `%LOCALAPPDATA%`.
pub fn save_control(ctrl: &AutoCompactControl) {
    let Some(path) = control_file_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let Ok(json) = serde_json::to_string(ctrl) else {
        return;
    };
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    if fs::write(&tmp, json).is_ok() && fs::rename(&tmp, &path).is_err() {
        let _ = fs::remove_file(&path);
        let _ = fs::rename(&tmp, &path);
    }
}

/// Actualiza únicamente el toggle `enabled` preservando el resto de estado de coordinación.
pub fn sync_enabled(enabled: bool) {
    let mut ctrl = load_control();
    ctrl.enabled = enabled;
    save_control(&ctrl);
}

/// Solicita al hook `PreInvocation` pausar `conv_id` en el siguiente paso (botón manual con agente activo).
pub fn request_manual_pause(conv_id: &str) {
    let mut ctrl = load_control();
    ctrl.manual_pause_conv = Some(conv_id.to_string());
    ctrl.manual_pause_at_ms = now_epoch_ms();
    if ctrl.bypassing_conv.as_deref() == Some(conv_id) {
        ctrl.bypassing_conv = None;
        ctrl.bypass_until_ms = 0;
    }
    save_control(&ctrl);
}

/// Permite que el turno `/compact` de `conv_id` pase sin ser interceptado por `PreInvocation`.
pub fn begin_compact_bypass(conv_id: &str, ttl_ms: u64) {
    let mut ctrl = load_control();
    let now = now_epoch_ms();
    if ctrl.manual_pause_conv.as_deref() == Some(conv_id) {
        ctrl.manual_pause_conv = None;
        ctrl.manual_pause_at_ms = 0;
    }
    ctrl.bypassing_conv = Some(conv_id.to_string());
    ctrl.bypass_until_ms = now.saturating_add(ttl_ms);
    save_control(&ctrl);
}

/// Limpia los flags temporales de pausa/bypass para `conv_id` al terminar o cancelar.
pub fn clear_compact_state(conv_id: &str) {
    let mut ctrl = load_control();
    if ctrl.manual_pause_conv.as_deref() == Some(conv_id) {
        ctrl.manual_pause_conv = None;
        ctrl.manual_pause_at_ms = 0;
    }
    if ctrl.bypassing_conv.as_deref() == Some(conv_id) {
        ctrl.bypassing_conv = None;
        ctrl.bypass_until_ms = 0;
    }
    save_control(&ctrl);
}

/// Detecta si el input de usuario corresponde a un comando de compactación (nunca debe bloquearse).
pub fn is_compact_command(raw_input: &str) -> bool {
    let cleaned = raw_input
        .replace("<USER_REQUEST>", " ")
        .replace("</USER_REQUEST>", " ");
    let low = cleaned.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    low == "/compact"
        || low.starts_with("/compact ")
        || low == "/compactar"
        || low.starts_with("/compactar ")
        || low == "compact"
        || low == "compactar"
}

/// Evalúa en `PreInvocation` si el agente debe ser interrumpido para compactar.
/// Retorna `(decision, mutated)` indicando si conviene persistir los cambios en `ctrl`.
pub fn evaluate_pre_invocation(
    ctrl: &mut AutoCompactControl,
    conv_id: &str,
    last_user_input: &str,
    exact_tokens: u64,
    real_limit: u64,
    checkpoint_count: u64,
    now_ms: u64,
) -> (PreInvocationDecision, bool) {
    if conv_id.is_empty() {
        return (PreInvocationDecision::Allow, false);
    }

    // Nunca interceptar un turno que ya es `/compact`.
    if is_compact_command(last_user_input) {
        let mut changed = false;
        if ctrl.manual_pause_conv.as_deref() == Some(conv_id) {
            ctrl.manual_pause_conv = None;
            ctrl.manual_pause_at_ms = 0;
            changed = true;
        }
        let target_until = now_ms.saturating_add(COMPACT_BYPASS_TTL_MS);
        if ctrl.bypassing_conv.as_deref() != Some(conv_id) || ctrl.bypass_until_ms < target_until {
            ctrl.bypassing_conv = Some(conv_id.to_string());
            ctrl.bypass_until_ms = target_until;
            changed = true;
        }
        return (PreInvocationDecision::Allow, changed);
    }

    // 1. Pausa manual solicitada explícitamente por el botón "Compactar ahora" mientras el agente corría.
    if ctrl.manual_pause_conv.as_deref() == Some(conv_id) {
        let fresh = now_ms.saturating_sub(ctrl.manual_pause_at_ms) <= MANUAL_PAUSE_TTL_MS;
        ctrl.manual_pause_conv = None;
        ctrl.manual_pause_at_ms = 0;
        if fresh {
            ctrl.bypassing_conv = Some(conv_id.to_string());
            ctrl.bypass_until_ms = now_ms.saturating_add(COMPACT_BYPASS_TTL_MS);
            ctrl.last_trigger_ms.insert(conv_id.to_string(), now_ms);
            return (
                PreInvocationDecision::PauseForCompact {
                    manual: true,
                    exact_tokens,
                    real_limit,
                },
                true,
            );
        }
        return (PreInvocationDecision::Allow, true);
    }

    // 2. Respetar bypass activo mientras el HUD ejecuta `/compact`.
    if ctrl.bypassing_conv.as_deref() == Some(conv_id) {
        if now_ms < ctrl.bypass_until_ms {
            return (PreInvocationDecision::Allow, false);
        }
        ctrl.bypassing_conv = None;
        ctrl.bypass_until_ms = 0;
    }

    // 3. Auto-compactación al alcanzar el límite real del modelo (180K).
    if !ctrl.enabled || real_limit == 0 || exact_tokens < real_limit {
        return (PreInvocationDecision::Allow, false);
    }

    if ctrl.paused_at_checkpoint.get(conv_id) == Some(&checkpoint_count) {
        return (PreInvocationDecision::Allow, false);
    }

    if let Some(&prev_ts) = ctrl.last_trigger_ms.get(conv_id)
        && now_ms.saturating_sub(prev_ts) < AUTO_COMPACT_COOLDOWN_MS
    {
        return (PreInvocationDecision::Allow, false);
    }

    ctrl.paused_at_checkpoint
        .insert(conv_id.to_string(), checkpoint_count);
    ctrl.last_trigger_ms.insert(conv_id.to_string(), now_ms);
    if ctrl.paused_at_checkpoint.len() > 64 {
        ctrl.paused_at_checkpoint.retain(|k, _| k == conv_id);
    }
    if ctrl.last_trigger_ms.len() > 64 {
        ctrl.last_trigger_ms.retain(|k, _| k == conv_id);
    }
    ctrl.bypassing_conv = Some(conv_id.to_string());
    ctrl.bypass_until_ms = now_ms.saturating_add(COMPACT_BYPASS_TTL_MS);

    (
        PreInvocationDecision::PauseForCompact {
            manual: false,
            exact_tokens,
            real_limit,
        },
        true,
    )
}

/// Genera la respuesta JSON oficial de `PreInvocation` que frena el loop del agente con 0 tokens al modelo.
pub fn build_pre_invocation_terminate_json(
    manual: bool,
    exact_tokens: u64,
    real_limit: u64,
) -> String {
    let md = if manual {
        "⚡ **Context HUD:** pausa solicitada para ejecutar `/compact` y continuar automáticamente…".to_string()
    } else {
        format!(
            "⚡ **Context HUD:** límite alcanzado ({} / {}). Pausando para ejecutar `/compact` y continuar automáticamente…",
            format_thousands(exact_tokens),
            compact_k(real_limit)
        )
    };
    serde_json::json!({
        "injectSteps": [
            {
                "systemMessage": {
                    "systemMessage": "",
                    "metadata": {
                        "user_markdown": md
                    }
                }
            }
        ],
        "terminationBehavior": "terminate"
    })
    .to_string()
}

/// Reconoce con precisión el botón de cancelación activo en el compositor de Antigravity.
pub fn is_cancel_button_name(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    low == "cancel"
        || low.starts_with("cancel (")
        || low == "cancelar"
        || low.starts_with("cancelar (")
        || low == "stop"
        || low.starts_with("stop (")
        || low == "detener"
        || low.starts_with("detener (")
}

/// Devuelve milisegundos transcurridos desde la última entrada física de teclado o ratón.
pub fn user_idle_ms() -> u64 {
    let mut lii = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: Estructura inicializada con `cbSize` válido.
    unsafe {
        if GetLastInputInfo(&mut lii).as_bool() {
            let now = GetTickCount();
            return now.wrapping_sub(lii.dwTime) as u64;
        }
    }
    0
}

/// Sesión RAII de COM + Windows UI Automation para uso en el hilo worker dedicado.
pub struct UiaSession {
    uia: IUIAutomation,
    need_uninit: bool,
}

impl UiaSession {
    pub fn new() -> Result<Self, String> {
        // SAFETY: Inicialización COM estándar para hilo worker y creación de `CUIAutomation`.
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let need_uninit = hr.is_ok();
            let uia: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(|e| {
                    if need_uninit {
                        CoUninitialize();
                    }
                    format!("No se pudo iniciar UI Automation: {e}")
                })?;
            Ok(Self { uia, need_uninit })
        }
    }

    /// Localiza la caja de entrada del chat (`Message input`) en `hwnd`, despertando Electron si hace falta.
    pub fn find_message_input(&self, hwnd: HWND) -> Result<IUIAutomationElement, String> {
        if let Some(el) = self.try_find_message_input_once(hwnd) {
            return Ok(el);
        }
        wake_electron_accessibility(hwnd);
        for _ in 0..5 {
            thread::sleep(Duration::from_millis(160));
            if let Some(el) = self.try_find_message_input_once(hwnd) {
                return Ok(el);
            }
        }
        Err("No se encontró la caja de chat ('Message input') en Antigravity.".to_string())
    }

    fn try_find_message_input_once(&self, hwnd: HWND) -> Option<IUIAutomationElement> {
        // SAFETY: Consultas COM UIA de solo lectura sobre el árbol de accesibilidad de `hwnd`.
        unsafe {
            let root = self.uia.ElementFromHandle(hwnd).ok()?;

            // 1) Búsqueda estructural agnóstica al idioma: el compositor de Antigravity es un
            //    `div[role="combobox" contenteditable="true"]` (`ControlType.ComboBox`, focusable,
            //    habilitado y con clase `cursor-text`). Funciona en cualquier idioma (ES, EN, RU, etc.).
            let cb_var = VARIANT::from(UIA_ComboBoxControlTypeId.0);
            if let Ok(cond) = self.uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &cb_var)
                && let Ok(arr) = root.FindAll(TreeScope_Descendants, &cond)
                && let Ok(len) = arr.Length()
            {
                let mut fallback: Option<(i32, IUIAutomationElement)> = None;
                for i in 0..len {
                    let Ok(el) = arr.GetElement(i) else {
                        continue;
                    };
                    let enabled = el.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(false);
                    let focusable = el
                        .CurrentIsKeyboardFocusable()
                        .map(|b| b.as_bool())
                        .unwrap_or(false);
                    let Ok(rect) = el.CurrentBoundingRectangle() else {
                        continue;
                    };
                    let w = rect.right - rect.left;
                    let h = rect.bottom - rect.top;
                    if !enabled || !focusable || w < 120 || h < 16 {
                        continue;
                    }
                    let cls = el
                        .CurrentClassName()
                        .map(|b| b.to_string())
                        .unwrap_or_default();
                    if cls.contains("cursor-text") {
                        return Some(el);
                    }
                    if fallback.as_ref().is_none_or(|(best_y, _)| rect.top > *best_y) {
                        fallback = Some((rect.top, el));
                    }
                }
                if let Some((_, el)) = fallback {
                    return Some(el);
                }
            }

            // 2) Respaldo secundario por nombre accesible conocido.
            for label in ["Message input", "Entrada de mensaje"] {
                let name_var = VARIANT::from(label);
                if let Ok(cond) = self.uia.CreatePropertyCondition(UIA_NamePropertyId, &name_var)
                    && let Ok(el) = root.FindFirst(TreeScope_Descendants, &cond)
                {
                    return Some(el);
                }
            }
            None
        }
    }

    /// Lee el valor textual actual del elemento vía `IUIAutomationValuePattern`.
    pub fn read_value(&self, el: &IUIAutomationElement) -> Option<String> {
        // SAFETY: Consulta estándar de `IUIAutomationValuePattern`.
        unsafe {
            let vp: IUIAutomationValuePattern =
                el.GetCurrentPatternAs(UIA_ValuePatternId).ok()?;
            let bstr = vp.CurrentValue().ok()?;
            Some(bstr.to_string())
        }
    }

    /// Lee el texto visible de `Message input` combinando `ValuePattern`, `TextPattern` e hijos `Text`,
    /// filtrando los placeholders nativos (`"Message input"`, `"Ask anything..."`).
    pub fn read_effective_input_text(&self, el: &IUIAutomationElement) -> String {
        let own_name = unsafe {
            el.CurrentName()
                .map(|b| b.to_string().trim().to_ascii_lowercase())
                .unwrap_or_default()
        };
        let is_placeholder_or_self = |s: &str| {
            let low = s.trim().to_ascii_lowercase();
            is_input_placeholder(&low) || (!own_name.is_empty() && low == own_name)
        };
        if let Some(val) = self.read_value(el) {
            let trimmed = val.trim();
            if !trimmed.is_empty() && !is_placeholder_or_self(trimmed) {
                return trimmed.to_string();
            }
        }
        // SAFETY: Consulta de `IUIAutomationTextPattern::DocumentRange` e hijos `ControlType.Text`.
        unsafe {
            if let Ok(tp) = el.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                && let Ok(range) = tp.DocumentRange()
                && let Ok(bstr) = range.GetText(512)
            {
                let txt = bstr.to_string();
                let trimmed = txt.trim();
                if !trimmed.is_empty() && !is_placeholder_or_self(trimmed) {
                    return trimmed.to_string();
                }
            }

            let text_type = VARIANT::from(UIA_TextControlTypeId.0);
            if let Ok(cond) = self
                .uia
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &text_type)
                && let Ok(arr) = el.FindAll(TreeScope_Descendants, &cond)
                && let Ok(len) = arr.Length()
            {
                let mut parts = Vec::new();
                for i in 0..len {
                    if let Ok(item) = arr.GetElement(i)
                        && let Ok(name) = item.CurrentName()
                    {
                        let s = name.to_string();
                        let t = s.trim();
                        if !t.is_empty() && !is_placeholder_or_self(t) {
                            parts.push(t.to_string());
                        }
                    }
                }
                if !parts.is_empty() {
                    return parts.join(" ");
                }
            }
        }
        String::new()
    }

    /// Indica si el `ComboBox` `Message input` tiene desplegado el menú popup de autocompletado (`/` o `@`).
    pub fn is_input_popup_expanded(&self, el: &IUIAutomationElement) -> bool {
        // SAFETY: Consulta estándar de `IUIAutomationExpandCollapsePattern`.
        unsafe {
            if let Ok(ec) =
                el.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                && let Ok(state) = ec.CurrentExpandCollapseState()
            {
                return state == ExpandCollapseState_Expanded;
            }
        }
        false
    }

    /// Busca el botón `Cancel (Ctrl+D)` en la ventana de Antigravity (indica turno en ejecución).
    pub fn find_cancel_button(&self, hwnd: HWND) -> Option<IUIAutomationElement> {
        // SAFETY: Enumeración UIA de controles `Button` descendientes de `hwnd`.
        unsafe {
            let root = self.uia.ElementFromHandle(hwnd).ok()?;
            let btn_type = VARIANT::from(UIA_ButtonControlTypeId.0);
            let cond = self
                .uia
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &btn_type)
                .ok()?;
            let arr = root.FindAll(TreeScope_Descendants, &cond).ok()?;
            let len = arr.Length().ok()?;
            for i in 0..len {
                if let Ok(item) = arr.GetElement(i)
                    && let Ok(name) = item.CurrentName()
                    && is_cancel_button_name(&name.to_string())
                    && item.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(false)
                {
                    return Some(item);
                }
            }
            None
        }
    }

    /// Busca un botón explícito de envío (`Send` / `Submit`) junto a `Message input` si está visible y habilitado.
    pub fn find_send_button(&self, hwnd: HWND) -> Option<IUIAutomationElement> {
        // SAFETY: Enumeración UIA de controles `Button` descendientes de `hwnd`.
        unsafe {
            let root = self.uia.ElementFromHandle(hwnd).ok()?;
            let btn_type = VARIANT::from(UIA_ButtonControlTypeId.0);
            let cond = self
                .uia
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &btn_type)
                .ok()?;
            let arr = root.FindAll(TreeScope_Descendants, &cond).ok()?;
            let len = arr.Length().ok()?;
            for i in 0..len {
                if let Ok(item) = arr.GetElement(i)
                    && let Ok(name) = item.CurrentName()
                    && is_send_button_name(&name.to_string())
                    && item.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(false)
                {
                    return Some(item);
                }
            }
            None
        }
    }

    /// Indica si el chat visible en `hwnd` muestra actualmente el botón `Cancel (Ctrl+D)`.
    pub fn is_cancel_button_present(&self, hwnd: HWND) -> bool {
        if self.find_cancel_button(hwnd).is_some() {
            return true;
        }
        if self.try_find_message_input_once(hwnd).is_none() {
            wake_electron_accessibility(hwnd);
            thread::sleep(Duration::from_millis(250));
            return self.find_cancel_button(hwnd).is_some();
        }
        false
    }

    /// Pulsa el botón `Cancel (Ctrl+D)` vía `IUIAutomationInvokePattern`.
    pub fn click_cancel_button(&self, hwnd: HWND) -> bool {
        let Some(btn) = self.find_cancel_button(hwnd) else {
            return false;
        };
        // SAFETY: Invocación estándar de patrón UIA sobre botón habilitado.
        unsafe {
            if let Ok(inv) = btn.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
            {
                return inv.Invoke().is_ok();
            }
        }
        false
    }

    /// Detiene inmediatamente al agente en ejecución combinando `InvokePattern` sobre `Cancel (Ctrl+D)`,
    /// el atajo nativo `Ctrl+D` con foco en Antigravity y espera verificada hasta que `Cancel (Ctrl+D)` desaparezca.
    pub fn stop_running_agent<F>(
        &self,
        hwnd: HWND,
        allow_restore: bool,
        max_wait: Duration,
        is_cancelled: F,
    ) -> Result<(), String>
    where
        F: Fn() -> bool,
    {
        if !self.is_cancel_button_present(hwnd) {
            return Ok(());
        }

        let _ = ensure_antigravity_foreground(hwnd, allow_restore);

        let start = Instant::now();
        let mut step: u32 = 0;
        while start.elapsed() < max_wait {
            if is_cancelled() {
                return Err("Compactación cancelada.".to_string());
            }
            if !self.is_cancel_button_present(hwnd) {
                thread::sleep(Duration::from_millis(160));
                if !self.is_cancel_button_present(hwnd) {
                    return Ok(());
                }
            }

            // 1. Intentar `InvokePattern` directo sobre el botón `Cancel (Ctrl+D)`.
            let _ = self.click_cancel_button(hwnd);
            thread::sleep(Duration::from_millis(140));
            if !self.is_cancel_button_present(hwnd) {
                return Ok(());
            }

            // 2. Enviar el atajo nativo anunciado por el botón (`Cancel (Ctrl+D)` -> `Ctrl+D`).
            if ensure_antigravity_foreground(hwnd, allow_restore).is_ok() {
                if let Ok(input_el) = self.find_message_input(hwnd) {
                    // SAFETY: `SetFocus` UIA sobre el elemento `Message input` antes de `Ctrl+D`.
                    unsafe {
                        let _ = input_el.SetFocus();
                    }
                    thread::sleep(Duration::from_millis(40));
                }
                if is_hwnd_foreground_or_owned(hwnd) {
                    let _ = send_ctrl_key(VK_D);
                }
            }

            // 3. Si tras varios ciclos sigue activo, pulsar físicamente el centro de `Cancel (Ctrl+D)` restaurando el cursor.
            if step >= 2
                && let Some(btn) = self.find_cancel_button(hwnd)
                && is_hwnd_foreground_or_owned(hwnd)
            {
                let _ = click_element_center(&btn);
            }

            step = step.saturating_add(1);
            thread::sleep(Duration::from_millis(240));
        }

        if !self.is_cancel_button_present(hwnd) {
            Ok(())
        } else {
            Err("No se pudo detener al agente activo (el botón Cancel sigue presente).".to_string())
        }
    }

    /// Enfoca `Message input` de `hwnd`, limpia o valida la caja, escribe `command` y confirma su envío real.
    pub fn send_chat_command(
        &self,
        hwnd: HWND,
        command: &str,
        is_slash_command: bool,
        require_empty: bool,
        allow_restore: bool,
        guard: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        let check = |typed: bool| -> Result<(), String> {
            if guard() {
                Ok(())
            } else {
                if typed {
                    let _ = clear_focused_input_box(hwnd);
                }
                Err("Cambiaste de chat: se canceló el envío para no escribir en otro chat.".to_string())
            }
        };
        check(false)?;
        ensure_antigravity_foreground(hwnd, allow_restore)?;

        // Jamás escribir mientras el botón `Cancel (Ctrl+D)` siga activo (Antigravity bloquea Enter en ese estado).
        if self.is_cancel_button_present(hwnd) {
            return Err("El agente aún no termina de detenerse (Cancel activo).".to_string());
        }

        let input_el = self.find_message_input(hwnd)?;
        // SAFETY: `SetFocus` UIA sobre el elemento `Message input`.
        unsafe {
            let _ = input_el.SetFocus();
        }
        thread::sleep(Duration::from_millis(90));

        if !is_hwnd_foreground_or_owned(hwnd) {
            return Err("El foco cambió a otra ventana antes de escribir.".to_string());
        }

        // Inspeccionar si ya hay texto residual en la caja.
        let existing = self.read_effective_input_text(&input_el);
        if !existing.is_empty() {
            if is_compact_command(&existing) || !require_empty {
                // Limpiar residuo previo de `/compact` que haya quedado sin enviar.
                clear_focused_input_box(hwnd)?;
                thread::sleep(Duration::from_millis(90));
            } else {
                return Err("La caja de texto del chat tiene un borrador del usuario sin enviar.".to_string());
            }
        }

        if !is_hwnd_foreground_or_owned(hwnd) {
            return Err("El foco cambió a otra ventana antes de escribir.".to_string());
        }

        // Para slash commands (`/compact`), escribir `/compact` sin espacio final para que Antigravity
        // despliegue el menú de Slash Commands, pulsar Enter para seleccionar el `[Slash Command]` `/compact`
        // (que es lo que dispara el `CHECKPOINT` real y baja el contador de tokens) y pulsar Enter para enviarlo.
        let text_to_type = if is_slash_command {
            command.trim_end().to_string()
        } else {
            command.to_string()
        };

        check(false)?;
        send_unicode_text(&text_to_type)?;

        if is_slash_command {
            // 1) Esperar a que se abra el menú de Slash Commands y pulsar Enter para elegir `/compact`.
            thread::sleep(Duration::from_millis(180));
            if !is_hwnd_foreground_or_owned(hwnd) {
                return Err("Se perdió el foco antes de seleccionar /compact.".to_string());
            }
            // Entrada 1 = /compact nativo (NO); entrada 2 = skill LIN compact (SÍ); entrada 3 = compactar (NO).
            check(true)?;
            thread::sleep(Duration::from_millis(90));
            send_enter_key()?;
            thread::sleep(Duration::from_millis(160));

            // 2) Pulsar Enter para despachar el `[Slash Command]` ya seleccionado y verificar envío.
            for attempt in 0..4 {
                if !is_hwnd_foreground_or_owned(hwnd) {
                    ensure_antigravity_foreground(hwnd, allow_restore)?;
                    // SAFETY: `SetFocus` UIA sobre `Message input` tras recuperar foreground.
                    unsafe {
                        let _ = input_el.SetFocus();
                    }
                    thread::sleep(Duration::from_millis(60));
                }

                check(true)?;
                if attempt == 3
                    && let Some(send_btn) = self.find_send_button(hwnd)
                    // SAFETY: Obtención e invocación de `IUIAutomationInvokePattern` sobre botón `Send`.
                    && let Ok(inv) = unsafe {
                        send_btn.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    }
                {
                    // SAFETY: Invocación COM de botón `Send` habilitado.
                    let _ = unsafe { inv.Invoke() };
                } else {
                    send_enter_key()?;
                }

                thread::sleep(Duration::from_millis(240));

                // Verificar si el comando ya fue despachado:
                // 1) Apareció el botón `Cancel (Ctrl+D)` (turno en marcha), o
                // 2) La caja `Message input` quedó completamente vacía (volvió al placeholder).
                if self.is_cancel_button_present(hwnd) {
                    return Ok(());
                }
                let rem = self.read_effective_input_text(&input_el);
                if rem.is_empty() && !self.is_input_popup_expanded(&input_el) {
                    return Ok(());
                }
            }

            let rem_final = self.read_effective_input_text(&input_el);
            if rem_final.is_empty() || self.is_cancel_button_present(hwnd) {
                return Ok(());
            }
            return Err("El comando quedó en la barra de texto y Antigravity no confirmó el envío.".to_string());
        } else {
            thread::sleep(Duration::from_millis(90));
            for _ in 0..3 {
                if !is_hwnd_foreground_or_owned(hwnd) {
                    return Err("Se perdió el foco antes de confirmar el mensaje.".to_string());
                }
                check(true)?;
                send_enter_key()?;
                thread::sleep(Duration::from_millis(200));
                if self.is_cancel_button_present(hwnd)
                    || self.read_effective_input_text(&input_el).is_empty()
                {
                    return Ok(());
                }
            }
        }

        Ok(())
    }
}

impl Drop for UiaSession {
    fn drop(&mut self) {
        if self.need_uninit {
            // SAFETY: Balancea `CoInitializeEx` exitoso en el mismo hilo.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn is_hwnd_foreground_or_owned(target: HWND) -> bool {
    // SAFETY: Consulta de ventana en primer plano Win32.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        if fg == target {
            return true;
        }
        let owner = GetAncestor(fg, GA_ROOTOWNER);
        owner == target
    }
}

/// Despierta el árbol de accesibilidad perezoso de Chromium/Electron usando `WM_GETOBJECT(OBJID_CLIENT)`.
fn wake_electron_accessibility(hwnd: HWND) {
    struct Children(Vec<HWND>);
    unsafe extern "system" fn enum_child(child: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` apunta a `Children` en stack durante `EnumChildWindows`.
        unsafe {
            let list = &mut *(lparam.0 as *mut Children);
            let mut buf = [0u16; 96];
            let n = GetClassNameW(child, &mut buf);
            if n > 0 {
                let cls = String::from_utf16_lossy(&buf[..n as usize]);
                if cls.contains("Chrome_RenderWidgetHostHWND") {
                    list.0.push(child);
                }
            }
        }
        BOOL(1)
    }

    let mut children = Children(Vec::new());
    // SAFETY: Llamadas Win32 estándar de enumeración y `WM_GETOBJECT` con timeout corto.
    unsafe {
        let mut res: usize = 0;
        let _ = SendMessageTimeoutW(
            hwnd,
            WM_GETOBJECT,
            WPARAM(0),
            LPARAM(OBJID_CLIENT.0 as isize),
            SMTO_ABORTIFHUNG,
            600,
            Some(&mut res),
        );
        let _ = EnumChildWindows(
            hwnd,
            Some(enum_child),
            LPARAM(&mut children as *mut Children as isize),
        );
        for ch in children.0 {
            let mut ch_res: usize = 0;
            let _ = SendMessageTimeoutW(
                ch,
                WM_GETOBJECT,
                WPARAM(0),
                LPARAM(OBJID_CLIENT.0 as isize),
                SMTO_ABORTIFHUNG,
                600,
                Some(&mut ch_res),
            );
        }
    }
}

fn send_unicode_text(text: &str) -> Result<(), String> {
    let mut inputs: Vec<INPUT> = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    if inputs.is_empty() {
        return Ok(());
    }
    // SAFETY: Buffer contiguo de `INPUT` válidos para `SendInput`.
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err("SendInput no pudo entregar todos los caracteres al chat.".to_string());
    }
    Ok(())
}

fn send_enter_key() -> Result<(), String> {
    send_virtual_key(VK_RETURN)
}

fn send_virtual_key(vk: VIRTUAL_KEY) -> Result<(), String> {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: KEYBD_EVENT_FLAGS(0),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    // SAFETY: Par estándar de pulsación/liberación de tecla virtual.
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err("SendInput no pudo enviar la tecla virtual.".to_string());
    }
    Ok(())
}

fn send_ctrl_key(vk: VIRTUAL_KEY) -> Result<(), String> {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CONTROL,
                    wScan: 0,
                    dwFlags: KEYBD_EVENT_FLAGS(0),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: KEYBD_EVENT_FLAGS(0),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CONTROL,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    // SAFETY: Combinación estándar `Ctrl + tecla` vía `SendInput`.
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err("SendInput no pudo enviar la combinación Ctrl.".to_string());
    }
    Ok(())
}

fn ensure_antigravity_foreground(hwnd: HWND, allow_restore: bool) -> Result<(), String> {
    // SAFETY: Comprobaciones Win32 sobre `hwnd` de Antigravity.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            if allow_restore {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                thread::sleep(Duration::from_millis(220));
            } else {
                return Err("Ventana de Antigravity minimizada.".to_string());
            }
        }
        let _ = SetForegroundWindow(hwnd);
    }
    let deadline = Instant::now() + Duration::from_millis(750);
    while Instant::now() < deadline {
        if is_hwnd_foreground_or_owned(hwnd) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(35));
    }
    Err("Antigravity no pudo recibir el foco de ventana para enviar el comando.".to_string())
}

fn clear_focused_input_box(hwnd: HWND) -> Result<(), String> {
    if !is_hwnd_foreground_or_owned(hwnd) {
        return Err("No se puede limpiar Message input sin foco en Antigravity.".to_string());
    }
    let _ = send_virtual_key(VK_ESCAPE);
    thread::sleep(Duration::from_millis(50));
    send_ctrl_key(VK_A)?;
    thread::sleep(Duration::from_millis(40));
    send_virtual_key(VK_BACK)?;
    Ok(())
}

fn click_element_center(el: &IUIAutomationElement) -> bool {
    // SAFETY: Lectura de `CurrentBoundingRectangle` y clic físico restaurando la posición del cursor.
    unsafe {
        let Ok(rc): Result<RECT, _> = el.CurrentBoundingRectangle() else {
            return false;
        };
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w <= 2 || h <= 2 {
            return false;
        }
        let cx = rc.left + w / 2;
        let cy = rc.top + h / 2;
        let mut prev = POINT::default();
        let had_prev = GetCursorPos(&mut prev).is_ok();
        let _ = SetCursorPos(cx, cy);
        let inputs = [
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_LEFTDOWN,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_LEFTUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
        ];
        let sent = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        if had_prev {
            let _ = SetCursorPos(prev.x, prev.y);
        }
        sent as usize == inputs.len()
    }
}

/// Reconoce los textos placeholder nativos de la caja `Message input` / `Entrada de mensaje` de Antigravity.
pub fn is_input_placeholder(text: &str) -> bool {
    let low = text.trim().to_ascii_lowercase();
    low.is_empty()
        || low == "message input"
        || low == "entrada de mensaje"
        || low.starts_with("ask anything")
        || low.starts_with("pregunta")
        || low.contains("@ to mention")
        || low.contains("@ para mencionar")
        || low.contains("/ for actions")
        || low.contains("/ para acciones")
}

/// Reconoce botones de envío (`Send` / `Submit` / `Enviar`) del compositor de Antigravity.
pub fn is_send_button_name(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    low == "send"
        || low == "send message"
        || low.starts_with("send (")
        || low == "submit"
        || low == "enviar"
        || low == "enviar mensaje"
        || low.starts_with("enviar (")
}

const DEFAULT_LIN_COMPACT_EXE: &str = r"D:\RustBuildCache\target\release\lin_compact_rs.exe";

/// Localiza `lin_compact_rs.exe`: junto al ejecutable actual (plugin instalado) y, como respaldo, en el target de build.
fn resolve_lin_compact_exe() -> Option<PathBuf> {
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("lin_compact_rs.exe")));
    sibling
        .into_iter()
        .chain(std::iter::once(PathBuf::from(DEFAULT_LIN_COMPACT_EXE)))
        .find(|p| p.is_file())
}

/// Ejecuta el motor de compactación determinista en Rust (`lin_compact_rs.exe --compact <transcript>`)
/// y persiste el nodo denso LIN v4.0 directamente en `Local\MEMORIAx_SHM` (Zero-Copy SHM, 0 tokens de IA).
pub fn execute_lin_compaction_pipeline(conv_id: &str, workspace: &str, transcript_path: &str) {
    let resolved_transcript = if !transcript_path.trim().is_empty()
        && Path::new(transcript_path).exists()
    {
        PathBuf::from(transcript_path)
    } else if !conv_id.trim().is_empty()
        && let Some(user_profile) = std::env::var_os("USERPROFILE")
    {
        PathBuf::from(user_profile)
            .join(".gemini")
            .join("antigravity")
            .join("brain")
            .join(conv_id)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl")
    } else {
        return;
    };

    if !resolved_transcript.exists() {
        return;
    }

    let Some(exe_path) = resolve_lin_compact_exe() else {
        return;
    };
    let exe_path = exe_path.as_path();

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(output) = Command::new(exe_path)
        .arg("--compact")
        .arg(&resolved_transcript)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return;
    };

    if !output.status.success() || output.stdout.is_empty() {
        return;
    }

    let lin_nodes = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if lin_nodes.is_empty() {
        return;
    }

    // Guardar copia determinista local de la última compactación LIN en `%LOCALAPPDATA%\AntigravityContextHud\last_lin_compact.md`
    if let Some(ctrl_path) = control_file_path()
        && let Some(dir) = ctrl_path.parent()
    {
        let _ = fs::create_dir_all(dir);
        let _ = fs::write(dir.join("last_lin_compact.md"), &lin_nodes);
    }

    // Persistir en `Local\MEMORIAx_SHM` en microsegundos (protocolo Toggle-Phase CMD=1 STORE).
    let payload = serde_json::json!({
        "source": "lin_compact_hud_rs",
        "conv_id": conv_id,
        "workspace": workspace,
        "lin_v4_summary": lin_nodes,
        "timestamp_ms": now_epoch_ms(),
    })
    .to_string();
    let _ = store_in_memoriax_shm(payload.as_bytes());
}

/// Almacena un bloque en `Local\MEMORIAx_SHM` usando el protocolo nativo Toggle-Phase (`0x584D4853`, CMD=1).
pub fn store_in_memoriax_shm(payload: &[u8]) -> Option<u64> {
    if payload.is_empty() {
        return None;
    }
    let map_wide: Vec<u16> = "Local\\MEMORIAx_SHM\0".encode_utf16().collect();
    let evt_wide: Vec<u16> = "Local\\MEMORIAx_Evt_Req\0".encode_utf16().collect();

    // SAFETY: Apertura de FileMapping y Event de `MEMORIAx_SHM` con validación de punteros y cierre RAII.
    unsafe {
        let Ok(h_map) = OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(map_wide.as_ptr()))
        else {
            return None;
        };
        if h_map.is_invalid() {
            return None;
        }

        let view: MEMORY_MAPPED_VIEW_ADDRESS =
            MapViewOfFile(h_map, FILE_MAP_ALL_ACCESS, 0, 0, 65_536);
        if view.Value.is_null() {
            let _ = CloseHandle(h_map);
            return None;
        }

        let buf = view.Value as *mut u8;
        let cur_state = std::ptr::read_unaligned(buf.add(4) as *const u32);
        let req_phase: u32 = if cur_state == 2 { 3 } else { 1 };
        let expected: u32 = req_phase + 1;
        let plen = payload.len().min(4000);

        // Header `<IIIIQQ`: magic(0x584D4853), req_phase, cmd(1=STORE), len, arg1(0), arg2(0)
        std::ptr::write_unaligned(buf as *mut u32, 0x584D_4853);
        std::ptr::write_unaligned(buf.add(4) as *mut u32, req_phase);
        std::ptr::write_unaligned(buf.add(8) as *mut u32, 1u32);
        std::ptr::write_unaligned(buf.add(12) as *mut u32, plen as u32);
        std::ptr::write_unaligned(buf.add(16) as *mut u64, 0u64);
        std::ptr::write_unaligned(buf.add(24) as *mut u64, 0u64);
        std::ptr::copy_nonoverlapping(payload.as_ptr(), buf.add(32), plen);

        if let Ok(h_evt) = OpenEventW(EVENT_ALL_ACCESS, false, PCWSTR(evt_wide.as_ptr()))
            && !h_evt.is_invalid()
        {
            let _ = SetEvent(h_evt);
            let _ = CloseHandle(h_evt);
        }

        let deadline = Instant::now() + Duration::from_millis(35);
        let mut assigned_id = None;
        while Instant::now() < deadline {
            let st = std::ptr::read_volatile(buf.add(4) as *const u32);
            if st == expected {
                let id = std::ptr::read_unaligned(buf.add(16) as *const u64);
                if id > 0 {
                    assigned_id = Some(id);
                }
                break;
            }
            if st == 0x8000_0000 {
                break;
            }
            std::hint::spin_loop();
        }

        let _ = UnmapViewOfFile(view);
        let _ = CloseHandle(h_map);
        assigned_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_compact_commands_and_cancel_buttons() {
        assert!(is_compact_command("/compact"));
        assert!(is_compact_command("  /COMPACT  "));
        assert!(is_compact_command("<USER_REQUEST>\n/compact\n</USER_REQUEST>"));
        assert!(is_compact_command("/compactar"));
        assert!(!is_compact_command("continúa"));
        assert!(!is_compact_command("hola amigo"));

        assert!(is_cancel_button_name("Cancel (Ctrl+D)"));
        assert!(is_cancel_button_name("Cancel"));
        assert!(is_cancel_button_name("Detener"));
        assert!(!is_cancel_button_name("Start Voice mode"));
        assert!(!is_cancel_button_name("Add context"));

        assert!(is_input_placeholder(""));
        assert!(is_input_placeholder("Message input"));
        assert!(is_input_placeholder("Ask anything, @ to mention, / for actions"));
        assert!(!is_input_placeholder("/compact"));
        assert!(!is_input_placeholder("continúa"));

        assert!(is_send_button_name("Send"));
        assert!(is_send_button_name("Send message"));
        assert!(!is_send_button_name("Cancel (Ctrl+D)"));
    }

    #[test]
    fn pre_invocation_triggers_once_per_checkpoint_and_never_blocks_compact_turn() {
        let mut ctrl = AutoCompactControl {
            enabled: true,
            ..Default::default()
        };

        // Por debajo del límite: permitir.
        let (dec0, _) =
            evaluate_pre_invocation(&mut ctrl, "conv-1", "haz algo", 179_000, 180_000, 0, 1_000);
        assert_eq!(dec0, PreInvocationDecision::Allow);

        // Al cruzar 180K: pausar y activar bypass + sello de checkpoint 0.
        let (dec1, changed1) =
            evaluate_pre_invocation(&mut ctrl, "conv-1", "haz algo", 181_000, 180_000, 0, 2_000);
        assert!(changed1);
        assert_eq!(
            dec1,
            PreInvocationDecision::PauseForCompact {
                manual: false,
                exact_tokens: 181_000,
                real_limit: 180_000,
            }
        );

        // Durante el turno `/compact` siguiente: SIEMPRE permitir.
        let (dec2, _) =
            evaluate_pre_invocation(&mut ctrl, "conv-1", "/compact", 181_000, 180_000, 0, 3_000);
        assert_eq!(dec2, PreInvocationDecision::Allow);

        // Incluso si expira el bypass, el mismo checkpoint 0 NO vuelve a disparar en bucle.
        let (dec3, _) = evaluate_pre_invocation(
            &mut ctrl,
            "conv-1",
            "continúa",
            181_000,
            180_000,
            0,
            200_000,
        );
        assert_eq!(dec3, PreInvocationDecision::Allow);

        // Tras un nuevo checkpoint (1) y volver a cruzar 180K: vuelve a disparar.
        let (dec4, _) = evaluate_pre_invocation(
            &mut ctrl,
            "conv-1",
            "otra tarea",
            182_000,
            180_000,
            1,
            220_000,
        );
        assert_eq!(
            dec4,
            PreInvocationDecision::PauseForCompact {
                manual: false,
                exact_tokens: 182_000,
                real_limit: 180_000,
            }
        );
    }

    #[test]
    fn manual_pause_works_even_when_auto_compact_is_disabled() {
        let mut ctrl = AutoCompactControl {
            enabled: false,
            manual_pause_conv: Some("conv-2".to_string()),
            manual_pause_at_ms: 10_000,
            ..Default::default()
        };

        let (dec, changed) =
            evaluate_pre_invocation(&mut ctrl, "conv-2", "trabajando", 45_000, 180_000, 0, 11_000);
        assert!(changed);
        assert_eq!(
            dec,
            PreInvocationDecision::PauseForCompact {
                manual: true,
                exact_tokens: 45_000,
                real_limit: 180_000,
            }
        );
        assert!(ctrl.manual_pause_conv.is_none());
        assert_eq!(ctrl.bypassing_conv.as_deref(), Some("conv-2"));
    }

    #[test]
    fn pre_invocation_terminate_json_is_valid_zero_token_hook_payload() {
        let raw = build_pre_invocation_terminate_json(false, 181_500, 180_000);
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["terminationBehavior"], "terminate");
        assert_eq!(v["injectSteps"][0]["systemMessage"]["systemMessage"], "");
        let md = v["injectSteps"][0]["systemMessage"]["metadata"]["user_markdown"]
            .as_str()
            .unwrap();
        assert!(md.contains("181,500") && md.contains("180K") && md.contains("/compact"));
    }
}
