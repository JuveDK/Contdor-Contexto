//! Vigilante quirúrgico en tiempo real del sistema de archivos sobre `transcript.jsonl`
//! y `annotations/*.pbtxt`, evitando vigilancia recursiva sobre decenas de miles de archivos en `brain/`.

use crate::transcript::{
    discover_annotation_roots, discover_brain_roots, find_transcript_for_conv,
    parse_annotation_file, parse_transcript_path_identity, AnnotationInfo,
};
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, UNIX_EPOCH};

/// Máximo de carpetas de logs de chats recientes pre-registradas al arrancar el watcher.
const MAX_INITIAL_WATCHED_CONVS: usize = 24;

/// Eventos emitidos por el vigilante de Antigravity hacia la UI del HUD.
#[derive(Debug, Clone)]
pub enum WatchEvent {
    TranscriptChanged {
        product: String,
        conv_id: String,
        path: PathBuf,
    },
    AnnotationViewed(AnnotationInfo),
}

enum WatcherCmd {
    Fs(notify::Result<Event>),
    WatchConv(String),
    WatchTranscriptPath(PathBuf),
}

/// Control ligero para registrar dinámicamente nuevos directorios `logs/` de chats activos.
#[derive(Clone)]
pub struct TranscriptWatchHandle {
    tx: mpsc::Sender<WatcherCmd>,
}

impl TranscriptWatchHandle {
    /// Asegura vigilancia no recursiva sobre `.system_generated/logs` de `conv_id`.
    pub fn watch_conv(&self, conv_id: &str) {
        if !conv_id.is_empty() {
            let _ = self.tx.send(WatcherCmd::WatchConv(conv_id.to_string()));
        }
    }

    /// Asegura vigilancia no recursiva sobre la carpeta padre de un `transcript.jsonl`.
    pub fn watch_transcript_path(&self, path: &Path) {
        if !path.as_os_str().is_empty() {
            let _ = self.tx.send(WatcherCmd::WatchTranscriptPath(path.to_path_buf()));
        }
    }
}

fn watch_non_recursive(
    watcher: &mut RecommendedWatcher,
    watched: &mut HashSet<PathBuf>,
    dir: &Path,
) {
    if dir.is_dir() && watched.insert(dir.to_path_buf()) {
        let _ = watcher.watch(dir, RecursiveMode::NonRecursive);
    }
}

fn attach_conv_dirs(
    watcher: &mut RecommendedWatcher,
    watched: &mut HashSet<PathBuf>,
    conv_dir: &Path,
) {
    let sys_gen = conv_dir.join(".system_generated");
    let logs = sys_gen.join("logs");
    if logs.is_dir() {
        watch_non_recursive(watcher, watched, &logs);
    } else if sys_gen.is_dir() {
        watch_non_recursive(watcher, watched, &sys_gen);
    } else if conv_dir.is_dir() {
        watch_non_recursive(watcher, watched, conv_dir);
    }
}

fn collect_recent_conv_dirs(brain_roots: &[PathBuf], limit: usize) -> Vec<PathBuf> {
    let mut list: Vec<(u128, PathBuf)> = Vec::new();
    for root in brain_roots {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let conv_dir = entry.path();
            if !conv_dir.is_dir() {
                continue;
            }
            let tp = conv_dir
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl");
            let mtime = fs::metadata(&tp)
                .or_else(|_| fs::metadata(&conv_dir))
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis())
                .unwrap_or(0);
            list.push((mtime, conv_dir));
        }
    }
    list.sort_by(|a, b| b.0.cmp(&a.0));
    list.truncate(limit);
    list.into_iter().map(|(_, p)| p).collect()
}

