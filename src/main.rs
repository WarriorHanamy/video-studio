mod agent;
mod config;
mod media;
mod p0_ops;
mod project;
mod watcher;
mod window;

use crate::agent::{DirectorEditRequest, JobManager, RecoverCodeRequest, StudioEvent};
use crate::config::AppConfig;
use crate::media::{capture_frame_png, detect_nvenc};
use crate::project::{CueMarker, EditAnchor, ProjectStore};
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::{RwLock, broadcast};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;

const INDEX_HTML: &str = include_str!("../ui/index.html");
const STYLES_CSS: &str = include_str!("../ui/styles.css");
const APP_JS: &str = include_str!("../ui/app.js");

#[derive(Clone)]
struct AppState {
    cfg: Arc<RwLock<AppConfig>>,
    store: Arc<ProjectStore>,
    jobs: Arc<JobManager>,
    events: broadcast::Sender<StudioEvent>,
    nvenc_available: bool,
}

#[derive(Deserialize)]
struct ImportReq {
    path: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    copy: Option<bool>,
}

#[derive(Deserialize)]
struct SetActiveReq {
    version: u32,
}

#[derive(Deserialize)]
struct CaptureFrameReq {
    version: u32,
    time_sec: f64,
    #[serde(default)]
    note: Option<String>,
}

#[derive(Deserialize)]
struct AddContextReq {
    path: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    note: String,
}

#[derive(Deserialize)]
struct TimelineStateReq {
    #[serde(default)]
    markers: Vec<CueMarker>,
    #[serde(default)]
    last_selection: Option<EditAnchor>,
}

#[derive(Deserialize)]
struct CodeFileQuery {
    path: String,
}

#[derive(Deserialize)]
struct WriteCodeFileReq {
    path: String,
    content: String,
}

#[derive(Deserialize)]
struct RenderCodeReq {
    #[serde(default)]
    label: Option<String>,
}

#[derive(Deserialize)]
struct DetectSilenceReq {
    #[serde(default = "default_noise_db")]
    noise_db: f64,
    #[serde(default = "default_min_dur")]
    min_dur: f64,
}
fn default_noise_db() -> f64 {
    -35.0
}
fn default_min_dur() -> f64 {
    0.55
}

#[derive(Deserialize)]
struct TranscribeReq {
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    model: Option<String>,
}

#[derive(Deserialize)]
struct ImportSrtReq {
    #[serde(default)]
    srt_text: Option<String>,
    #[serde(default)]
    asset_id: Option<String>,
}

#[derive(Deserialize)]
struct TranslateBilingualReq {
    #[serde(default = "default_target_lang")]
    target_lang: String,
}
fn default_target_lang() -> String {
    "English".to_string()
}

#[derive(Deserialize)]
struct UpdateP0StateReq {
    p0: crate::p0_ops::P0State,
    #[serde(default)]
    compile: bool,
    #[serde(default)]
    base_version: Option<u32>,
    #[serde(default)]
    label: Option<String>,
}

#[derive(Deserialize)]
struct ConfigPatch {
    agent_backend: Option<String>,
    t3_provider: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
    prefer_nvenc: Option<bool>,
    font_path: Option<String>,
    watch_dirs: Option<Vec<String>>,
}

async fn index_html() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn styles_css() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLES_CSS,
    )
        .into_response()
}

async fn app_js() -> Response {
    (
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        APP_JS,
    )
        .into_response()
}

async fn api_health(State(st): State<AppState>) -> Json<serde_json::Value> {
    let cfg = st.cfg.read().await.clone();
    Json(serde_json::json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "nvenc_available": st.nvenc_available,
        "agent_backend": cfg.agent_backend,
        "t3_provider": cfg.t3_provider,
        "model": cfg.model,
        "reasoning_effort": cfg.reasoning_effort,
        "font_path": cfg.font_path,
        "workspace_dir": cfg.workspace_dir,
    }))
}

