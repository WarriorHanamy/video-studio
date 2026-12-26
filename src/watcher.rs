use crate::agent::{JobManager, StudioEvent};
use crate::config::AppConfig;
use crate::media::probe_video;
use crate::project::ProjectStore;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, RwLock, broadcast, mpsc};
use tokio::task::JoinHandle;

#[derive(Debug, Clone)]
enum WatchSignal {
    CodeChanged(String),
    VersionRenderWritten(String, PathBuf),
}

fn classify_path(root: &Path, path: &Path) -> Option<WatchSignal> {
    let rel = path.strip_prefix(root).ok()?;
    let comps: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => Some(os.to_string_lossy().to_string()),
            _ => None,
        })
        .collect();
    if comps.len() < 3 {
        return None;
    }
    let project_id = &comps[0];
    if !AppConfig::is_safe_id(project_id) {
        return None;
    }

    if comps[1] == "code" {
        if comps
            .iter()
            .skip(2)
            .any(|c| c == "__pycache__" || c.starts_with('.'))
        {
            return None;
        }
        let fname = comps.last()?;
        if fname.ends_with(".json") || fname.ends_with(".py") {
            return Some(WatchSignal::CodeChanged(project_id.clone()));
        }
    } else if comps[1] == "versions"
        && comps.len() == 4
        && comps[2].starts_with('v')
        && comps[2] != "v0"
        && comps[3] == "render.mp4"
    {
        return Some(WatchSignal::VersionRenderWritten(
            project_id.clone(),
            path.to_path_buf(),
        ));
    }

    None
}

fn compute_code_hash(store: &ProjectStore, project_id: &str) -> Option<u64> {
    let code_dir = store.code_dir(project_id).ok()?;
    let scene = fs::read(code_dir.join("scene.json")).ok()?;
    let pipeline = fs::read(code_dir.join("pipeline.py")).ok()?;
    let mut h = DefaultHasher::new();
    scene.hash(&mut h);
    b"\x00---\x00".hash(&mut h);
    pipeline.hash(&mut h);
    Some(h.finish())
}

/// Spawns the always-on filesystem watcher that powers **Real-Time Re-Render**:
/// - Whenever `code/{scene.json,pipeline.py}` changes while Astra is running -> fast isolated
///   NVENC live preview (`versions/live_preview.mp4`) + `live_preview_ready` SSE.
/// - Whenever `code/{scene.json,pipeline.py}` changes while idle (external/T3 mobile/editor) ->
///   automatic deterministic `render_from_code` + Git commit + `version_created` SSE.
/// - Whenever Astra writes `versions/vN/render.mp4` -> instant `live_preview_ready` SSE before
///   Astra even finishes its post-render verification text.
pub fn spawn_realtime_watcher(
    cfg: Arc<RwLock<AppConfig>>,
    store: Arc<ProjectStore>,
    jobs: Arc<JobManager>,
    events: broadcast::Sender<StudioEvent>,
) -> Option<RecommendedWatcher> {
    let root = store.productions_root().to_path_buf();
    let _ = fs::create_dir_all(&root);
    let (tx, mut rx) = mpsc::unbounded_channel::<WatchSignal>();

    let root_for_cb = root.clone();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| match res {
        Ok(ev) => {
            if matches!(
                ev.kind,
                EventKind::Create(_) | EventKind::Modify(_) | EventKind::Any
            ) {
                for p in &ev.paths {
                    if let Some(sig) = classify_path(&root_for_cb, p) {
                        let _ = tx.send(sig);
                    }
                }
            }
        }
        Err(err) => {
            tracing::warn!("Realtime code watcher error: {err}");
        }
    })
    .ok()?;

    if let Err(err) = watcher.watch(&root, RecursiveMode::Recursive) {
        tracing::warn!("Failed to watch {}: {err}", root.display());
        return None;
    }

    tracing::info!(
        "Real-time Code-as-Truth watcher active on {}",
        root.display()
    );

    tokio::spawn(async move {
        let last_hashes: Arc<Mutex<HashMap<String, u64>>> = Arc::new(Mutex::new(HashMap::new()));
        let preview_rev = Arc::new(AtomicU64::new(1));
        let mut code_timers: HashMap<String, JoinHandle<()>> = HashMap::new();
        let mut render_timers: HashMap<String, JoinHandle<()>> = HashMap::new();

        while let Some(sig) = rx.recv().await {
            match sig {
                WatchSignal::CodeChanged(pid) => {
                    if let Some(prev) = code_timers.remove(&pid) {
                        prev.abort();
                    }
                    let cfg_c = cfg.clone();
                    let store_c = store.clone();
                    let jobs_c = jobs.clone();
                    let events_c = events.clone();
                    let hashes_c = last_hashes.clone();
                    let rev_c = preview_rev.clone();
                    let pid_c = pid.clone();

                    let handle = tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(450)).await;
                        handle_code_changed(
                            pid_c, cfg_c, store_c, jobs_c, events_c, hashes_c, rev_c,
                        )
                        .await;
                    });
                    code_timers.insert(pid, handle);
                }
                WatchSignal::VersionRenderWritten(pid, render_path) => {
                    if let Some(prev) = render_timers.remove(&pid) {
                        prev.abort();
                    }
                    let cfg_c = cfg.clone();
                    let store_c = store.clone();
                    let jobs_c = jobs.clone();
                    let events_c = events.clone();
                    let rev_c = preview_rev.clone();
                    let pid_c = pid.clone();

                    let handle = tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(400)).await;
                        handle_version_render_preview(
                            pid_c,
                            render_path,
                            cfg_c,
                            store_c,
                            jobs_c,
                            events_c,
                            rev_c,
                        )
                        .await;
                    });
                    render_timers.insert(pid, handle);
                }
            }
        }
    });

    Some(watcher)
}

