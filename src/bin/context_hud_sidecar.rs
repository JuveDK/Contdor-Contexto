//! Backend Sidecar HTTP en Rust puro para el panel auxiliar de Antigravity (`AUX_PANE`).
//! Reporta el cambio de foco de pestaña (`conversationId`) al HUD flotante vía Named Pipe.

use antigravity_context_hud::ipc::{
    active_hook_state_path, chat_models_path, load_chat_models, load_last_hook_state,
    send_pipe_event,
};
use antigravity_context_hud::model::{
    model_profile, now_epoch_ms, ChatMetrics, HookIpcMessage,
};
use antigravity_context_hud::transcript::{
    find_transcript_for_conv, load_recent_transcripts, normalize_transcript_path, TranscriptCursor,
};
use serde::Serialize;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;
use tiny_http::{Header, Method, Response, Server};

#[derive(Default)]
struct FileStamp {
    mtime_ms: u128,
    len: u64,
}

impl FileStamp {
    fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        let mtime_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis())
            .unwrap_or(0);
        Some(Self {
            mtime_ms,
            len: meta.len(),
        })
    }

    fn differs(&self, other: &Self) -> bool {
        self.mtime_ms != other.mtime_ms || self.len != other.len
    }
}

struct MetadataCache {
    models_stamp: Option<FileStamp>,
    models: HashMap<String, String>,
    hook_stamp: Option<FileStamp>,
    last_hook: Option<HookIpcMessage>,
}

