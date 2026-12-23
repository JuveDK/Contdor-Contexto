//! Parser incremental de `transcript.jsonl` de Antigravity.
//! Lee únicamente los bytes nuevos agregados desde el último offset conocido.

use crate::model::{clean_user_title, now_epoch_ms, ChatMetrics};
use serde::Deserialize;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Caracteres UTF-8 aproximados por token para estimar pasos pendientes en vuelo.
const CHARS_PER_TOKEN_ESTIMATE: u64 = 4;

/// Subconjunto tipado de campos presentes en cada línea de `transcript.jsonl`.
#[derive(Debug, Deserialize)]
struct RawTranscriptLine {
    #[serde(default)]
    step_index: Option<u64>,
    #[serde(rename = "type", default)]
    step_type: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<serde_json::Value>,
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    cache_read_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
}

/// Normaliza rutas de hooks (`transcript_full.jsonl` -> `transcript.jsonl` si existe junto a él).
pub fn normalize_transcript_path(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let p = Path::new(raw);
    if p.file_name().and_then(|n| n.to_str()) == Some("transcript_full.jsonl")
        && let Some(parent) = p.parent()
    {
        let compact = parent.join("transcript.jsonl");
        if compact.is_file() {
            return compact.to_string_lossy().into_owned();
        }
    }
    raw.to_string()
}

/// Cursor incremental por archivo `transcript.jsonl`.
#[derive(Debug, Clone)]
pub struct TranscriptCursor {
    pub byte_offset: u64,
    pub trailing_bytes: u64,
    /// Línea base inicial de sistema/tools/reglas del primer turno válido (<80K).
    pub baseline_tokens: u64,
    pub metrics: ChatMetrics,
}

impl TranscriptCursor {
    pub fn new(conversation_id: String, transcript_path: String, product: String) -> Self {
        Self {
            byte_offset: 0,
            trailing_bytes: 0,
            baseline_tokens: 0,
            metrics: ChatMetrics::new(conversation_id, transcript_path, product),
        }
    }

    /// Lee solo las líneas nuevas terminadas en `\n` y actualiza `metrics`.
    /// Retorna `true` si hubo al menos una línea válida nueva o reinicio del archivo.
    pub fn sync_incremental(&mut self) -> bool {
        let path = PathBuf::from(&self.metrics.transcript_path);
        let Ok(meta) = fs::metadata(&path) else {
            return false;
        };
        let file_len = meta.len();

        let mut changed = false;
        if file_len < self.byte_offset {
            // El archivo fue reescrito/truncado: reiniciar lectura desde 0.
            self.reset_state();
            changed = true;
        }

        if file_len == self.byte_offset {
            return changed;
        }

        let Ok(mut file) = File::open(&path) else {
            return changed;
        };
        if file.seek(SeekFrom::Start(self.byte_offset)).is_err() {
            return changed;
        }

        let mut reader = BufReader::new(file);
        let mut line = String::new();
        let mut consumed_bytes = self.byte_offset;

        loop {
            line.clear();
            let Ok(n) = reader.read_line(&mut line) else {
                break;
            };
            if n == 0 {
                break;
            }
            // No avanzar el cursor sobre una línea parcial sin '\n' final.
            if !line.ends_with('\n') {
                break;
            }
            consumed_bytes += n as u64;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(parsed) = serde_json::from_str::<RawTranscriptLine>(trimmed) {
                self.apply_event(&parsed, trimmed.len() as u64);
                changed = true;
            }
        }

        self.byte_offset = consumed_bytes;
        if changed {
            let now = now_epoch_ms();
            if let Ok(modified) = meta.modified()
                && let Ok(dur) = modified.duration_since(UNIX_EPOCH)
            {
                // Acotar al reloj actual evita que mtimes corruptos en el futuro secuestren el orden.
                self.metrics.last_activity_ms = (dur.as_millis() as u64).min(now);
            } else {
                self.metrics.last_activity_ms = now;
            }
        }
        changed
    }

    fn reset_state(&mut self) {
        self.byte_offset = 0;
        self.trailing_bytes = 0;
        self.baseline_tokens = 0;
        self.metrics.input_tokens = 0;
        self.metrics.cache_read_tokens = 0;
        self.metrics.output_tokens = 0;
        self.metrics.pending_tokens_est = 0;
        self.metrics.step_count = 0;
        self.metrics.checkpoint_count = 0;
        self.metrics.alerted_180k = false;
        self.metrics.post_compact_estimated = false;
    }