async fn api_get_config(State(st): State<AppState>) -> Json<AppConfig> {
    Json(st.cfg.read().await.clone())
}

async fn api_update_config(
    State(st): State<AppState>,
    Json(patch): Json<ConfigPatch>,
) -> Result<Json<AppConfig>, (StatusCode, String)> {
    let mut cfg = st.cfg.write().await;
    if let Some(b) = patch.agent_backend
        && matches!(b.as_str(), "t3" | "codex")
    {
        cfg.agent_backend = b;
    }
    if let Some(p) = patch.t3_provider
        && !p.trim().is_empty()
    {
        cfg.t3_provider = p.trim().to_string();
    }
    if let Some(m) = patch.model
        && !m.trim().is_empty()
    {
        cfg.model = m.trim().to_string();
    }
    if let Some(e) = patch.reasoning_effort {
        let valid = AppConfig::validate_effort(&e)
            .map_err(|err| (StatusCode::BAD_REQUEST, err.to_string()))?;
        cfg.reasoning_effort = valid;
    }
    if let Some(nv) = patch.prefer_nvenc {
        cfg.prefer_nvenc = nv;
    }
    if let Some(fp) = patch.font_path {
        cfg.font_path = fp.trim().to_string();
    }
    if let Some(dirs) = patch.watch_dirs {
        cfg.watch_dirs = dirs
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect();
    }
    cfg.save()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(cfg.clone()))
}

async fn api_local_videos(State(st): State<AppState>) -> Json<serde_json::Value> {
    let cfg = st.cfg.read().await.clone();
    let exts = ["mp4", "mov", "mkv", "webm", "m4v", "avi"];
    let mut files = Vec::new();
    for dir in &cfg.watch_dirs {
        if let Ok(entries) = fs::read_dir(dir) {
            for ent in entries.flatten() {
                let p = ent.path();
                if let Some(ext) = p.extension().and_then(|s| s.to_str())
                    && exts.contains(&ext.to_ascii_lowercase().as_str())
                {
                    let size = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                    files.push(serde_json::json!({
                        "name": p.file_name().and_then(|s| s.to_str()).unwrap_or(""),
                        "path": p.to_string_lossy(),
                        "size_bytes": size,
                    }));
                }
            }
        }
    }
    Json(serde_json::json!({ "files": files }))
}

async fn api_list_projects(
    State(st): State<AppState>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let list = st
        .store
        .list()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "projects": list })))
}

async fn api_get_project(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let proj = st
        .store
        .load(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    Ok(Json(serde_json::json!(proj)))
}

async fn api_import_project(
    State(st): State<AppState>,
    Json(req): Json<ImportReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = st.cfg.read().await.clone();
    let p = PathBuf::from(req.path.trim());
    let proj = st
        .store
        .import_video(&cfg, req.title, &p, req.copy.unwrap_or(false))
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;

    // Automatically reverse-recover MP4 -> Code-as-Truth in background (zero manual click)
    let _ = st
        .jobs
        .clone()
        .start_recover_code(
            cfg,
            st.store.clone(),
            proj.id.clone(),
            RecoverCodeRequest {
                reasoning_effort: None,
                hint: String::new(),
            },
        )
        .await;

    Ok(Json(serde_json::json!(proj)))
}

async fn api_upload_project(
    State(st): State<AppState>,
    mut multipart: Multipart,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = st.cfg.read().await.clone();
    let mut filename = String::from("upload.mp4");
    let mut title: Option<String> = None;
    let mut tmp_path: Option<PathBuf> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    {
        let name = field.name().unwrap_or("").to_string();
        if name == "title" {
            if let Ok(t) = field.text().await
                && !t.trim().is_empty()
            {
                title = Some(t.trim().to_string());
            }
        } else if name == "file" {
            if let Some(fname) = field.file_name() {
                filename = fname.to_string();
            }
            let bytes = field
                .bytes()
                .await
                .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
            let tmp_dir = cfg.workspace_dir.join("tmp_uploads");
            fs::create_dir_all(&tmp_dir)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            let ext = Path::new(&filename)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("mp4");
            let dest = tmp_dir.join(format!("{}.{ext}", uuid::Uuid::new_v4()));
            fs::write(&dest, &bytes)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            tmp_path = Some(dest);
        }
    }

    let Some(src) = tmp_path else {
        return Err((StatusCode::BAD_REQUEST, "Missing file field".to_string()));
    };
    let derived_title = title.or_else(|| {
        Path::new(&filename)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.to_string())
    });
    let res = st.store.import_video(&cfg, derived_title, &src, true).await;
    let _ = fs::remove_file(&src);
    let proj = res.map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;

    // Automatically reverse-recover uploaded MP4 -> Code-as-Truth in background
    let _ = st
        .jobs
        .clone()
        .start_recover_code(
            cfg,
            st.store.clone(),
            proj.id.clone(),
            RecoverCodeRequest {
                reasoning_effort: None,
                hint: String::new(),
            },
        )
        .await;

    Ok(Json(serde_json::json!(proj)))
}

