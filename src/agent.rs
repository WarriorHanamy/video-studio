use crate::config::AppConfig;
use crate::media::detect_nvenc;
use crate::project::{AttachmentRecord, ClipProject, EditAnchor, ProjectStore, VersionRecord};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Instant;
use tokio::process::Command;
use tokio::sync::{RwLock, broadcast};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobStep {
    pub ts: String,
    pub light: String, // blue | amber | green | red
    pub label: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRecord {
    pub id: String,
    pub project_id: String,
    pub base_version: u32,
    pub target_version: u32,
    pub backend: String,
    pub model: String,
    pub prompt: String,
    pub anchor_summary: String,
    pub status: String, // running | done | error
    pub light: String,  // blue | amber | green | red
    pub current_step: String,
    pub steps: Vec<JobStep>,
    pub reply: String,
    pub error: String,
    pub created_at: String,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct StudioEvent {
    pub kind: String,
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AgentEditRequest {
    pub project_id: String,
    pub base_version: u32,
    pub prompt: String,
    pub anchor: EditAnchor,
    #[serde(default)]
    pub backend: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

pub struct JobManager {
    jobs: Arc<RwLock<Vec<JobRecord>>>,
    seq: Arc<RwLock<u64>>,
    events: broadcast::Sender<StudioEvent>,
}

impl JobManager {
    pub fn new(events: broadcast::Sender<StudioEvent>) -> Self {
        Self {
            jobs: Arc::new(RwLock::new(Vec::new())),
            seq: Arc::new(RwLock::new(1)),
            events,
        }
    }

    pub async fn list(&self) -> Vec<JobRecord> {
        self.jobs.read().await.clone()
    }

    pub async fn clear_finished(&self) {
        let mut jobs = self.jobs.write().await;
        jobs.retain(|j| j.status == "running");
        let _ = self.events.send(StudioEvent {
            kind: "jobs_changed".to_string(),
            payload: serde_json::json!({}),
        });
    }

    async fn push_step(&self, job_id: &str, light: &str, label: &str, detail: &str) {
        let mut jobs = self.jobs.write().await;
        if let Some(j) = jobs.iter_mut().find(|x| x.id == job_id) {
            j.light = light.to_string();
            j.current_step = label.to_string();
            j.steps.push(JobStep {
                ts: Utc::now().format("%H:%M:%S").to_string(),
                light: light.to_string(),
                label: label.to_string(),
                detail: detail.to_string(),
            });
            let snap = j.clone();
            drop(jobs);
            let _ = self.events.send(StudioEvent {
                kind: "job_update".to_string(),
                payload: serde_json::to_value(snap).unwrap_or_default(),
            });
        }
    }

    pub async fn start_agent_edit(
        self: Arc<Self>,
        cfg: AppConfig,
        store: Arc<ProjectStore>,
        req: AgentEditRequest,
    ) -> Result<JobRecord> {
        let proj = store.load(&req.project_id)?;
        let base = proj
            .versions
            .iter()
            .find(|v| v.version == req.base_version)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Base version v{} not found", req.base_version))?;

        let target_version = store.next_version_num(&proj);
        let backend = req
            .backend
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| cfg.agent_backend.clone());
        let model = req
            .model
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| cfg.t3_model.clone());

        let id = {
            let mut s = self.seq.write().await;
            let cur = *s;
            *s += 1;
            format!("EDIT-{cur}")
        };

        let box_str = req
            .anchor
            .norm_box
            .as_ref()
            .map(|b| {
                let px = b.to_pixels(base.metadata.width, base.metadata.height);
                format!(" · 框选 {}×{}@({},{})", px.w, px.h, px.x, px.y)
            })
            .unwrap_or_default();
        let att_str = if req.anchor.attachment_ids.is_empty() {
            String::new()
        } else {
            format!(" · {} 附件", req.anchor.attachment_ids.len())
        };
        let anchor_summary = format!(
            "v{} → v{} · {:.2}s–{:.2}s ({}){}{}",
            req.base_version,
            target_version,
            req.anchor.start_sec,
            req.anchor.end_sec,
            req.anchor.scope,
            box_str,
            att_str
        );

        let now = Utc::now().to_rfc3339();
        let rec = JobRecord {
            id: id.clone(),
            project_id: req.project_id.clone(),
            base_version: req.base_version,
            target_version,
            backend: backend.clone(),
            model: model.clone(),
            prompt: req.prompt.clone(),
            anchor_summary,
            status: "running".to_string(),
            light: "blue".to_string(),
            current_step: "准备锚点上下文与输出目录".to_string(),
            steps: vec![JobStep {
                ts: Utc::now().format("%H:%M:%S").to_string(),
                light: "blue".to_string(),
                label: "已受理多模态编辑任务".to_string(),
                detail: format!("{backend} ({model})"),
            }],
            reply: String::new(),
            error: String::new(),
            created_at: now,
            elapsed_ms: 0,
        };

        {
            let mut jobs = self.jobs.write().await;
            jobs.insert(0, rec.clone());
        }
        let _ = self.events.send(StudioEvent {
            kind: "job_update".to_string(),
            payload: serde_json::to_value(&rec).unwrap_or_default(),
        });

        let this = self.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            let res = this
                .execute_edit_job(
                    &id,
                    &cfg,
                    &store,
                    &proj,
                    &base,
                    target_version,
                    &backend,
                    &model,
                    &req,
                )
                .await;

            let elapsed = started.elapsed().as_millis() as u64;
            match res {
                Ok((reply, ver_rec)) => {
                    {
                        let mut jobs = this.jobs.write().await;
                        if let Some(j) = jobs.iter_mut().find(|x| x.id == id) {
                            j.status = "done".to_string();
                            j.light = "green".to_string();
                            j.current_step = format!("v{} 已验尸并上线", ver_rec.version);
                            j.reply = reply;
                            j.elapsed_ms = elapsed;
                            j.steps.push(JobStep {
                                ts: Utc::now().format("%H:%M:%S").to_string(),
                                light: "green".to_string(),
                                label: "验尸通过 · 新版本已热加载".to_string(),
                                detail: format!(
                                    "{:.2}s · {}×{} · {:.2} MB",
                                    ver_rec.metadata.duration_sec,
                                    ver_rec.metadata.width,
                                    ver_rec.metadata.height,
                                    ver_rec.metadata.size_bytes as f64 / 1_048_576.0
                                ),
                            });
                            let snap = j.clone();
                            drop(jobs);
                            let _ = this.events.send(StudioEvent {
                                kind: "job_update".to_string(),
                                payload: serde_json::to_value(snap).unwrap_or_default(),
                            });
                        }
                    }
                    let _ = this.events.send(StudioEvent {
                        kind: "version_created".to_string(),
                        payload: serde_json::json!({
                            "project_id": req.project_id,
                            "version": ver_rec,
                        }),
                    });
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    let mut jobs = this.jobs.write().await;
                    if let Some(j) = jobs.iter_mut().find(|x| x.id == id) {
                        j.status = "error".to_string();
                        j.light = "red".to_string();
                        j.current_step = "执行失败".to_string();
                        j.error = msg.clone();
                        j.elapsed_ms = elapsed;
                        j.steps.push(JobStep {
                            ts: Utc::now().format("%H:%M:%S").to_string(),
                            light: "red".to_string(),
                            label: "任务失败".to_string(),
                            detail: msg,
                        });
                        let snap = j.clone();
                        drop(jobs);
                        let _ = this.events.send(StudioEvent {
                            kind: "job_update".to_string(),
                            payload: serde_json::to_value(snap).unwrap_or_default(),
                        });
                    }
                }
            }
        });

        Ok(rec)
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_edit_job(
        &self,
        job_id: &str,
        cfg: &AppConfig,
        store: &ProjectStore,
        proj: &ClipProject,
        base: &VersionRecord,
        target_version: u32,
        backend: &str,
        model: &str,
        req: &AgentEditRequest,
    ) -> Result<(String, VersionRecord)> {
        let started = Instant::now();
        let input_mp4 = store.version_video_path(&proj.id, base.version)?;
        let out_dir = store.version_dir(&proj.id, target_version)?;
        fs::create_dir_all(&out_dir)?;
        let out_mp4 = out_dir.join("render.mp4");
        let out_script = out_dir.join("cut.sh");
        let out_storyboard = out_dir.join("storyboard.png");

        let has_nvenc = cfg.prefer_nvenc && detect_nvenc(&cfg.ffmpeg_bin).await;
        let att_dir = store.attachments_dir(&proj.id)?;
        let selected_atts: Vec<(&AttachmentRecord, String)> = req
            .anchor
            .attachment_ids
            .iter()
            .filter_map(|aid| proj.attachments.iter().find(|a| &a.id == aid))
            .map(|a| {
                let p = att_dir.join(&a.stored_name).to_string_lossy().to_string();
                (a, p)
            })
            .collect();

        let surgical_prompt = build_surgical_prompt(
            cfg,
            &input_mp4,
            base,
            &out_mp4,
            &out_script,
            &out_storyboard,
            has_nvenc,
            &req.anchor,
            &selected_atts,
            &req.prompt,
        );

        self.push_step(
            job_id,
            "amber",
            &format!("已派发至 {backend} ({model}) 执行 FFmpeg 手术刀编辑"),
            &format!(
                "范围 {:.2}s–{:.2}s ({}) · NVENC={has_nvenc}",
                req.anchor.start_sec, req.anchor.end_sec, req.anchor.scope
            ),
        )
        .await;

        let reply = match backend {
            "t3" => {
                self.dispatch_via_t3(
                    cfg,
                    store,
                    proj,
                    model,
                    &out_dir,
                    &surgical_prompt,
                    &req.prompt,
                )
                .await?
            }
            "codex" => dispatch_via_codex(cfg, model, &out_dir, &surgical_prompt).await?,
            "agy" => dispatch_via_agy(cfg, model, &out_dir, &surgical_prompt).await?,
            other => bail!("Unsupported agent backend: {other}"),
        };

        self.push_step(
            job_id,
            "blue",
            "正在独立 ffprobe 验尸并生成新时间轴胶片条",
            &out_mp4.to_string_lossy(),
        )
        .await;

        let short_label = if req.prompt.chars().count() > 26 {
            let s: String = req.prompt.chars().take(26).collect();
            format!("v{target_version} · {s}…")
        } else {
            format!("v{target_version} · {}", req.prompt)
        };

        let ver = store
            .finalize_new_version(
                cfg,
                &proj.id,
                target_version,
                base.version,
                &format!("{backend}:{model}"),
                short_label,
                req.prompt.clone(),
                Some(req.anchor.clone()),
                started.elapsed().as_millis() as u64,
            )
            .await?;

        Ok((reply, ver))
    }

    #[allow(clippy::too_many_arguments)]
    async fn dispatch_via_t3(
        &self,
        cfg: &AppConfig,
        store: &ProjectStore,
        proj: &ClipProject,
        model: &str,
        _out_dir: &Path,
        surgical_prompt: &str,
        raw_user_prompt: &str,
    ) -> Result<String> {
        let project_root = store.project_dir(&proj.id)?;
        // Ensure project is registered in T3 Code (idempotent)
        let _ = Command::new(&cfg.t3_bin)
            .args(["project", "add", "--title", &format!("VS: {}", proj.title)])
            .arg(&project_root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;

        let out = if proj.t3_thread_id.trim().is_empty() {
            let short_title: String = raw_user_prompt.chars().take(36).collect();
            Command::new(&cfg.t3_bin)
                .args([
                    "thread",
                    "start",
                    "--title",
                    &format!("Video Studio: {short_title}"),
                    "--provider",
                    &cfg.t3_provider,
                    "--model",
                    model,
                    "--wait",
                    "--json",
                ])
                .arg(&project_root)
                .arg(surgical_prompt)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .await
                .with_context(|| format!("Failed to invoke t3 CLI ({})", cfg.t3_bin))?
        } else {
            Command::new(&cfg.t3_bin)
                .args([
                    "thread",
                    "send",
                    "--wait",
                    "--json",
                    &proj.t3_thread_id,
                    surgical_prompt,
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .await
                .with_context(|| format!("Failed to invoke t3 thread send ({})", cfg.t3_bin))?
        };

        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stdout = String::from_utf8_lossy(&out.stdout);
            bail!(
                "t3 thread execution failed (code {:?}): {} {}",
                out.status.code(),
                stderr.trim(),
                stdout.trim()
            );
        }

        let val: serde_json::Value =
            serde_json::from_slice(&out.stdout).unwrap_or_else(|_| serde_json::json!({}));
        if let Some(tid) = val.get("threadId").and_then(|v| v.as_str())
            && !tid.is_empty()
            && proj.t3_thread_id.is_empty()
            && let Ok(mut p) = store.load(&proj.id)
        {
            p.t3_thread_id = tid.to_string();
            let _ = store.save(&p);
        }
        let reply = val
            .get("reply")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| String::from_utf8_lossy(&out.stdout).to_string());
        Ok(reply)
    }
}

async fn dispatch_via_codex(
    cfg: &AppConfig,
    model: &str,
    work_dir: &Path,
    prompt: &str,
) -> Result<String> {
    let mut cmd = Command::new(&cfg.codex_bin);
    cmd.arg("exec").arg("--full-auto").arg("-C").arg(work_dir);
    if !model.trim().is_empty() {
        cmd.arg("-m").arg(model);
    }
    cmd.arg(prompt);
    let out = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .with_context(|| format!("Failed to invoke codex CLI ({})", cfg.codex_bin))?;
    if !out.status.success() {
        bail!(
            "codex exec failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

async fn dispatch_via_agy(
    cfg: &AppConfig,
    model: &str,
    work_dir: &Path,
    prompt: &str,
) -> Result<String> {
    let mut cmd = Command::new(&cfg.agy_bin);
    cmd.current_dir(work_dir)
        .args(["--mode", "accept-edits", "-p", prompt]);
    if !model.trim().is_empty() {
        cmd.args(["--model", model]);
    }
    let out = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .with_context(|| format!("Failed to invoke agy CLI ({})", cfg.agy_bin))?;
    if !out.status.success() {
        bail!(
            "agy failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

#[allow(clippy::too_many_arguments)]
fn build_surgical_prompt(
    cfg: &AppConfig,
    input_mp4: &Path,
    base: &VersionRecord,
    out_mp4: &Path,
    out_script: &Path,
    out_storyboard: &Path,
    has_nvenc: bool,
    anchor: &EditAnchor,
    attachments: &[(&AttachmentRecord, String)],
    user_prompt: &str,
) -> String {
    let m = &base.metadata;
    let scope_desc = match anchor.scope.as_str() {
        "extract_selected" => {
            "仅提取并处理选定区间 [start_sec, end_sec] 作为成片输出（不要保留区间外画面）。"
        }
        "full_video" => "对整条视频应用修改，并参考选定区间作为重点强调时间段。",
        _ => {
            "手术刀式局部编辑（splice_selected）：仅在 [start_sec, end_sec] 选定区间内施加修改，区间前 [0, start_sec] 与区间后 [end_sec, end] 必须无损/无缝拼回完整视频！"
        }
    };

    let box_section = if let Some(nb) = &anchor.norm_box {
        let b = nb.normalized();
        let px = b.to_pixels(m.width, m.height);
        format!(
            "- **画面空间框选区域 (NormBox)**: 归一化 `({:.4}, {:.4}) -> ({:.4}, {:.4})`；对应像素矩形 `x={}, y={}, w={}, h={}`（画幅 {}×{}）\n",
            b.x0, b.y0, b.x1, b.y1, px.x, px.y, px.w, px.h, m.width, m.height
        )
    } else {
        "- **画面空间框选区域**: 未框选（作用于整幅画面）\n".to_string()
    };

    let markers_section = if anchor.markers.is_empty() {
        String::new()
    } else {
        let mut s = String::from("- **用户时间轴标记点 (Cue Markers)**:\n");
        for mk in &anchor.markers {
            s.push_str(&format!("  - `{:.3}s`: {}\n", mk.time_sec, mk.label));
        }
        s
    };

    let att_section = if attachments.is_empty() {
        String::new()
    } else {
        let mut s = String::from("- **用户附带多模态素材 (可直接作为 ffmpeg 输入或视觉参考)**:\n");
        for (a, p) in attachments {
            s.push_str(&format!(
                "  - `[{}]` `{}` (路径: `{}`{}) \n",
                a.kind,
                a.filename,
                p,
                if a.note.is_empty() {
                    String::new()
                } else {
                    format!(", 备注: {}", a.note)
                }
            ));
        }
        s
    };

    let encoder_hint = if has_nvenc {
        "优先使用 `h264_nvenc`（硬件加速）+ `-pix_fmt yuv420p -movflags +faststart`，失败时明确回退 `libx264`"
    } else {
        "使用 `libx264 -preset fast -crf 20 -pix_fmt yuv420p -movflags +faststart`"
    };

    let font_line = if cfg.font_path.is_empty() {
        "使用系统可用中文字体".to_string()
    } else {
        format!("中文字体强制使用 `{}`", cfg.font_path)
    };

    format!(
        "你现在是 Video Studio 的精确 FFmpeg 视频剪辑手术刀引擎。\n\n\
        ## 输入与锚点上下文\n\
        - **输入源视频 (只读，严禁覆写)**: `{}`\n\
        - **源视频元数据**: `{width}×{height}`, `{fps:.2} fps`, 时长 `{dur:.3}s`, 编码 `{codec}/{pix_fmt}`, 音轨 `{audio}`\n\
        - **时间选段**: `{start:.3}s` → `{end:.3}s`（当前播放头 `{play:.3}s`）\n\
        - **作用范围**: {scope_desc}\n\
        {box_section}{markers_section}{att_section}\n\
        ## 用户编辑需求\n\
        {user_prompt}\n\n\
        ## 强制交付契约 (Fail-Closed)\n\
        1. 将完整可执行、可复现的剪辑命令写入 `{script}` 并 `chmod +x`。\n\
        2. 执行脚本生成交付成片到 `{out_mp4}`（{encoder_hint}；{font_line}；若遮盖原片 HUD 标题，底条不透明度 ≥ 0.92）。\n\
        3. 可选生成 3×2 审片拼图到 `{storyboard}`，并用 `ffprobe` 验证 `{out_mp4}` 可读且含完整视频流。\n\
        4. 完成后用简洁中文汇报修改摘要与成片参数。",
        input_mp4.display(),
        width = m.width,
        height = m.height,
        fps = m.fps,
        dur = m.duration_sec,
        codec = m.codec,
        pix_fmt = m.pix_fmt,
        audio = if m.has_audio {
            m.audio_codec.as_str()
        } else {
            "无"
        },
        start = anchor.start_sec,
        end = anchor.end_sec,
        play = anchor.playhead_sec,
        script = out_script.display(),
        out_mp4 = out_mp4.display(),
        storyboard = out_storyboard.display(),
    )
}