    fn apply_event(&mut self, ev: &RawTranscriptLine, raw_len: u64) {
        self.metrics.step_count = self
            .metrics
            .step_count
            .max(ev.step_index.map(|i| i + 1).unwrap_or(self.metrics.step_count + 1));

        let step_type = ev.step_type.as_deref().unwrap_or("");
        if let Some(m) = ev.model.as_deref().map(str::trim)
            && !m.is_empty()
        {
            self.metrics.model = m.to_string();
        }
        if step_type == "USER_INPUT" && self.metrics.title.is_empty()
            && let Some(content) = ev.content.as_deref()
        {
            let cleaned = clean_user_title(content, 42);
            if !cleaned.is_empty() {
                self.metrics.title = cleaned;
            }
        }

        if step_type == "CHECKPOINT" {
            self.metrics.checkpoint_count += 1;
            let prev_total = self.metrics.exact_context_tokens();
            let cp_total = ev
                .input_tokens
                .zip(ev.cache_read_tokens)
                .map(|(i, c)| i.saturating_add(c));

            // Antigravity registra en `CHECKPOINT` los tokens previos de la llamada que resumió el chat
            // (no el tamaño reducido nuevo), salvo que ya venga reducido >=50% vs el paso anterior.
            let dropped_already = cp_total
                .is_some_and(|ct| prev_total > 0 && ct.saturating_mul(2) <= prev_total);
            if dropped_already
                && let (Some(in_tok), Some(cache_tok)) = (ev.input_tokens, ev.cache_read_tokens)
            {
                self.metrics.input_tokens = in_tok;
                self.metrics.cache_read_tokens = cache_tok;
                self.metrics.post_compact_estimated = false;
            } else {
                let content_est = ev
                    .content
                    .as_deref()
                    .map(|c| (c.len() as u64) / CHARS_PER_TOKEN_ESTIMATE)
                    .unwrap_or(0);
                let summary_tok = ev.output_tokens.unwrap_or(0).max(content_est);
                self.metrics.input_tokens = self.baseline_tokens.saturating_add(summary_tok);
                self.metrics.cache_read_tokens = 0;
                self.metrics.post_compact_estimated = true;
            }

            self.metrics.output_tokens = ev.output_tokens.unwrap_or(0);
            self.trailing_bytes = 0;
            self.metrics.pending_tokens_est = 0;
            let limit = self.metrics.real_limit_tokens();
            if self.metrics.exact_context_tokens() < limit {
                self.metrics.alerted_180k = false;
            }
            if ev.status.as_deref() == Some("DONE") {
                self.metrics.is_running = false;
                self.metrics.active_tool = None;
            }
            return;
        }

        if let (Some(in_tok), Some(cache_tok)) = (ev.input_tokens, ev.cache_read_tokens) {
            let prev_total = self.metrics.exact_context_tokens();
            self.metrics.input_tokens = in_tok;
            self.metrics.cache_read_tokens = cache_tok;
            self.metrics.output_tokens = ev.output_tokens.unwrap_or(0);
            self.trailing_bytes = 0;
            self.metrics.pending_tokens_est = 0;
            self.metrics.post_compact_estimated = false;

            let new_total = self.metrics.exact_context_tokens();
            if self.baseline_tokens == 0 && new_total > 0 && new_total < 80_000 {
                self.baseline_tokens = new_total;
            }
            let limit = self.metrics.real_limit_tokens();
            if prev_total >= limit && new_total < limit {
                // Se compactó por debajo del límite real del modelo: permitir nueva alerta si vuelve a subir.
                self.metrics.alerted_180k = false;
            }

            if step_type == "PLANNER_RESPONSE" {
                let has_content = ev
                    .content
                    .as_deref()
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false);
                let has_tool_calls = ev
                    .tool_calls
                    .as_ref()
                    .and_then(|v| v.as_array())
                    .is_some_and(|arr| !arr.is_empty());
                let is_done = ev.status.as_deref() == Some("DONE");
                // Si el modelo respondió texto final sin herramientas posteriores, queda en reposo hasta nuevo evento.
                if is_done && has_content && !has_tool_calls {
                    self.metrics.is_running = false;
                    self.metrics.active_tool = None;
                } else {
                    self.metrics.is_running = true;
                }
            }
        } else {
            // Pasos intermedios (`USER_INPUT`, `GENERIC` tool outputs) ocurridos tras el último PLANNER_RESPONSE.
            let content_len = ev.content.as_ref().map(|c| c.len() as u64).unwrap_or(raw_len);
            self.trailing_bytes = self.trailing_bytes.saturating_add(content_len);
            self.metrics.pending_tokens_est =
                self.metrics.output_tokens + (self.trailing_bytes / CHARS_PER_TOKEN_ESTIMATE);
            if step_type == "USER_INPUT" || step_type == "GENERIC" {
                self.metrics.is_running = true;
            }
        }
    }
}