async fn api_set_active_version(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<SetActiveReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let mut proj = st
        .store
        .load(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    if !proj.versions.iter().any(|v| v.version == req.version) {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("Version v{} not found", req.version),
        ));
    }
    proj.active_version = req.version;
    st.store
        .save(&proj)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!(proj)))
}

async fn api_save_timeline_state(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<TimelineStateReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let proj = st
        .store
        .save_timeline_state(&id, req.markers, req.last_selection)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!(proj)))
}

async fn api_add_context_project(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<AddContextReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let rec = st
        .store
        .add_context_project(&id, &req.path, req.label, req.note)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(serde_json::json!(rec)))
}

async fn api_remove_context_project(
    State(st): State<AppState>,
    AxumPath((id, ctx_id)): AxumPath<(String, String)>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let proj = st
        .store
        .remove_context_project(&id, &ctx_id)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!(proj)))
}

// ---- Code-as-Truth APIs ----

async fn api_recover_code(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<RecoverCodeRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = st.cfg.read().await.clone();
    let job = st
        .jobs
        .clone()
        .start_recover_code(cfg, st.store.clone(), id, req)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(serde_json::json!({ "job": job })))
}

async fn api_list_code_files(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let proj = st
        .store
        .load(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    let files = st
        .store
        .list_code_files(&id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({
        "code_ready": proj.code_ready,
        "code_summary": proj.code_summary,
        "files": files,
    })))
}

async fn api_read_code_file(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<CodeFileQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let content = st
        .store
        .read_code_file(&id, &q.path)
        .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    Ok(Json(serde_json::json!({
        "path": q.path,
        "content": content,
    })))
}

async fn api_write_code_file(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<WriteCodeFileReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    st.store
        .write_code_file(&id, &req.path, &req.content)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!({ "ok": true, "path": req.path })))
}

async fn api_render_from_code(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<RenderCodeReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = st.cfg.read().await.clone();
    let label = req
        .label
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "手动改 Code 确定性重渲染".to_string());
    let ver = st
        .store
        .render_from_code(&cfg, &id, label)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;

    let _ = st.events.send(StudioEvent {
        kind: "version_created".to_string(),
        payload: serde_json::json!({
            "project_id": id,
            "version": ver,
        }),
    });
    Ok(Json(serde_json::json!({ "version": ver })))
}