/// Inicia el watcher no recursivo en `annotations/`, `brain/` y las carpetas `.system_generated/logs`
/// de los chats recientes/activos, evitando saturar `ReadDirectoryChangesW` con `chunks/`.
pub fn spawn_transcript_watcher<F>(
    sensing_enabled: Arc<AtomicBool>,
    on_event: F,
) -> TranscriptWatchHandle
where
    F: Fn(WatchEvent) + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<WatcherCmd>();
    let handle = TranscriptWatchHandle { tx: tx.clone() };

    std::thread::spawn(move || {
        let tx_fs = tx.clone();
        let Ok(mut watcher) = RecommendedWatcher::new(
            move |res| {
                let _ = tx_fs.send(WatcherCmd::Fs(res));
            },
            Config::default().with_poll_interval(Duration::from_millis(100)),
        ) else {
            return;
        };

        let mut watched: HashSet<PathBuf> = HashSet::new();
        let mut brain_roots: Vec<PathBuf> = Vec::new();

        for (_product, root) in discover_annotation_roots() {
            watch_non_recursive(&mut watcher, &mut watched, &root);
        }
        for (_product, root) in discover_brain_roots() {
            watch_non_recursive(&mut watcher, &mut watched, &root);
            brain_roots.push(root);
        }
        for conv_dir in collect_recent_conv_dirs(&brain_roots, MAX_INITIAL_WATCHED_CONVS) {
            attach_conv_dirs(&mut watcher, &mut watched, &conv_dir);
        }

        for cmd in rx {
            match cmd {
                WatcherCmd::WatchConv(conv_id) => {
                    if let Some((_product, tp)) = find_transcript_for_conv(&conv_id)
                        && let Some(logs_dir) = tp.parent()
                    {
                        watch_non_recursive(&mut watcher, &mut watched, logs_dir);
                    } else {
                        for root in &brain_roots {
                            let conv_dir = root.join(&conv_id);
                            if conv_dir.is_dir() {
                                attach_conv_dirs(&mut watcher, &mut watched, &conv_dir);
                            }
                        }
                    }
                }
                WatcherCmd::WatchTranscriptPath(tp) => {
                    if let Some(logs_dir) = tp.parent() {
                        watch_non_recursive(&mut watcher, &mut watched, logs_dir);
                    }
                }
                WatcherCmd::Fs(res) => {
                    let Ok(ev) = res else {
                        continue;
                    };
                    let is_write = matches!(
                        ev.kind,
                        EventKind::Modify(_) | EventKind::Create(_) | EventKind::Any
                    );
                    if !is_write {
                        continue;
                    }
                    let sensing = sensing_enabled.load(Ordering::Relaxed);
                    for path in ev.paths {
                        let file_name = path.file_name().and_then(|n| n.to_str());
                        if file_name == Some("transcript.jsonl") {
                            if sensing
                                && let Some((product, conv_id)) = parse_transcript_path_identity(&path)
                            {
                                on_event(WatchEvent::TranscriptChanged {
                                    product,
                                    conv_id,
                                    path,
                                });
                            }
                            continue;
                        }
                        if path.extension().and_then(|e| e.to_str()) == Some("pbtxt") {
                            if sensing
                                && let Some(info) = parse_annotation_file(&path)
                            {
                                for root in &brain_roots {
                                    let conv_dir = root.join(&info.conv_id);
                                    if conv_dir.is_dir() {
                                        attach_conv_dirs(&mut watcher, &mut watched, &conv_dir);
                                    }
                                }
                                on_event(WatchEvent::AnnotationViewed(info));
                            }
                            continue;
                        }
                        // Detectar creación de nuevos chats/carpetas `.system_generated/logs` en tiempo real.
                        if path.is_dir() {
                            if file_name == Some("logs") {
                                watch_non_recursive(&mut watcher, &mut watched, &path);
                            } else if file_name == Some(".system_generated") {
                                let logs = path.join("logs");
                                if logs.is_dir() {
                                    watch_non_recursive(&mut watcher, &mut watched, &logs);
                                } else {
                                    watch_non_recursive(&mut watcher, &mut watched, &path);
                                }
                            } else if path.parent().is_some_and(|p| brain_roots.iter().any(|r| r == p)) {
                                attach_conv_dirs(&mut watcher, &mut watched, &path);
                            }
                        }
                    }
                }
            }
        }
    });

    handle
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn test_collect_recent_conv_dirs_ignores_non_dirs_and_respects_limit() {
        let root = std::env::temp_dir().join(format!("agy_watch_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let c1 = root.join("conv-old").join(".system_generated").join("logs");
        let c2 = root.join("conv-new").join(".system_generated").join("logs");
        fs::create_dir_all(&c1).unwrap();
        fs::write(c1.join("transcript.jsonl"), "{}\n").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::create_dir_all(&c2).unwrap();
        fs::write(c2.join("transcript.jsonl"), "{}\n").unwrap();
        fs::write(root.join("stray.txt"), "x").unwrap();

        let dirs = collect_recent_conv_dirs(std::slice::from_ref(&root), 1);
        assert_eq!(dirs.len(), 1);
        assert_eq!(dirs[0].file_name().and_then(|n| n.to_str()), Some("conv-new"));

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();
        assert!(now_ms > 0);
        let _ = fs::remove_dir_all(&root);
    }
}