/// Metadatos de enfoque y título extraídos de `annotations/<conv_id>.pbtxt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationInfo {
    pub product: String,
    pub conv_id: String,
    pub title: String,
    pub last_view_ms: u64,
}

fn discover_gemini_subdirs(subdir: &str) -> Vec<(String, PathBuf)> {
    let mut roots = Vec::new();
    let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) else {
        return roots;
    };
    let gemini_dir = PathBuf::from(home).join(".gemini");
    for (product, folder) in [
        ("Antigravity", "antigravity"),
        ("IDE", "antigravity-ide"),
        ("CLI", "antigravity-cli"),
    ] {
        let dir = gemini_dir.join(folder).join(subdir);
        if dir.is_dir() {
            roots.push((product.to_string(), dir));
        }
    }
    roots
}

fn product_from_folder(folder: &str) -> &str {
    match folder {
        "antigravity" => "Antigravity",
        "antigravity-ide" => "IDE",
        "antigravity-cli" => "CLI",
        other => other,
    }
}

/// Descubre las rutas raíz de `brain/` de Antigravity (Desktop, IDE, CLI).
pub fn discover_brain_roots() -> Vec<(String, PathBuf)> {
    discover_gemini_subdirs("brain")
}

/// Descubre las rutas raíz de `annotations/` de Antigravity (Desktop, IDE, CLI).
pub fn discover_annotation_roots() -> Vec<(String, PathBuf)> {
    discover_gemini_subdirs("annotations")
}

/// Busca el `transcript.jsonl` de un `conversation_id` en las rutas conocidas.
pub fn find_transcript_for_conv(conv_id: &str) -> Option<(String, PathBuf)> {
    if conv_id.is_empty()
        || !conv_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return None;
    }
    for (product, root) in discover_brain_roots() {
        let tp = root
            .join(conv_id)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        if tp.is_file() {
            return Some((product, tp));
        }
    }
    None
}

/// Parsea `title` y `last_user_view_time` en formato protobuf-text (`*.pbtxt`).
pub fn parse_annotation_pbtxt(content: &str) -> (String, u64) {
    let mut title = String::new();
    if let Some(pos) = content.find("title:\"") {
        let rest = &content[pos + 7..];
        let mut esc = false;
        let mut raw = String::new();
        for ch in rest.chars() {
            if esc {
                match ch {
                    'n' => raw.push(' '),
                    't' => raw.push(' '),
                    other => raw.push(other),
                }
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                break;
            } else {
                raw.push(ch);
            }
        }
        title = clean_user_title(&raw, 42);
    }

    let mut seconds = 0u64;
    let mut nanos = 0u64;
    if let Some(pos) = content.find("last_user_view_time") {
        let tail = &content[pos..];
        if let Some(s_pos) = tail.find("seconds:") {
            let digits: String = tail[s_pos + 8..]
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            seconds = digits.parse().unwrap_or(0);
        }
        if let Some(n_pos) = tail.find("nanos:") {
            let digits: String = tail[n_pos + 6..]
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            nanos = digits.parse().unwrap_or(0);
        }
    }

    let ms = seconds
        .saturating_mul(1000)
        .saturating_add(nanos / 1_000_000);
    (title, ms)
}

/// Parsea un archivo `.../.gemini/<product>/annotations/<conv_id>.pbtxt`.
pub fn parse_annotation_file(path: &Path) -> Option<AnnotationInfo> {
    if path.extension()?.to_str()? != "pbtxt" {
        return None;
    }
    let ann_dir = path.parent()?;
    if ann_dir.file_name()?.to_str()? != "annotations" {
        return None;
    }
    let product_folder = ann_dir.parent()?.file_name()?.to_str()?;
    let conv_id = path.file_stem()?.to_str()?.to_string();
    if conv_id.is_empty() {
        return None;
    }
    let content = fs::read_to_string(path).ok()?;
    let (title, mut last_view_ms) = parse_annotation_pbtxt(&content);
    if last_view_ms == 0
        && let Ok(meta) = fs::metadata(path)
        && let Ok(modified) = meta.modified()
        && let Ok(dur) = modified.duration_since(UNIX_EPOCH)
    {
        last_view_ms = dur.as_millis() as u64;
    }
    Some(AnnotationInfo {
        product: product_from_folder(product_folder).to_string(),
        conv_id,
        title,
        last_view_ms,
    })
}

