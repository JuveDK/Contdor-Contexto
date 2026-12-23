//! Modelos centrales de métricas de contexto, umbrales y mensajes IPC.

use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// Límite máximo de retención configurado por el usuario (180,000 tokens).
pub const RETENTION_LIMIT_TOKENS: u64 = 450_000;
/// Umbral de compactación recomendada en protocolo LIN.
pub const COMPACT_THRESHOLD_TOKENS: u64 = 480_000;
/// Umbral aproximado donde Antigravity auto-compacta en prosa.
pub const AUTO_COMPACT_THRESHOLD_TOKENS: u64 = 500_000;

/// Perfil de capacidad efectiva real, umbral crítico y tope oculto de Antigravity por modelo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelContextProfile {
    /// Nombre corto legible del modelo o familia.
    pub display_name: &'static str,
    /// Límite real de retención efectiva donde conviene compactar para evitar pérdida de precisión.
    pub real_retention_tokens: u64,
    /// Umbral crítico antes del recorte automático del host.
    pub critical_tokens: u64,
    /// Tope donde el checkpointer oculto de Antigravity dispara CHECKPOINT/auto-compactación.
    pub ag_cap_tokens: u64,
    /// Ventana teórica publicada por el proveedor / API (0 si es desconocida).
    pub api_cap_tokens: u64,
}

/// Formatea un conteo de tokens en miles compactos (ej. `180K`, `256K`, `1024K`, `131K`).
pub fn compact_k(tokens: u64) -> String {
    if tokens == 0 {
        return "?".to_string();
    }
    let k = (tokens + 500) / 1_000;
    format!("{k}K")
}