async fn handle_code_changed(
    pid: String,
    cfg: Arc<RwLock<AppConfig>>,
    store: Arc<ProjectStore>,
    jobs: Arc<JobManager>,
    events: broadcast::Sender<StudioEvent>,
    last_hashes: Arc<Mutex<HashMap<String, u64>>>,
    preview_rev: Arc<AtomicU64>,
) {
    // 1. Always push live code refresh so the </> Code viewer updates immediately
    let _ = events.send(StudioEvent {
        kind: "code_changed".to_string(),
        payload: serde_json::json!({ "project_id": pid }),
    });

    let Some(cur_hash) = compute_code_hash(&store, &pid) else {
        return;
    };
    {
        let map = last_hashes.lock().await;
        if map.get(&pid).copied() == Some(cur_hash) {
            return;
        }
    }

    if jobs.is_project_busy(&pid).await {
        // Case A: Astra is actively editing -> compile isolated real-time preview (~500ms NVENC!)
        let _ = events.send(StudioEvent {
            kind: "live_render_status".to_string(),
            payload: serde_json::json!({
                "project_id": pid,
                "phase": "compiling",
                "detail": "检测到 Astra 更新 code/，实时重渲染预览中…",
            }),
        });
        match store.compile_live_preview(&pid).await {
            Ok((_, elapsed_ms)) => {
                last_hashes.lock().await.insert(pid.clone(), cur_hash);
                let rev = preview_rev.fetch_add(1, Ordering::Relaxed);
                let _ = events.send(StudioEvent {
                    kind: "live_preview_ready".to_string(),
                    payload: serde_json::json!({
                        "project_id": pid,
                        "elapsed_ms": elapsed_ms,
                        "rev": rev,
                        "source": "code_live",
                    }),
                });
                let _ = events.send(StudioEvent {
                    kind: "live_render_status".to_string(),
                    payload: serde_json::json!({
                        "project_id": pid,
                        "phase": "preview_ready",
                        "detail": format!("⚡ 实时预览已刷新 ({elapsed_ms}ms)"),
                    }),
                });
            }
            Err(err) => {
                tracing::debug!("Live preview skipped while Astra mid-write ({pid}): {err:#}");
                let _ = events.send(StudioEvent {
                    kind: "live_render_status".to_string(),
                    payload: serde_json::json!({
                        "project_id": pid,
                        "phase": "pending",
                        "detail": "Astra 正在同步更新 scene.json / pipeline.py…",
                    }),
                });
            }
        }
        return;
    }

    // Case B: Project is idle -> only auto-render if code/ has real uncommitted changes
    if !store.has_uncommitted_code_changes(&pid).await {
        last_hashes.lock().await.insert(pid.clone(), cur_hash);
        return;
    }

    let plock = jobs.lock_for_project(&pid).await;
    let _guard = plock.lock().await;
    if jobs.is_project_busy(&pid).await || !store.has_uncommitted_code_changes(&pid).await {
        return;
    }

    let cfg_snap = cfg.read().await.clone();
    let _ = events.send(StudioEvent {
        kind: "live_render_status".to_string(),
        payload: serde_json::json!({
            "project_id": pid,
            "phase": "compiling",
            "detail": "检测到 code/ 变更，实时重渲染新版本…",
        }),
    });

    match store
        .render_from_code(
            &cfg_snap,
            &pid,
            "实时重渲染 (Code 变更自动编译)".to_string(),
        )
        .await
    {
        Ok(ver) => {
            last_hashes.lock().await.insert(pid.clone(), cur_hash);
            let _ = events.send(StudioEvent {
                kind: "live_render_status".to_string(),
                payload: serde_json::json!({
                    "project_id": pid,
                    "phase": "done",
                    "detail": format!("✓ v{} 实时重渲染完成 ({}ms)", ver.version, ver.elapsed_ms),
                }),
            });
            let _ = events.send(StudioEvent {
                kind: "version_created".to_string(),
                payload: serde_json::json!({
                    "project_id": pid,
                    "version": ver,
                }),
            });
        }
        Err(err) => {
            tracing::warn!("Auto re-render on code change failed for {pid}: {err:#}");
            let _ = events.send(StudioEvent {
                kind: "live_render_status".to_string(),
                payload: serde_json::json!({
                    "project_id": pid,
                    "phase": "error",
                    "detail": format!("实时编译失败: {err:#}"),
                }),
            });
        }
    }
}