/// Carga los `limit` registros más recientes de `annotations/*.pbtxt` ordenados por `last_view_ms`.
pub fn load_recent_annotations(limit: usize) -> Vec<AnnotationInfo> {
    let mut list = Vec::new();
    for (_product, root) in discover_annotation_roots() {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("pbtxt")
                && let Some(info) = parse_annotation_file(&p)
            {
                list.push(info);
            }
        }
    }
    list.sort_by(|a, b| b.last_view_ms.cmp(&a.last_view_ms));
    list.truncate(limit);
    list
}

/// Extrae `(product, conversation_id)` si la ruta corresponde a un `transcript.jsonl` de `brain/`.
pub fn parse_transcript_path_identity(path: &Path) -> Option<(String, String)> {
    let file_name = path.file_name()?.to_str()?;
    if file_name != "transcript.jsonl" {
        return None;
    }
    // Estructura esperada: .../.gemini/<product>/brain/<conv_id>/.system_generated/logs/transcript.jsonl
    let logs_dir = path.parent()?;
    if logs_dir.file_name()?.to_str()? != "logs" {
        return None;
    }
    let sys_gen = logs_dir.parent()?;
    if sys_gen.file_name()?.to_str()? != ".system_generated" {
        return None;
    }
    let conv_dir = sys_gen.parent()?;
    let conv_id = conv_dir.file_name()?.to_str()?.to_string();
    let brain_dir = conv_dir.parent()?;
    if brain_dir.file_name()?.to_str()? != "brain" {
        return None;
    }
    let product_folder = brain_dir.parent()?.file_name()?.to_str()?;
    Some((product_from_folder(product_folder).to_string(), conv_id))
}

/// Aplica títulos limpios y `last_view_ms` de `annotations/*.pbtxt` al mapa de chats cargado.
pub fn enrich_titles_from_annotations(map: &mut HashMap<String, TranscriptCursor>) {
    for info in load_recent_annotations(50) {
        if let Some(cursor) = map.get_mut(&info.conv_id) {
            if !info.title.is_empty() {
                cursor.metrics.title = info.title;
            }
            if info.last_view_ms > cursor.metrics.last_view_ms {
                cursor.metrics.last_view_ms = info.last_view_ms;
            }
        }
    }
}