async fn api_version_diff(
    State(st): State<AppState>,
    AxumPath((id, ver)): AxumPath<(String, u32)>,
) -> Response {
    let Ok(proj) = st.store.load(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(vrec) = proj.versions.iter().find(|v| v.version == ver) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if vrec.git_commit.is_empty() {
        return (
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            "（该版本无 Git 代码提交记录）",
        )
            .into_response();
    }
    match st.store.git_show_commit(&id, &vrec.git_commit).await {
        Ok(diff) => ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], diff).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

// ---- Media Streaming & Assets ----

async fn stream_file_with_range(path: &Path, headers: &HeaderMap, content_type: &str) -> Response {
    let Ok(meta) = tokio::fs::metadata(path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let total = meta.len();
    if total == 0 {
        return StatusCode::NOT_FOUND.into_response();
    }

    let range_hdr = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| parse_byte_range(s, total));

    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    if let Some((start, end)) = range_hdr {
        let len = end - start + 1;
        if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
            return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        }
        let mut buf = vec![0u8; len as usize];
        if file.read_exact(&mut buf).await.is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_TYPE, content_type)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_LENGTH, len.to_string())
            .header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{end}/{total}"),
            )
            .header(header::CACHE_CONTROL, "no-store, no-cache, must-revalidate")
            .body(Body::from(buf))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
    } else {
        let mut buf = Vec::with_capacity(total as usize);
        if file.read_to_end(&mut buf).await.is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, content_type)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_LENGTH, total.to_string())
            .header(header::CACHE_CONTROL, "no-store, no-cache, must-revalidate")
            .body(Body::from(buf))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
    }
}

fn parse_byte_range(hdr: &str, total: u64) -> Option<(u64, u64)> {
    let rest = hdr.strip_prefix("bytes=")?;
    let first = rest.split(',').next()?.trim();
    let (s_str, e_str) = first.split_once('-')?;
    if s_str.is_empty() {
        let suffix: u64 = e_str.parse().ok()?;
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = s_str.parse().ok()?;
    if start >= total {
        return None;
    }
    let max_chunk = 8 * 1024 * 1024u64;
    let end = if e_str.is_empty() {
        (start + max_chunk - 1).min(total - 1)
    } else {
        e_str.parse::<u64>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

async fn api_version_video(
    State(st): State<AppState>,
    AxumPath((id, ver)): AxumPath<(String, u32)>,
    headers: HeaderMap,
) -> Response {
    let Ok(path) = st.store.version_video_path(&id, ver) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    stream_file_with_range(&path, &headers, "video/mp4").await
}

async fn api_live_preview_video(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    let Ok(path) = st.store.live_preview_path(&id) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    stream_file_with_range(&path, &headers, "video/mp4").await
}

async fn api_version_filmstrip(
    State(st): State<AppState>,
    AxumPath((id, ver)): AxumPath<(String, u32)>,
) -> Response {
    let Ok(vdir) = st.store.version_dir(&id, ver) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(bytes) = fs::read(vdir.join("filmstrip.jpg")) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    ([(header::CONTENT_TYPE, "image/jpeg")], bytes).into_response()
}

async fn api_version_waveform(
    State(st): State<AppState>,
    AxumPath((id, ver)): AxumPath<(String, u32)>,
) -> Response {
    let Ok(vdir) = st.store.version_dir(&id, ver) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let text = fs::read_to_string(vdir.join("waveform.json")).unwrap_or_else(|_| "[]".to_string());
    ([(header::CONTENT_TYPE, "application/json")], text).into_response()
}

async fn api_version_storyboard(
    State(st): State<AppState>,
    AxumPath((id, ver)): AxumPath<(String, u32)>,
) -> Response {
    let Ok(vdir) = st.store.version_dir(&id, ver) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(bytes) = fs::read(vdir.join("storyboard.png")) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    ([(header::CONTENT_TYPE, "image/png")], bytes).into_response()
}

async fn api_version_script(
    State(st): State<AppState>,
    AxumPath((id, ver)): AxumPath<(String, u32)>,
) -> Response {
    let Ok(vdir) = st.store.version_dir(&id, ver) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if let Ok(text) = fs::read_to_string(vdir.join("cut.sh")) {
        return ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response();
    }
    if let Ok(code_dir) = st.store.code_dir(&id)
        && let Ok(text) = fs::read_to_string(code_dir.join("pipeline.py"))
    {
        return ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

async fn api_capture_frame(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<CaptureFrameReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = st.cfg.read().await.clone();
    let vpath = st
        .store
        .version_video_path(&id, req.version)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let tmp_png = cfg
        .workspace_dir
        .join(format!("frame_{}.png", uuid::Uuid::new_v4()));
    capture_frame_png(&cfg.ffmpeg_bin, &vpath, req.time_sec, &tmp_png)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let bytes =
        fs::read(&tmp_png).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let _ = fs::remove_file(&tmp_png);

    let fname = format!("frame_v{}_{:.2}s.png", req.version, req.time_sec);
    let note = req.note.unwrap_or_else(|| {
        format!(
            "截取自 v{} @ {:.3}s 的画面参考帧",
            req.version, req.time_sec
        )
    });
    let rec = st
        .store
        .add_asset(&id, "frame", &fname, &bytes, note)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!(rec)))
}

async fn api_upload_asset(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    mut multipart: Multipart,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let mut kind = String::from("image");
    let mut note = String::new();
    let mut filename = String::from("asset.bin");
    let mut data: Option<Vec<u8>> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    {
        match field.name().unwrap_or("") {
            "kind" => {
                if let Ok(k) = field.text().await
                    && !k.trim().is_empty()
                {
                    kind = k.trim().to_string();
                }
            }
            "note" => {
                if let Ok(n) = field.text().await {
                    note = n.trim().to_string();
                }
            }
            "file" => {
                if let Some(fname) = field.file_name() {
                    filename = fname.to_string();
                }
                let bytes = field
                    .bytes()
                    .await
                    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
                data = Some(bytes.to_vec());
            }
            _ => {}
        }
    }

    let Some(bytes) = data else {
        return Err((StatusCode::BAD_REQUEST, "Missing file field".to_string()));
    };
    let rec = st
        .store
        .add_asset(&id, &kind, &filename, &bytes, note)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(serde_json::json!(rec)))
}

async fn api_delete_asset(
    State(st): State<AppState>,
    AxumPath((id, asset_id)): AxumPath<(String, String)>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let proj = st
        .store
        .delete_asset(&id, &asset_id)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!(proj)))
}