/// Resuelve el perfil real de contexto por modelo combinando benchmarks de retención efectiva
/// (MRCR v2 / NoLiMa / RULER), topes reales del checkpointer de `language_server.exe`
/// y evidencia empírica en `transcript.jsonl`.
pub fn model_profile(model_name: &str) -> ModelContextProfile {
    let m = model_name.trim().to_ascii_lowercase();
    if m.contains("gpt-oss") || m.contains("gpt_oss") {
        return ModelContextProfile {
            display_name: "GPT-OSS 120B",
            real_retention_tokens: 64_000,
            critical_tokens: 72_000,
            ag_cap_tokens: 80_000,
            api_cap_tokens: 131_072,
        };
    }
    if m.contains("gemini-3.1-flash-image") {
        return ModelContextProfile {
            display_name: "Gemini 3.1 Flash Image",
            real_retention_tokens: 48_000,
            critical_tokens: 56_000,
            ag_cap_tokens: 65_536,
            api_cap_tokens: 65_536,
        };
    }
    if m.contains("gemini-3.1-flash-lite") {
        return ModelContextProfile {
            display_name: "Gemini 3.1 Flash Lite",
            real_retention_tokens: 100_000,
            critical_tokens: 115_000,
            ag_cap_tokens: 128_000,
            api_cap_tokens: 1_048_576,
        };
    }
    if m.contains("gemini-2.5-pro") || m.contains("gemini-for-google-2p5-pro") {
        return ModelContextProfile {
            display_name: "Gemini 2.5 Pro",
            real_retention_tokens: 100_000,
            critical_tokens: 115_000,
            ag_cap_tokens: 128_000,
            api_cap_tokens: 1_048_576,
        };
    }
    if m.contains("gemini-2.5") || m.contains("gemini-for-google-2p5") {
        return ModelContextProfile {
            display_name: "Gemini 2.5 Flash",
            real_retention_tokens: 100_000,
            critical_tokens: 115_000,
            ag_cap_tokens: 128_000,
            api_cap_tokens: 1_048_576,
        };
    }
    if m.contains("gemini-3-flash") {
        return ModelContextProfile {
            display_name: "Gemini 3 Flash",
            real_retention_tokens: 100_000,
            critical_tokens: 115_000,
            ag_cap_tokens: 128_000,
            api_cap_tokens: 1_048_576,
        };
    }
    if m.contains("gemini-3.1-pro") {
        return ModelContextProfile {
            display_name: "Gemini 3.1 Pro",
            real_retention_tokens: 128_000,
            critical_tokens: 160_000,
            ag_cap_tokens: 256_000,
            api_cap_tokens: 1_048_576,
        };
    }
    if m.contains("gemini-3-pro") {
        return ModelContextProfile {
            display_name: "Gemini 3 Pro",
            real_retention_tokens: 128_000,
            critical_tokens: 160_000,
            ag_cap_tokens: 256_000,
            api_cap_tokens: 1_048_576,
        };
    }
    if m.contains("gemini-3.5") {
        return ModelContextProfile {
            display_name: "Gemini 3.5 Flash",
            real_retention_tokens: 128_000,
            critical_tokens: 160_000,
            ag_cap_tokens: 256_000,
            api_cap_tokens: 1_048_576,
        };
    }
    if m.contains("gemini-3.6") {
        return ModelContextProfile {
            display_name: "Gemini 3.6 Flash",
            real_retention_tokens: 160_000,
            critical_tokens: 200_000,
            ag_cap_tokens: 256_000,
            api_cap_tokens: 1_048_576,
        };
    }
    if m.contains("gemini-3.7") {
        return ModelContextProfile {
            display_name: "Gemini 3.7 Flash",
            real_retention_tokens: 160_000,
            critical_tokens: 200_000,
            ag_cap_tokens: 256_000,
            api_cap_tokens: 1_048_576,
        };
    }
    if m.contains("gemini-3.8") {
        return ModelContextProfile {
            display_name: "Gemini 3.8 Flash",
            real_retention_tokens: 160_000,
            critical_tokens: 200_000,
            ag_cap_tokens: 256_000,
            api_cap_tokens: 1_048_576,
        };
    }
    if m.contains("gemini-4-neon") {
        return ModelContextProfile {
            display_name: "Gemini 4 Neon",
            real_retention_tokens: 450_000,
            critical_tokens: 480_000,
            ag_cap_tokens: 512_000,
            api_cap_tokens: 1_048_576,
        };
    }
    if m.contains("gemini-4-helium") {
        return ModelContextProfile {
            display_name: "Gemini 4 Helium",
            real_retention_tokens: 450_000,
            critical_tokens: 480_000,
            ag_cap_tokens: 512_000,
            api_cap_tokens: 1_048_576,
        };
    }
    if m.contains("gemini-4-hydrogen") {
        return ModelContextProfile {
            display_name: "Gemini 4 Hydrogen",
            real_retention_tokens: 450_000,
            critical_tokens: 480_000,
            ag_cap_tokens: 512_000,
            api_cap_tokens: 1_048_576,
        };
    }
    if m.contains("gemini-4-argon") {
        return ModelContextProfile {
            display_name: "Gemini 4 Argon",
            real_retention_tokens: 450_000,
            critical_tokens: 480_000,
            ag_cap_tokens: 512_000,
            api_cap_tokens: 1_048_576,
        };
    }
    if m.contains("gemini-4-carbon") {
        return ModelContextProfile {
            display_name: "Gemini 4 Carbon",
            real_retention_tokens: 450_000,
            critical_tokens: 480_000,
            ag_cap_tokens: 512_000,
            api_cap_tokens: 1_048_576,
        };
    }
    if m.contains("orchestrator") {
        return ModelContextProfile {
            display_name: "Orchestrator",
            real_retention_tokens: 450_000,
            critical_tokens: 480_000,
            ag_cap_tokens: 512_000,
            api_cap_tokens: 1_048_576,
        };
    }
    if m.contains("gemini-4") {
        return ModelContextProfile {
            display_name: "Gemini 4",
            real_retention_tokens: 450_000,
            critical_tokens: 480_000,
            ag_cap_tokens: 512_000,
            api_cap_tokens: 1_048_576,
        };
    }
    if m.contains("claude-opus-4-6") || m.contains("claude-opus-4.6") {
        return ModelContextProfile {
            display_name: "Claude Opus 4.6",
            real_retention_tokens: 128_000,
            critical_tokens: 148_000,
            ag_cap_tokens: 160_000,
            api_cap_tokens: 1_000_000,
        };
    }
    if m.contains("claude-sonnet-4-6") || m.contains("claude-sonnet-4.6") {
        return ModelContextProfile {
            display_name: "Claude Sonnet 4.6",
            real_retention_tokens: 128_000,
            critical_tokens: 148_000,
            ag_cap_tokens: 160_000,
            api_cap_tokens: 1_000_000,
        };
    }
    if m.contains("claude-opus-5-5") || m.contains("claude-opus-5.5") {
        return ModelContextProfile {
            display_name: "Claude Opus 5.5",
            real_retention_tokens: 450_000,
            critical_tokens: 480_000,
            ag_cap_tokens: 512_000,
            api_cap_tokens: 1_000_000,
        };
    }
    if m.contains("claude-sonnet-5-5") || m.contains("claude-sonnet-5.5") {
        return ModelContextProfile {
            display_name: "Claude Sonnet 5.5",
            real_retention_tokens: 450_000,
            critical_tokens: 480_000,
            ag_cap_tokens: 512_000,
            api_cap_tokens: 1_000_000,
        };
    }
    if m.contains("claude-opus-4-8") || m.contains("claude-opus-4.8") {
        return ModelContextProfile {
            display_name: "Claude Opus 4.8",
            real_retention_tokens: 450_000,
            critical_tokens: 480_000,
            ag_cap_tokens: 512_000,
            api_cap_tokens: 1_000_000,
        };
    }
    if m.contains("claude-opus-4-5") || m.contains("claude-opus-4.5") {
        return ModelContextProfile {
            display_name: "Claude Opus 4.5",
            real_retention_tokens: 128_000,
            critical_tokens: 160_000,
            ag_cap_tokens: 160_000,
            api_cap_tokens: 200_000,
        };
    }
    if m.contains("claude-sonnet-4-5") || m.contains("claude-sonnet-4.5") {
        return ModelContextProfile {
            display_name: "Claude Sonnet 4.5",
            real_retention_tokens: 128_000,
            critical_tokens: 160_000,
            ag_cap_tokens: 160_000,
            api_cap_tokens: 200_000,
        };
    }
    if m.contains("claude-haiku-4-5") || m.contains("claude-haiku-4.5") {
        return ModelContextProfile {
            display_name: "Claude Haiku 4.5",
            real_retention_tokens: 128_000,
            critical_tokens: 160_000,
            ag_cap_tokens: 160_000,
            api_cap_tokens: 200_000,
        };
    }
    if m.contains("claude-") {
        return ModelContextProfile {
            display_name: "Claude 4",
            real_retention_tokens: 128_000,
            critical_tokens: 160_000,
            ag_cap_tokens: 160_000,
            api_cap_tokens: 200_000,
        };
    }
    if m.contains("glm-5.2") || m.contains("glm5") {
        return ModelContextProfile {
            display_name: "GLM-5.2",
            real_retention_tokens: 128_000,
            critical_tokens: 160_000,
            ag_cap_tokens: 256_000,
            api_cap_tokens: 1_000_000,
        };
    }
    ModelContextProfile {
        display_name: "Estándar (sin modelo)",
        real_retention_tokens: RETENTION_LIMIT_TOKENS,
        critical_tokens: COMPACT_THRESHOLD_TOKENS,
        ag_cap_tokens: 512_000,
        api_cap_tokens: 0,
    }
}