/// Carga inicial de los `limit` chats más recientes ordenados por mtime de `transcript.jsonl`.
pub fn load_recent_transcripts(limit: usize) -> HashMap<String, TranscriptCursor> {
    let now_u128 = now_epoch_ms() as u128;
    let mut candidates: Vec<(u128, String, String, PathBuf)> = Vec::new();
    for (product, brain_root) in discover_brain_roots() {
        let Ok(entries) = fs::read_dir(&brain_root) else {
            continue;
        };
        for entry in entries.flatten() {
            let conv_path = entry.path();
            if !conv_path.is_dir() {
                continue;
            }
            let Some(conv_id) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let tp = conv_path
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl");
            if let Ok(meta) = fs::metadata(&tp)
                && let Ok(modified) = meta.modified()
                && let Ok(dur) = modified.duration_since(UNIX_EPOCH)
            {
                candidates.push((dur.as_millis().min(now_u128), product.clone(), conv_id, tp));
            }
        }
    }

    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates.truncate(limit);

    let mut map = HashMap::new();
    for (_, product, conv_id, tp) in candidates {
        let mut cursor =
            TranscriptCursor::new(conv_id.clone(), tp.to_string_lossy().into_owned(), product);
        cursor.sync_incremental();
        map.insert(conv_id, cursor);
    }
    enrich_titles_from_annotations(&mut map);
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn test_incremental_sync_and_checkpoint_reset() {
        let dir = std::env::temp_dir().join(format!("agy_ctx_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let tp = dir.join("transcript.jsonl");

        {
            let mut f = File::create(&tp).unwrap();
            writeln!(
                f,
                r#"{{"step_index":0,"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE","content":"<USER_REQUEST>\nProbar contador\n</USER_REQUEST>"}}"#
            )
            .unwrap();
            writeln!(
                f,
                r#"{{"step_index":1,"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","input_tokens":150000,"cache_read_tokens":35000,"output_tokens":500,"content":""}}"#
            )
            .unwrap();
        }

        let mut cursor = TranscriptCursor::new(
            "abc12345-0000".into(),
            tp.to_string_lossy().into_owned(),
            "Antigravity".into(),
        );
        assert!(cursor.sync_incremental());
        assert_eq!(cursor.metrics.title, "Probar contador");
        assert_eq!(cursor.metrics.exact_context_tokens(), 185_000);
        assert_eq!(cursor.metrics.pending_tokens_est, 0);

        cursor.metrics.alerted_180k = true;

        // Agregar un output de herramienta y luego una compactación con menos de 180K
        {
            let mut f = fs::OpenOptions::new().append(true).open(&tp).unwrap();
            writeln!(
                f,
                r#"{{"step_index":2,"type":"GENERIC","source":"MODEL","status":"DONE","content":"{}"}}"#,
                "x".repeat(400)
            )
            .unwrap();
        }
        assert!(cursor.sync_incremental());
        assert_eq!(cursor.metrics.pending_tokens_est, 500 + 100);

        {
            let mut f = fs::OpenOptions::new().append(true).open(&tp).unwrap();
            writeln!(
                f,
                r##"{{"step_index":3,"type":"CHECKPOINT","source":"SYSTEM","status":"DONE","input_tokens":150000,"cache_read_tokens":35000,"output_tokens":1000,"content":"# Resuming from a compaction"}}"##
            )
            .unwrap();
        }
        // Inmediatamente después de CHECKPOINT (antes del siguiente turno), no debe seguir congelado en 185K.
        assert!(cursor.sync_incremental());
        assert_eq!(cursor.metrics.checkpoint_count, 1);
        assert!(cursor.metrics.post_compact_estimated);
        assert_eq!(cursor.metrics.exact_context_tokens(), 1000);
        assert!(!cursor.metrics.alerted_180k);
        assert!(!cursor.metrics.is_running);

        {
            let mut f = fs::OpenOptions::new().append(true).open(&tp).unwrap();
            writeln!(
                f,
                r#"{{"step_index":4,"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","input_tokens":32000,"cache_read_tokens":0,"output_tokens":200,"content":"Listo"}}"#
            )
            .unwrap();
        }
        assert!(cursor.sync_incremental());
        assert_eq!(cursor.metrics.checkpoint_count, 1);
        assert!(!cursor.metrics.post_compact_estimated);
        assert_eq!(cursor.metrics.exact_context_tokens(), 32_000);
        assert!(!cursor.metrics.alerted_180k);
        assert!(!cursor.metrics.is_running);

        // Verificar conservación de baseline_tokens (<80K) en una conversación realista
        let tp2 = dir.join("transcript_baseline.jsonl");
        {
            let mut f = File::create(&tp2).unwrap();
            writeln!(
                f,
                r#"{{"step_index":1,"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","input_tokens":25000,"cache_read_tokens":0,"output_tokens":300,"content":"Inicio"}}"#
            )
            .unwrap();
            writeln!(
                f,
                r#"{{"step_index":2,"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","input_tokens":10000,"cache_read_tokens":200000,"output_tokens":400,"content":"Alto"}}"#
            )
            .unwrap();
            writeln!(
                f,
                r##"{{"step_index":3,"type":"CHECKPOINT","source":"SYSTEM","status":"DONE","input_tokens":3500,"cache_read_tokens":217000,"output_tokens":4000,"content":"# Resuming from a compaction"}}"##
            )
            .unwrap();
        }
        let mut cursor2 = TranscriptCursor::new(
            "base1234-0000".into(),
            tp2.to_string_lossy().into_owned(),
            "Antigravity".into(),
        );
        assert!(cursor2.sync_incremental());
        assert_eq!(cursor2.baseline_tokens, 25_000);
        assert!(cursor2.metrics.post_compact_estimated);
        assert_eq!(cursor2.metrics.exact_context_tokens(), 29_000);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_parse_annotation_pbtxt_and_file() {
        let text = r#"title:"Antigravity \"Live\" Context Counter" last_user_view_time:{seconds:1794863238 nanos:111000000}"#;
        let (title, ms) = parse_annotation_pbtxt(text);
        assert_eq!(title, r#"Antigravity "Live" Context Counter"#);
        assert_eq!(ms, 1_794_863_238_111);

        let root = std::env::temp_dir().join(format!("agy_ann_test_{}", std::process::id()));
        let ann_dir = root.join("antigravity").join("annotations");
        fs::create_dir_all(&ann_dir).unwrap();
        let p = ann_dir.join("2e886f5a-da24-4476-b72c-3d0342b46961.pbtxt");
        fs::write(&p, text).unwrap();

        let info = parse_annotation_file(&p).unwrap();
        assert_eq!(info.product, "Antigravity");
        assert_eq!(info.conv_id, "2e886f5a-da24-4476-b72c-3d0342b46961");
        assert_eq!(info.title, r#"Antigravity "Live" Context Counter"#);
        assert_eq!(info.last_view_ms, 1_794_863_238_111);

        let _ = fs::remove_dir_all(&root);
    }
}