async fn api_get_asset(
    State(st): State<AppState>,
    AxumPath((id, asset_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let Ok(proj) = st.store.load(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(att) = proj.assets.iter().find(|a| a.id == asset_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(dir) = st.store.assets_dir(&id) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = dir.join(&att.stored_name);
    let lower = att.stored_name.to_ascii_lowercase();
    let ctype = if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".mp3") {
        "audio/mpeg"
    } else if lower.ends_with(".wav") {
        "audio/wav"
    } else if lower.ends_with(".webm") {
        "audio/webm"
    } else if lower.ends_with(".mp4") || lower.ends_with(".mov") {
        return stream_file_with_range(&path, &headers, "video/mp4").await;
    } else {
        "application/octet-stream"
    };
    let Ok(bytes) = fs::read(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    ([(header::CONTENT_TYPE, ctype)], bytes).into_response()
}

async fn api_direct_edit(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<DirectorEditRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if req.prompt.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Prompt cannot be empty".to_string(),
        ));
    }
    let cfg = st.cfg.read().await.clone();
    let job = st
        .jobs
        .clone()
        .start_director_edit(cfg, st.store.clone(), id, req)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(serde_json::json!({ "job": job })))
}

// ---- P0 Jianying-Grade Agentic NLE Routes ----

async fn api_p0_detect_silence(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<DetectSilenceReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = st.cfg.read().await.clone();
    let v0 = st
        .store
        .source_mp4_path(&id)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let silences = crate::p0_ops::detect_silences(&cfg.ffmpeg_bin, &v0, req.noise_db, req.min_dur)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let mut proj = st
        .store
        .load(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    proj.p0.silences = silences;
    proj.updated_at = chrono::Utc::now().to_rfc3339();
    st.store
        .save(&proj)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!(proj)))
}