/// Nombre del Named Pipe local para comunicación instantánea Hook/Sidecar -> HUD.
pub const PIPE_NAME: &str = r"\\.\pipe\AntigravityContextHud_v1";

/// Nivel de presión de contexto relativo al límite de 180,000 tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PressureLevel {
    /// < 70% (< 126,000)
    Safe,
    /// 70% .. 89% (126,000 .. 161,999)
    Moderate,
    /// 90% .. 99% (162,000 .. 179,999)
    Approaching,
    /// >= 100% (>= 180,000) — alcanzó el límite de retención
    Warn180K,
    /// >= 200,000 — peligro inmediato de auto-compactación
    Critical200K,
}

impl PressureLevel {
    /// Evalúa el nivel de presión dado el total de tokens.
    pub fn from_tokens(total: u64) -> Self {
        if total >= COMPACT_THRESHOLD_TOKENS {
            Self::Critical200K
        } else if total >= RETENTION_LIMIT_TOKENS {
            Self::Warn180K
        } else if total >= (RETENTION_LIMIT_TOKENS * 90) / 100 {
            Self::Approaching
        } else if total >= (RETENTION_LIMIT_TOKENS * 70) / 100 {
            Self::Moderate
        } else {
            Self::Safe
        }
    }

    /// Etiqueta corta para la barra HUD.
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Safe => "ÓPTIMO",
            Self::Moderate => "MEDIO",
            Self::Approaching => "CASI 180K",
            Self::Warn180K => "≥180K COMPACTAR",
            Self::Critical200K => "CRÍTICO ≥200K",
        }
    }
}