impl MetadataCache {
    fn refresh(&mut self) -> (&HashMap<String, String>, &Option<HookIpcMessage>) {
        if let Some(p) = chat_models_path()
            && let Some(stamp) = FileStamp::of(&p)
            && self.models_stamp.as_ref().is_none_or(|s| s.differs(&stamp))
        {
            self.models = load_chat_models();
            self.models_stamp = Some(stamp);
        }
        if let Some(p) = active_hook_state_path()
            && let Some(stamp) = FileStamp::of(&p)
            && self.hook_stamp.as_ref().is_none_or(|s| s.differs(&stamp))
        {
            self.last_hook = load_last_hook_state();
            self.hook_stamp = Some(stamp);
        }
        (&self.models, &self.last_hook)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SidecarChat {
    #[serde(flatten)]
    metrics: ChatMetrics,
    model_display: String,
    real_retention_tokens: u64,
    critical_tokens: u64,
    ag_cap_tokens: u64,
    api_cap_tokens: u64,
}

impl From<ChatMetrics> for SidecarChat {
    fn from(metrics: ChatMetrics) -> Self {
        let prof = metrics.profile();
        let model_display = metrics.display_model_name();
        Self {
            metrics,
            model_display,
            real_retention_tokens: prof.real_retention_tokens,
            critical_tokens: prof.critical_tokens,
            ag_cap_tokens: prof.ag_cap_tokens,
            api_cap_tokens: prof.api_cap_tokens,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SidecarApiResponse {
    active_conversation_id: String,
    retention_limit: u64,
    compact_threshold: u64,
    active: Option<SidecarChat>,
    recent: Vec<SidecarChat>,
}

fn find_preload_js() -> String {
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        let p = PathBuf::from(home)
            .join(".gemini")
            .join("config")
            .join("node_modules")
            .join("sidecar_sdk")
            .join("preload.js");
        if let Ok(content) = fs::read_to_string(p) {
            return content;
        }
    }
    "window.sidecar = window.sidecar || {};".to_string()
}

fn parse_query_param(url: &str, key: &str) -> Option<String> {
    let (_, q) = url.split_once('?')?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v.to_string());
        }
    }
    None
}

const INDEX_HTML: &str = r#"<!doctype html>
<html lang="es">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>Context HUD</title>
<script src="/preload.js"></script>
<style>
  :root {
    --bg: var(--background, #0d1117);
    --fg: var(--foreground, #e6edf3);
    --muted: #8b949e;
    --card: rgba(255,255,255,0.04);
    --border: rgba(255,255,255,0.10);
    --accent: #22c55e;
  }
  * { box-sizing: border-box; }
  body {
    margin: 0; padding: 14px;
    background: var(--bg); color: var(--fg);
    font-family: "Segoe UI", system-ui, sans-serif;
    font-size: 13px;
  }
  .card {
    background: var(--card);
    border: 1px solid var(--border);
    border-radius: 10px;
    padding: 12px 14px;
    margin-bottom: 12px;
  }
  .row { display: flex; justify-content: space-between; align-items: baseline; gap: 8px; }
  .big { font-family: "Cascadia Mono", Consolas, monospace; font-size: 22px; font-weight: 700; }
  .sub { color: var(--muted); font-size: 11px; }
  .bar-bg {
    position: relative;
    height: 8px; border-radius: 99px; background: rgba(255,255,255,0.08);
    overflow: hidden; margin: 10px 0 6px;
  }
  .bar-live { position: absolute; inset: 0 auto 0 0; height: 100%; width: 0%; background: var(--accent); opacity: 0.40; transition: width .15s ease; }
  .bar-fill { position: relative; height: 100%; width: 0%; background: var(--accent); transition: width .15s ease; }
  .pill {
    display: inline-block; padding: 2px 8px; border-radius: 999px;
    font-size: 10px; font-weight: 700; letter-spacing: .04em;
    border: 1px solid var(--border);
  }
  .grid { display: grid; grid-template-columns: 1fr 1fr; gap: 8px; margin-top: 8px; }
  .stat { background: rgba(255,255,255,0.03); padding: 7px 9px; border-radius: 7px; }
  .stat b { display: block; font-family: "Cascadia Mono", Consolas, monospace; font-size: 13px; }
  .chat-item {
    display: flex; justify-content: space-between; align-items: center;
    padding: 7px 0; border-bottom: 1px solid rgba(255,255,255,0.06);
  }
  .chat-item:last-child { border-bottom: none; }
</style>
</head>
<body>
  <div class="card">
    <div class="row">
      <span class="sub" id="conv-title">Esperando chat activo…</span>
      <span class="pill" id="level-pill">SAFE</span>
    </div>
    <div class="row" style="margin-top:4px;">
      <span class="sub" id="conv-model">Modelo: —</span>
      <span class="sub" id="conv-caps"></span>
    </div>
    <div class="row" style="margin-top:6px;">
      <span class="big" id="tok-main">0 / 180,000</span>
      <span class="big" style="font-size:15px;" id="tok-pct">0.0%</span>
    </div>
    <div class="bar-bg"><div class="bar-live" id="bar-live"></div><div class="bar-fill" id="bar-fill"></div></div>
    <div class="row">
      <span class="sub" id="tok-rem">Restante: 180,000</span>
      <span class="sub" id="tok-pend"></span>
    </div>
    <div class="grid">
      <div class="stat"><span class="sub">Input nuevo</span><b id="s-in">0</b></div>
      <div class="stat"><span class="sub">Cache leída</span><b id="s-cache">0</b></div>
      <div class="stat"><span class="sub">Última salida</span><b id="s-out">0</b></div>
      <div class="stat"><span class="sub">Pasos / Ckpt</span><b id="s-steps">0 / 0</b></div>
    </div>
  </div>
  <div class="card">
    <div class="sub" style="margin-bottom:6px; font-weight:600;">CHATS RECIENTES</div>
    <div id="recent-list"></div>
  </div>
<script>
const fmt = (n) => Number(n || 0).toLocaleString('en-US');
const fmtK = (n) => n ? (Math.round(n / 1000) + 'K') : '?';
const params = new URLSearchParams(location.search);
function colorFor(total, lim, crit) {
  const realLim = Math.max(1, Number(lim || 180000));
  const critLim = Math.max(realLim + 1, Number(crit || 200000));
  if (total >= critLim) return '#ef4444';
  if (total >= realLim) return '#f97316';
  if (total >= realLim * 0.83) return '#f59e0b';
  if (total >= realLim * 0.55) return '#38bdf8';
  return '#22c55e';
}
let pollTimer = null;
async function poll() {
  try {
    const conv = window.sidecar?.conversationId || params.get('conversationId') || '';
    const q = conv ? '?conversationId=' + encodeURIComponent(conv) : '';
    const res = await fetch('/api/context' + q);
    if (res.ok) {
      const data = await res.json();
      const a = data.active;
      if (a) {
        const total = a.input_tokens + a.cache_read_tokens;
        const live = total + (a.pending_tokens_est || 0);
        const lim = Number(a.realRetentionTokens || data.retentionLimit || 180000);
        const crit = Number(a.criticalTokens || data.compactThreshold || 200000);
        const pct = Math.min(100, (total / lim) * 100);
        const livePct = Math.min(100, (live / lim) * 100);
        const col = colorFor(live, lim, crit);
        document.getElementById('conv-title').textContent = (a.title || a.conversation_id.slice(0,8)) + ' · ' + a.conversation_id.slice(0,8);
        document.getElementById('conv-model').textContent = 'Modelo: ' + (a.modelDisplay || a.model || 'Estándar');
        document.getElementById('conv-caps').textContent = 'AG: ' + fmtK(a.agCapTokens) + ' · API: ' + fmtK(a.apiCapTokens);
        document.getElementById('tok-main').textContent = fmt(total) + ' / ' + fmt(lim);
        document.getElementById('tok-pct').textContent = ((total / lim) * 100).toFixed(1) + '%';
        document.getElementById('bar-live').style.width = livePct + '%';
        document.getElementById('bar-live').style.background = col;
        document.getElementById('bar-fill').style.width = pct + '%';
        document.getElementById('bar-fill').style.background = col;
        document.getElementById('level-pill').textContent = live >= crit ? 'COMPACT NOW' : (live >= lim ? 'COMPACTAR (/compact)' : 'OK');
        document.getElementById('level-pill').style.color = col;
        const rem = Math.max(0, lim - total);
        document.getElementById('tok-rem').textContent = total >= lim ? ('Excedido +' + fmt(total - lim)) : ('Restante: ' + fmt(rem));
        document.getElementById('tok-pend').textContent = a.pending_tokens_est > 0 ? ('+~' + fmt(a.pending_tokens_est) + ' en vuelo') : '';
        document.getElementById('s-in').textContent = fmt(a.input_tokens);
        document.getElementById('s-cache').textContent = fmt(a.cache_read_tokens);
        document.getElementById('s-out').textContent = fmt(a.output_tokens);
        document.getElementById('s-steps').textContent = a.step_count + ' / ' + a.checkpoint_count;
      }
      const list = document.getElementById('recent-list');
      list.innerHTML = (data.recent || []).map(c => {
        const t = c.input_tokens + c.cache_read_tokens;
        const cLim = Number(c.realRetentionTokens || 180000);
        const cCrit = Number(c.criticalTokens || 200000);
        return '<div class="chat-item"><span>' + (c.title || c.conversation_id.slice(0,8)).replace(/</g,'&lt;') +
          '</span><b style="color:' + colorFor(t, cLim, cCrit) + ';font-family:monospace;">' + fmt(t) + '/' + fmtK(cLim) + '</b></div>';
      }).join('');
    }
  } catch (e) {}
  pollTimer = setTimeout(poll, document.hidden ? 1000 : 250);
}
document.addEventListener('visibilitychange', () => {
  if (!document.hidden && pollTimer) { clearTimeout(pollTimer); poll(); }
});
poll();
</script>
</body>
</html>
"#;

fn main() {
    let port: u16 = std::env::var("ANTIGRAVITY_SIDECAR_WEB_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let bind_addr = format!("127.0.0.1:{port}");
    let Ok(server) = Server::http(&bind_addr) else {
        eprintln!("[sidecar] failed to bind {bind_addr}");
        std::process::exit(1);
    };
    let actual_port = server
        .server_addr()
        .to_ip()
        .map(|a| a.port())
        .unwrap_or(port);
    println!("[sidecar] listening on 127.0.0.1:{actual_port}");

    let default_conv = std::env::var("ANTIGRAVITY_CONVERSATION_ID").unwrap_or_default();
    let preload_js = find_preload_js();
    let cursors = Mutex::new(load_recent_transcripts(12));
    let meta_cache = Mutex::new(MetadataCache {
        models_stamp: None,
        models: load_chat_models(),
        hook_stamp: None,
        last_hook: load_last_hook_state(),
    });
    let last_reported_focus = Mutex::new(String::new());

    for req in server.incoming_requests() {
        let url = req.url().to_string();
        let path = url.split('?').next().unwrap_or("/");

        if req.method() == &Method::Get && path == "/" {
            let mut resp = Response::from_string(INDEX_HTML);
            if let Ok(h) = Header::from_bytes("Content-Type", "text/html; charset=utf-8") {
                resp.add_header(h);
            }
            let _ = req.respond(resp);
            continue;
        }

        if req.method() == &Method::Get && path == "/preload.js" {
            let mut resp = Response::from_string(preload_js.as_str());
            if let Ok(h) = Header::from_bytes("Content-Type", "application/javascript; charset=utf-8")
            {
                resp.add_header(h);
            }
            let _ = req.respond(resp);
            continue;
        }

        if req.method() == &Method::Get && path == "/api/context" {
            let conv = parse_query_param(&url, "conversationId")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| default_conv.clone());

            if !conv.is_empty() {
                let mut guard = last_reported_focus.lock().unwrap();
                if *guard != conv {
                    *guard = conv.clone();
                    let _ = send_pipe_event(&HookIpcMessage {
                        kind: "focus".to_string(),
                        conversation_id: conv.clone(),
                        transcript_path: String::new(),
                        workspace_paths: vec![],
                        model_name: String::new(),
                        hook_event_name: "SidecarFocus".to_string(),
                        tool_name: String::new(),
                        termination_reason: String::new(),
                        timestamp_ms: now_epoch_ms(),
                    });
                }
            }

            let mut cache_guard = meta_cache.lock().unwrap();
            let (known_models, last_hook) = cache_guard.refresh();
            let mut map = cursors.lock().unwrap();
            if !conv.is_empty() && !map.contains_key(&conv)
                && let Some((product, tp)) = find_transcript_for_conv(&conv)
            {
                map.insert(
                    conv.clone(),
                    TranscriptCursor::new(conv.clone(), tp.to_string_lossy().into_owned(), product),
                );
            }
            if let Some(ref h) = *last_hook
                && !h.conversation_id.is_empty()
                && !map.contains_key(&h.conversation_id)
            {
                let norm = normalize_transcript_path(&h.transcript_path);
                let (product, tp) = if !norm.is_empty() && Path::new(&norm).is_file() {
                    ("Antigravity".to_string(), norm)
                } else if let Some((pr, p)) = find_transcript_for_conv(&h.conversation_id) {
                    (pr, p.to_string_lossy().into_owned())
                } else {
                    ("Antigravity".to_string(), String::new())
                };
                if !tp.is_empty() {
                    map.insert(
                        h.conversation_id.clone(),
                        TranscriptCursor::new(h.conversation_id.clone(), tp, product),
                    );
                }
            }
            for cursor in map.values_mut() {
                cursor.sync_incremental();
                if cursor.metrics.model.is_empty() {
                    if let Some(m) = known_models.get(&cursor.metrics.conversation_id) {
                        cursor.metrics.model = m.clone();
                    }
                }
                if let Some(ref h) = *last_hook
                    && h.conversation_id == cursor.metrics.conversation_id
                    && !h.model_name.is_empty()
                {
                    cursor.metrics.model = h.model_name.clone();
                }
            }
            drop(cache_guard);

            let mut recent_metrics: Vec<ChatMetrics> =
                map.values().map(|c| c.metrics.clone()).collect();
            recent_metrics.sort_by(|a, b| b.last_activity_ms.cmp(&a.last_activity_ms));
            let active_metrics = if !conv.is_empty() {
                recent_metrics
                    .iter()
                    .find(|c| c.conversation_id == conv)
                    .cloned()
            } else {
                recent_metrics.first().cloned()
            };
            recent_metrics.truncate(8);

            let active_prof = active_metrics
                .as_ref()
                .map_or_else(|| model_profile(""), |m| m.profile());
            let active = active_metrics.map(SidecarChat::from);
            let recent: Vec<SidecarChat> =
                recent_metrics.into_iter().map(SidecarChat::from).collect();

            let body = serde_json::to_string(&SidecarApiResponse {
                active_conversation_id: conv,
                retention_limit: active_prof.real_retention_tokens,
                compact_threshold: active_prof.critical_tokens,
                active,
                recent,
            })
            .unwrap_or_else(|_| "{}".to_string());

            let mut resp = Response::from_string(body);
            if let Ok(h) = Header::from_bytes("Content-Type", "application/json; charset=utf-8") {
                resp.add_header(h);
            }
            let _ = req.respond(resp);
            continue;
        }

        let _ = req.respond(Response::from_string("Not found").with_status_code(404));
    }
}