async fn api_p0_transcribe(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<TranscribeReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = st.cfg.read().await.clone();
    let v0 = st
        .store
        .source_mp4_path(&id)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let segs = crate::p0_ops::transcribe_local_whisper(
        &cfg,
        &v0,
        req.language.as_deref(),
        req.model.as_deref(),
    )
    .await
    .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    let mut proj = st
        .store
        .load(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    proj.p0.transcript = segs;
    proj.updated_at = chrono::Utc::now().to_rfc3339();
    st.store
        .save(&proj)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!(proj)))
}

async fn api_p0_import_srt(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<ImportSrtReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let mut proj = st
        .store
        .load(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    let raw = if let Some(txt) = req.srt_text.filter(|s| !s.trim().is_empty()) {
        txt
    } else if let Some(aid) = req.asset_id {
        let att = proj.assets.iter().find(|a| a.id == aid).ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                "Subtitle asset not found".to_string(),
            )
        })?;
        let p = st
            .store
            .assets_dir(&id)
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
            .join(&att.stored_name);
        fs::read_to_string(&p).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    } else {
        return Err((
            StatusCode::BAD_REQUEST,
            "Provide srt_text or asset_id".to_string(),
        ));
    };
    let segs = crate::p0_ops::parse_srt_to_transcript(&raw);
    if segs.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "No valid SRT/VTT cue blocks found".to_string(),
        ));
    }
    proj.p0.transcript = segs;
    proj.updated_at = chrono::Utc::now().to_rfc3339();
    st.store
        .save(&proj)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!(proj)))
}

async fn api_p0_translate_bilingual(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<TranslateBilingualReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = st.cfg.read().await.clone();
    let job = st
        .jobs
        .clone()
        .start_bilingual_translate(cfg, st.store.clone(), id, req.target_lang)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(serde_json::json!({ "job": job })))
}