/// Métricas vivas de un chat individual en Antigravity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMetrics {
    pub conversation_id: String,
    pub transcript_path: String,
    pub product: String,
    pub title: String,
    pub workspace: String,
    pub model: String,
    /// Tokens nuevos de entrada del último paso `PLANNER_RESPONSE`/`CHECKPOINT`.
    pub input_tokens: u64,
    /// Tokens leídos de caché del último paso `PLANNER_RESPONSE`/`CHECKPOINT`.
    pub cache_read_tokens: u64,
    /// Tokens generados de salida en ese último paso.
    pub output_tokens: u64,
    /// Estimación de tokens agregados después del último `PLANNER_RESPONSE` (pasos en curso).
    pub pending_tokens_est: u64,
    pub step_count: u64,
    pub checkpoint_count: u64,
    pub active_tool: Option<String>,
    pub is_running: bool,
    pub last_activity_ms: u64,
    /// Marca temporal de la última vista real del usuario en Antigravity (`annotations/*.pbtxt` o foco).
    #[serde(default)]
    pub last_view_ms: u64,
    /// Marca si ya se disparó alerta de 180K en el ciclo actual (se reinicia si compacta).
    pub alerted_180k: bool,
    /// `true` tras un `CHECKPOINT` mientras llega el primer `PLANNER_RESPONSE` con conteo exacto post-compactación.
    #[serde(default)]
    pub post_compact_estimated: bool,
}

impl ChatMetrics {
    pub fn new(conversation_id: String, transcript_path: String, product: String) -> Self {
        Self {
            conversation_id,
            transcript_path,
            product,
            title: String::new(),
            workspace: String::new(),
            model: String::new(),
            input_tokens: 0,
            cache_read_tokens: 0,
            output_tokens: 0,
            pending_tokens_est: 0,
            step_count: 0,
            checkpoint_count: 0,
            active_tool: None,
            is_running: false,
            last_activity_ms: now_epoch_ms(),
            last_view_ms: 0,
            alerted_180k: false,
            post_compact_estimated: false,
        }
    }
}

impl PressureLevel {
    /// Evalúa presión respecto a los umbrales reales del modelo activo.
    pub fn from_tokens_for(total: u64, real_limit: u64, critical_limit: u64) -> Self {
        let warn_limit = real_limit.max(1);
        let crit_limit = critical_limit.max(warn_limit + 1);
        let pct_of_real = (total as f64) / (warn_limit as f64);
        if total >= crit_limit {
            Self::Critical200K
        } else if total >= warn_limit {
            Self::Warn180K
        } else if pct_of_real >= 0.7777 {
            Self::Approaching
        } else if pct_of_real >= 0.55 {
            Self::Moderate
        } else {
            Self::Safe
        }
    }

    /// Etiqueta breve de presión parametrizada con el límite real del modelo.
    pub fn short_label_for(self, real_limit: u64) -> String {
        match self {
            Self::Safe => "SAFE".to_string(),
            Self::Moderate => "MODERATE".to_string(),
            Self::Approaching => "SUBIENDO".to_string(),
            Self::Warn180K => format!("WARN {}", compact_k(real_limit)),
            Self::Critical200K => "COMPACT NOW".to_string(),
        }
    }
}

