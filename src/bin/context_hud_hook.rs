//! Hook ultrarrápido (<2 ms) para `hooks.json` de Antigravity.
//! Lee el evento de stdin, notifica al HUD por Named Pipe / archivo atómico,
//! evalúa la pausa de auto-compactación en `PreInvocation` (0 tokens) y responde JSON válido.

use antigravity_context_hud::autocompact::{
    build_pre_invocation_terminate_json, evaluate_pre_invocation, is_compact_command, load_control,
    save_control, PreInvocationDecision,
};
use antigravity_context_hud::ipc::{load_chat_models, save_last_hook_state, send_pipe_event};
use antigravity_context_hud::model::{
    model_profile, now_epoch_ms, AntigravityHookStdin, HookIpcMessage,
};
use antigravity_context_hud::transcript::{
    find_transcript_for_conv, normalize_transcript_path, TranscriptCursor,
};
use std::io::{self, Read, Write};

fn read_chat_tokens_for_hook(
    conv_id: &str,
    raw_transcript_path: &str,
    model_name: &str,
) -> (u64, u64, u64) {
    let norm = normalize_transcript_path(raw_transcript_path);
    let tp = if !norm.is_empty() && std::path::Path::new(&norm).is_file() {
        norm
    } else if let Some((_, path)) = find_transcript_for_conv(conv_id) {
        path.to_string_lossy().into_owned()
    } else {
        String::new()
    };

    let (exact_tokens, checkpoint_count) = if !tp.is_empty() {
        let mut cursor = TranscriptCursor::new(conv_id.to_string(), tp, "Antigravity".to_string());
        cursor.sync_incremental();
        (
            cursor.metrics.exact_context_tokens(),
            cursor.metrics.checkpoint_count,
        )
    } else {
        (0, 0)
    };

    let resolved_model = if !model_name.trim().is_empty() {
        model_name.to_string()
    } else {
        load_chat_models()
            .get(conv_id)
            .cloned()
            .unwrap_or_default()
    };
    let real_limit = model_profile(&resolved_model).real_retention_tokens;
    (exact_tokens, checkpoint_count, real_limit)
}

fn main() {
    let mut input = String::new();
    let _ = io::stdin().take(262_144).read_to_string(&mut input);

    let mut is_pre_tool = input.contains("\"PreToolUse\"");
    let mut custom_reply: Option<String> = None;

    if let Ok(parsed) = serde_json::from_str::<AntigravityHookStdin>(input.trim()) {
        if parsed.hook_event_name == "PreToolUse" {
            is_pre_tool = true;
        }
        if !parsed.conversation_id.is_empty() {
            let now = now_epoch_ms();
            let mut msg_kind = "hook".to_string();
            let mut term_reason = parsed.termination_reason.clone();

            if parsed.hook_event_name == "PreInvocation" {
                let mut ctrl = load_control();
                let need_eval = ctrl.enabled
                    || ctrl.manual_pause_conv.as_deref() == Some(parsed.conversation_id.as_str())
                    || is_compact_command(&parsed.last_user_input);
                if need_eval {
                    let (exact_tokens, checkpoint_count, real_limit) = if is_compact_command(
                        &parsed.last_user_input,
                    ) {
                        (0, 0, 0)
                    } else {
                        read_chat_tokens_for_hook(
                            &parsed.conversation_id,
                            &parsed.transcript_path,
                            &parsed.model_name,
                        )
                    };
                    let (decision, mutated) = evaluate_pre_invocation(
                        &mut ctrl,
                        &parsed.conversation_id,
                        &parsed.last_user_input,
                        exact_tokens,
                        real_limit,
                        checkpoint_count,
                        now,
                    );
                    if mutated {
                        save_control(&ctrl);
                    }
                    if let PreInvocationDecision::PauseForCompact {
                        manual,
                        exact_tokens,
                        real_limit,
                    } = decision
                    {
                        msg_kind = "autocompact_pause".to_string();
                        term_reason = if manual {
                            "MANUAL".to_string()
                        } else {
                            "AUTO_180K".to_string()
                        };
                        custom_reply = Some(build_pre_invocation_terminate_json(
                            manual,
                            exact_tokens,
                            real_limit,
                        ));
                    }
                }
            }

            let msg = HookIpcMessage {
                kind: msg_kind,
                conversation_id: parsed.conversation_id,
                transcript_path: parsed.transcript_path,
                workspace_paths: parsed.workspace_paths,
                model_name: parsed.model_name,
                hook_event_name: parsed.hook_event_name,
                tool_name: parsed.tool_call.map(|t| t.name).unwrap_or_default(),
                termination_reason: term_reason,
                timestamp_ms: now,
            };
            save_last_hook_state(&msg);
            let _ = send_pipe_event(&msg);
        }
    }

    let mut out = io::stdout().lock();
    if let Some(reply) = custom_reply {
        let _ = out.write_all(reply.as_bytes());
    } else if is_pre_tool {
        let _ = out.write_all(br#"{"decision":"allow"}"#);
    } else {
        let _ = out.write_all(b"{}");
    }
    let _ = out.write_all(b"\n");
    let _ = out.flush();
}