async fn api_p0_update_state(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateP0StateReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = st.cfg.read().await.clone();
    let plock = st.jobs.lock_for_project(&id).await;
    let _guard = plock.lock().await;

    let mut proj = st
        .store
        .load(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    proj.p0 = req.p0;
    proj.updated_at = chrono::Utc::now().to_rfc3339();
    st.store
        .save(&proj)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if !req.compile {
        return Ok(Json(serde_json::json!({ "project": proj })));
    }

    let base_ver = req.base_version.unwrap_or(proj.active_version);
    let label = req
        .label
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "P0 单次 NVENC 实时编译".to_string());

    let _ = st.events.send(StudioEvent {
        kind: "live_render_status".to_string(),
        payload: serde_json::json!({
            "project_id": id,
            "phase": "compiling",
            "detail": format!("正在单次 NVENC 编译：{label}…"),
        }),
    });

    let ver = crate::p0_ops::compile_p0_production(&cfg, &st.store, &id, base_ver, label)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;

    let updated = st
        .store
        .load(&id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let _ = st.events.send(StudioEvent {
        kind: "live_render_status".to_string(),
        payload: serde_json::json!({
            "project_id": id,
            "phase": "done",
            "detail": format!("✓ v{} 实时编译完成 ({}ms)", ver.version, ver.elapsed_ms),
        }),
    });
    let _ = st.events.send(StudioEvent {
        kind: "version_created".to_string(),
        payload: serde_json::json!({
            "project_id": id,
            "version": ver,
        }),
    });
    Ok(Json(serde_json::json!({
        "project": updated,
        "version": ver,
    })))
}

async fn api_list_jobs(State(st): State<AppState>) -> Json<serde_json::Value> {
    let jobs = st.jobs.list().await;
    Json(serde_json::json!({ "jobs": jobs }))
}

async fn api_clear_jobs(State(st): State<AppState>) -> StatusCode {
    st.jobs.clear_finished().await;
    StatusCode::NO_CONTENT
}

async fn api_events(
    State(st): State<AppState>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>> {
    let rx = st.events.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|msg| match msg {
        Ok(ev) => {
            let data = serde_json::to_string(&ev.payload).unwrap_or_else(|_| "{}".to_string());
            Some(Ok(Event::default().event(ev.kind).data(data)))
        }
        Err(_) => None,
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index_html))
        .route("/styles.css", get(styles_css))
        .route("/app.js", get(app_js))
        .route("/api/health", get(api_health))
        .route("/api/config", get(api_get_config).post(api_update_config))
        .route("/api/local-videos", get(api_local_videos))
        .route("/api/projects", get(api_list_projects))
        .route("/api/projects/import", post(api_import_project))
        .route(
            "/api/projects/upload",
            post(api_upload_project).layer(DefaultBodyLimit::max(2 * 1024 * 1024 * 1024)),
        )
        .route("/api/projects/{id}", get(api_get_project))
        .route("/api/projects/{id}/active", post(api_set_active_version))
        .route("/api/projects/{id}/timeline", post(api_save_timeline_state))
        .route(
            "/api/projects/{id}/context-projects",
            post(api_add_context_project),
        )
        .route(
            "/api/projects/{id}/context-projects/{ctx_id}",
            delete(api_remove_context_project),
        )
        // Code-as-Truth routes
        .route("/api/projects/{id}/recover-code", post(api_recover_code))
        .route("/api/projects/{id}/code", get(api_list_code_files))
        .route(
            "/api/projects/{id}/code/file",
            get(api_read_code_file).put(api_write_code_file),
        )
        .route("/api/projects/{id}/render-code", post(api_render_from_code))
        .route(
            "/api/projects/{id}/versions/{ver}/diff",
            get(api_version_diff),
        )
        // Media & rendering
        .route(
            "/api/projects/{id}/live-preview",
            get(api_live_preview_video),
        )
        .route(
            "/api/projects/{id}/versions/{ver}/video",
            get(api_version_video),
        )
        .route(
            "/api/projects/{id}/versions/{ver}/filmstrip",
            get(api_version_filmstrip),
        )
        .route(
            "/api/projects/{id}/versions/{ver}/waveform",
            get(api_version_waveform),
        )
        .route(
            "/api/projects/{id}/versions/{ver}/storyboard",
            get(api_version_storyboard),
        )
        .route(
            "/api/projects/{id}/versions/{ver}/script",
            get(api_version_script),
        )
        .route("/api/projects/{id}/capture-frame", post(api_capture_frame))
        .route(
            "/api/projects/{id}/assets",
            post(api_upload_asset).layer(DefaultBodyLimit::max(1024 * 1024 * 1024)),
        )
        .route(
            "/api/projects/{id}/assets/{asset_id}",
            get(api_get_asset).delete(api_delete_asset),
        )
        .route("/api/projects/{id}/direct", post(api_direct_edit))
        // P0 NLE routes (transcript, silence cut, bilingual ASS, audio ducking/loudnorm, zoom/speed ramp)
        .route(
            "/api/projects/{id}/p0/detect-silence",
            post(api_p0_detect_silence),
        )
        .route("/api/projects/{id}/p0/transcribe", post(api_p0_transcribe))
        .route("/api/projects/{id}/p0/import-srt", post(api_p0_import_srt))
        .route(
            "/api/projects/{id}/p0/translate-bilingual",
            post(api_p0_translate_bilingual),
        )
        .route("/api/projects/{id}/p0/state", post(api_p0_update_state))
        .route("/api/jobs", get(api_list_jobs))
        .route("/api/jobs/clear", post(api_clear_jobs))
        .route("/api/events", get(api_events))
        .with_state(state)
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "video_studio=info".into()),
        )
        .init();

    let args: Vec<String> = std::env::args().collect();
    let headless = args.iter().any(|a| a == "--headless");
    let bind_override = args
        .windows(2)
        .find(|w| w[0] == "--bind")
        .map(|w| w[1].clone());
    let import_on_start = args
        .windows(2)
        .find(|w| w[0] == "--import")
        .map(|w| w[1].clone());

    let mut cfg = AppConfig::load_or_init()?;
    if let Some(b) = bind_override {
        cfg.bind_addr = b;
    }

    let bind_addr: SocketAddr = cfg.bind_addr.parse()?;
    let open_url = if bind_addr.ip().is_unspecified() {
        format!("http://127.0.0.1:{}/", bind_addr.port())
    } else {
        format!("http://{bind_addr}/")
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let store = Arc::new(ProjectStore::new(&cfg.workspace_dir)?);
    let (events_tx, _) = broadcast::channel::<StudioEvent>(256);
    let jobs = Arc::new(JobManager::new(events_tx.clone()));
    let nvenc_available = rt.block_on(detect_nvenc(&cfg.ffmpeg_bin));

    // Smart single-instance attach: if a headless/background Video Studio already owns bind_addr,
    // open the native window directly against it instead of failing with AddrInUse!
    let listener = match rt.block_on(tokio::net::TcpListener::bind(bind_addr)) {
        Ok(l) => Some(l),
        Err(err) if !headless && err.kind() == std::io::ErrorKind::AddrInUse => {
            tracing::info!(
                "Video Studio daemon already running at {open_url}; attaching native window"
            );
            None
        }
        Err(err) => return Err(err.into()),
    };

    if let Some(path_str) = import_on_start {
        let p = PathBuf::from(&path_str);
        if p.is_file()
            && listener.is_some()
            && let Ok(proj) = rt.block_on(store.import_video(&cfg, None, &p, false))
        {
            let _ = rt.block_on(jobs.clone().start_recover_code(
                cfg.clone(),
                store.clone(),
                proj.id,
                RecoverCodeRequest {
                    reasoning_effort: None,
                    hint: String::new(),
                },
            ));
        }
    }

    let state = AppState {
        cfg: Arc::new(RwLock::new(cfg)),
        store,
        jobs,
        events: events_tx,
        nvenc_available,
    };

    if headless {
        let l = listener.expect("headless mode requires listener");
        let _watcher = rt.block_on(async {
            watcher::spawn_realtime_watcher(
                state.cfg.clone(),
                state.store.clone(),
                state.jobs.clone(),
                state.events.clone(),
            )
        });
        let router = build_router(state);
        tracing::info!(
            "Video Studio listening on http://{bind_addr}/ (NVENC={nvenc_available}, headless=true)"
        );
        rt.block_on(async move {
            let _keep_watcher = _watcher;
            axum::serve(l, router).await?;
            Ok::<(), anyhow::Error>(())
        })?;
    } else {
        if let Some(l) = listener {
            let w_cfg = state.cfg.clone();
            let w_store = state.store.clone();
            let w_jobs = state.jobs.clone();
            let w_events = state.events.clone();
            let router = build_router(state);
            tracing::info!(
                "Video Studio listening on http://{bind_addr}/ (NVENC={nvenc_available}, native window)"
            );
            std::thread::spawn(move || {
                let _ = rt.block_on(async move {
                    let _watcher =
                        watcher::spawn_realtime_watcher(w_cfg, w_store, w_jobs, w_events);
                    axum::serve(l, router).await
                });
            });
        }
        window::open_native_window(&open_url)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_byte_range;

    #[test]
    fn byte_range_parser_handles_open_and_closed_ranges() {
        assert_eq!(parse_byte_range("bytes=0-1023", 10_000), Some((0, 1023)));
        assert_eq!(parse_byte_range("bytes=500-", 1000), Some((500, 999)));
        assert_eq!(parse_byte_range("bytes=-200", 1000), Some((800, 999)));
        assert_eq!(parse_byte_range("bytes=1000-", 1000), None);
    }
}