impl ChatMetrics {
    /// Contexto exacto reportado en el último turno/paso del modelo.
    pub fn exact_context_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.cache_read_tokens)
    }

    /// Contexto total mostrado incluyendo estimación en vuelo si hay pasos posteriores.
    pub fn live_total_tokens(&self) -> u64 {
        self.exact_context_tokens()
            .saturating_add(self.pending_tokens_est)
    }

    /// Perfil real de contexto según el modelo detectado en el chat.
    pub fn profile(&self) -> ModelContextProfile {
        model_profile(&self.model)
    }

    /// Límite real de retención efectiva para el modelo activo.
    pub fn real_limit_tokens(&self) -> u64 {
        self.profile().real_retention_tokens
    }

    /// Umbral crítico para recomendar `/compact` según el modelo activo.
    pub fn critical_limit_tokens(&self) -> u64 {
        self.profile().critical_tokens
    }

    /// Escala visual máxima de la barra según si superó el límite real (pasa al tope Antigravity).
    pub fn scale_max_tokens(&self) -> u64 {
        let real = self.real_limit_tokens();
        let ag = self.profile().ag_cap_tokens.max(real + 1);
        if self.exact_context_tokens() > real {
            ag
        } else {
            real
        }
    }

    /// Nombre legible del modelo para UI/tooltip/MCP (preserva identificador si no está mapeado).
    pub fn display_model_name(&self) -> String {
        let prof = self.profile();
        if self.model.trim().is_empty() || prof.api_cap_tokens > 0 {
            prof.display_name.to_string()
        } else {
            self.model.trim().to_string()
        }
    }

    /// Porcentaje respecto al límite real de retención efectiva del modelo.
    pub fn retention_percent(&self) -> f64 {
        let limit = self.real_limit_tokens().max(1);
        (self.exact_context_tokens() as f64 / limit as f64) * 100.0
    }

    /// Tokens restantes antes de alcanzar el límite real del modelo (0 si ya se superó).
    pub fn remaining_before_limit(&self) -> u64 {
        self.real_limit_tokens()
            .saturating_sub(self.exact_context_tokens())
    }

    /// Nivel de presión actual basado en el conteo exacto (o vivo si excede) y el perfil del modelo.
    pub fn pressure(&self) -> PressureLevel {
        PressureLevel::from_tokens_for(
            self.exact_context_tokens().max(self.live_total_tokens()),
            self.real_limit_tokens(),
            self.critical_limit_tokens(),
        )
    }

    /// Etiqueta corta de presión acorde al límite real del modelo.
    pub fn pressure_label(&self) -> String {
        self.pressure().short_label_for(self.real_limit_tokens())
    }

    /// Identificador compacto de 8 caracteres para UI.
    pub fn short_id(&self) -> &str {
        let len = self.conversation_id.len().min(8);
        &self.conversation_id[..len]
    }
}

/// Fase en vivo del flujo de compactación automática o manual.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CompactPhase {
    #[default]
    Idle,
    /// Esperando a que el agente se detenga limpiamente antes de enviar `/compact`.
    WaitingStop,
    /// Enviando `/compact` a la caja `Message input` de Antigravity.
    SendingCompact,
    /// Esperando confirmación de `CHECKPOINT` + reposo en `transcript.jsonl`.
    WaitingCompactDone,
    /// Enviando `continúa` tras completar la compactación.
    SendingContinue,
}

impl CompactPhase {
    pub fn is_active(self) -> bool {
        self != Self::Idle
    }

    pub fn status_label(self) -> Option<&'static str> {
        match self {
            Self::Idle => None,
            Self::WaitingStop => Some("⏸ Pausando agente…"),
            Self::SendingCompact => Some("⚡ Enviando /compact…"),
            Self::WaitingCompactDone => Some("⏳ Compactando…"),
            Self::SendingContinue => Some("▶ Reanudando chat…"),
        }
    }
}

/// Evento enviado por `context_hud_hook` o `context_hud_sidecar` hacia el HUD.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookIpcMessage {
    pub kind: String,
    pub conversation_id: String,
    #[serde(default)]
    pub transcript_path: String,
    #[serde(default)]
    pub workspace_paths: Vec<String>,
    #[serde(default)]
    pub model_name: String,
    #[serde(default)]
    pub hook_event_name: String,
    #[serde(default)]
    pub tool_name: String,
    #[serde(default)]
    pub termination_reason: String,
    #[serde(default)]
    pub timestamp_ms: u64,
}

/// Payload enviado por Antigravity en stdin a los hooks de `hooks.json`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityHookStdin {
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub transcript_path: String,
    #[serde(default)]
    pub workspace_paths: Vec<String>,
    #[serde(default)]
    pub model_name: String,
    #[serde(default)]
    pub hook_event_name: String,
    #[serde(default)]
    pub last_user_input: String,
    #[serde(default)]
    pub invocation_num: u64,
    #[serde(default)]
    pub termination_reason: String,
    #[serde(default)]
    pub fully_idle: Option<bool>,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub tool_call: Option<HookToolCall>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookToolCall {
    #[serde(default)]
    pub name: String,
}