async fn handle_version_render_preview(
    pid: String,
    render_path: PathBuf,
    cfg: Arc<RwLock<AppConfig>>,
    store: Arc<ProjectStore>,
    jobs: Arc<JobManager>,
    events: broadcast::Sender<StudioEvent>,
    preview_rev: Arc<AtomicU64>,
) {
    if !jobs.is_project_busy(&pid).await || !render_path.is_file() {
        return;
    }
    let ffprobe_bin = cfg.read().await.ffprobe_bin.clone();
    // Ensure FFmpeg finished writing moov atom cleanly before surfacing live preview
    if probe_video(&ffprobe_bin, &render_path).await.is_err() {
        return;
    }
    let Ok(live_path) = store.live_preview_path(&pid) else {
        return;
    };
    let tmp = live_path.with_file_name(format!(
        ".live_copy_{}.mp4",
        &uuid::Uuid::new_v4().to_string()[..8]
    ));
    if fs::copy(&render_path, &tmp).is_ok() && fs::rename(&tmp, &live_path).is_ok() {
        let rev = preview_rev.fetch_add(1, Ordering::Relaxed);
        let _ = events.send(StudioEvent {
            kind: "live_preview_ready".to_string(),
            payload: serde_json::json!({
                "project_id": pid,
                "elapsed_ms": 0,
                "rev": rev,
                "source": "astra_render",
            }),
        });
        let _ = events.send(StudioEvent {
            kind: "live_render_status".to_string(),
            payload: serde_json::json!({
                "project_id": pid,
                "phase": "preview_ready",
                "detail": "⚡ 新版成片已实时上屏（Astra 验收收尾中）",
            }),
        });
    } else {
        let _ = fs::remove_file(&tmp);
    }
}