/// Timestamp actual en milisegundos desde UNIX epoch.
pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Formatea un entero con separadores de miles por coma (ej: `135,537`).
pub fn format_thousands(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Extrae el nombre legible de una ruta de workspace o URI `file:///...`.
pub fn workspace_display_name(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    let without_scheme = trimmed.strip_prefix("file:///").unwrap_or(trimmed);
    without_scheme
        .rsplit(['/', '\\'])
        .find(|seg| !seg.is_empty())
        .unwrap_or("")
        .to_string()
}

/// Limpia etiquetas XML del primer prompt de usuario para obtener un título corto.
pub fn clean_user_title(raw: &str, max_chars: usize) -> String {
    let stripped = raw
        .replace("<USER_REQUEST>", " ")
        .replace("</USER_REQUEST>", " ");
    let mut out = String::new();
    let mut prev_space = true;
    for ch in stripped.chars() {
        let is_ws = ch.is_whitespace();
        if is_ws {
            if !prev_space && !out.is_empty() {
                out.push(' ');
            }
            prev_space = true;
        } else {
            out.push(ch);
            prev_space = false;
            if out.chars().count() >= max_chars {
                break;
            }
        }
    }
    let trimmed = out.trim().to_string();
    if trimmed.chars().count() >= max_chars {
        let truncated: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{truncated}…")
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_thousands() {
        assert_eq!(format_thousands(0), "0");
        assert_eq!(format_thousands(999), "999");
        assert_eq!(format_thousands(180_000), "180,000");
        assert_eq!(format_thousands(1_234_567), "1,234,567");
    }

    #[test]
    fn test_pressure_levels() {
        assert_eq!(PressureLevel::from_tokens(50_000), PressureLevel::Safe);
        assert_eq!(PressureLevel::from_tokens(135_000), PressureLevel::Moderate);
        assert_eq!(PressureLevel::from_tokens(170_000), PressureLevel::Approaching);
        assert_eq!(PressureLevel::from_tokens(450_000), PressureLevel::Warn180K);
        assert_eq!(PressureLevel::from_tokens(205_000), PressureLevel::Critical200K);
    }

    #[test]
    fn test_clean_user_title() {
        let raw = "<USER_REQUEST>\n  Hola   amigo\n  quiero  probar  esto\n</USER_REQUEST>";
        assert_eq!(clean_user_title(raw, 40), "Hola amigo quiero probar esto");
    }

    #[test]
    fn test_model_profiles_and_per_model_pressure() {
        let h4 = model_profile("gemini-4-hydrogen-xhigh");
        assert_eq!(h4.display_name, "Gemini 4 Hydrogen");
        assert_eq!(h4.real_retention_tokens, 450_000);
        assert_eq!(h4.ag_cap_tokens, 256_000);
        assert_eq!(h4.api_cap_tokens, 1_048_576);

        let gpt_oss = model_profile("gpt-oss-120b-medium");
        assert_eq!(gpt_oss.real_retention_tokens, 64_000);
        assert_eq!(gpt_oss.critical_tokens, 72_000);
        assert_eq!(gpt_oss.ag_cap_tokens, 80_000);

        let opus46 = model_profile("claude-opus-4-6-thinking");
        assert_eq!(opus46.real_retention_tokens, 128_000);
        assert_eq!(opus46.ag_cap_tokens, 160_000);

        let mut metrics = ChatMetrics::new(
            "conv-12345678".to_string(),
            String::new(),
            "antigravity".to_string(),
        );
        metrics.model = "gemini-2.5-flash".to_string();
        metrics.input_tokens = 105_000;
        assert_eq!(metrics.real_limit_tokens(), 100_000);
        assert_eq!(metrics.pressure(), PressureLevel::Warn180K);
        assert_eq!(metrics.pressure_label(), "WARN 100K");
        assert_eq!(metrics.scale_max_tokens(), 128_000);

        metrics.model = "gemini-4-hydrogen-xhigh".to_string();
        assert_eq!(metrics.real_limit_tokens(), 450_000);
        assert_eq!(metrics.pressure(), PressureLevel::Moderate);
        assert_eq!(metrics.scale_max_tokens(), 450_000);
    }
}
