use crate::config::AppConfig;
use crate::media::detect_nvenc;
use crate::project::{
    AssetRecord, ContextProject, DirectorMessage, EditAnchor, ProductionProject, ProjectStore,
    VersionRecord,
};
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
    pub reasoning_effort: String,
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
pub struct DirectorEditRequest {
    pub base_version: u32,
    pub prompt: String,
    pub anchor: EditAnchor,
    /// Must be "high" or "xhigh" (defaults to config's reasoning_effort, always >= high)
    #[serde(default)]
    pub reasoning_effort: Option<String>,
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

    pub async fn start_director_edit(
        self: Arc<Self>,
        cfg: AppConfig,
        store: Arc<ProjectStore>,
        project_id: String,
        req: DirectorEditRequest,
    ) -> Result<JobRecord> {
        let proj = store.load(&project_id)?;
        let base = proj
            .versions
            .iter()
            .find(|v| v.version == req.base_version)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Base version v{} not found", req.base_version))?;

        let effort_raw = req
            .reasoning_effort
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&cfg.reasoning_effort);
        let effort = AppConfig::validate_effort(effort_raw)?;

        let target_version = store.next_version_num(&proj);
        let backend = cfg.agent_backend.clone();
        let model = cfg.model.clone();

        let id = {
            let mut s = self.seq.write().await;
            let cur = *s;
            *s += 1;
            format!("CUT-{cur}")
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
        let ctx_str = if proj.context_projects.is_empty() {
            String::new()
        } else {
            format!(" · {} 关联工程", proj.context_projects.len())
        };
        let asset_str = if proj.assets.is_empty() {
            String::new()
        } else {
            format!(" · {} 素材", proj.assets.len())
        };
        let anchor_summary = format!(
            "v{} → v{} · {:.2}s–{:.2}s ({}){}{}{}",
            req.base_version,
            target_version,
            req.anchor.start_sec,
            req.anchor.end_sec,
            req.anchor.scope,
            box_str,
            asset_str,
            ctx_str
        );

        // Persist user's director prompt + timeline state immediately inside production.json
        let _ = store.save_timeline_state(
            &project_id,
            req.anchor.markers.clone(),
            Some(req.anchor.clone()),
        );
        let _ = store.append_message(
            &project_id,
            DirectorMessage {
                id: format!("msg_{}", &uuid::Uuid::new_v4().to_string()[..8]),
                role: "user".to_string(),
                text: req.prompt.clone(),
                anchor_summary: anchor_summary.clone(),
                version: Some(req.base_version),
                reasoning_effort: effort.clone(),
                elapsed_ms: 0,
                created_at: Utc::now().to_rfc3339(),
            },
        );

        let now = Utc::now().to_rfc3339();
        let rec = JobRecord {
            id: id.clone(),
            project_id: project_id.clone(),
            base_version: req.base_version,
            target_version,
            backend: backend.clone(),
            model: model.clone(),
            reasoning_effort: effort.clone(),
            prompt: req.prompt.clone(),
            anchor_summary: anchor_summary.clone(),
            status: "running".to_string(),
            light: "blue".to_string(),
            current_step: format!("准备持久工程上下文 ({model} · {effort})"),
            steps: vec![JobStep {
                ts: Utc::now().format("%H:%M:%S").to_string(),
                light: "blue".to_string(),
                label: "已进入剪辑队列".to_string(),
                detail: format!("{backend} / {model} (reasoningEffort={effort})"),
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
                .execute_director_job(
                    &id,
                    &cfg,
                    &store,
                    &project_id,
                    &base,
                    target_version,
                    &backend,
                    &model,
                    &effort,
                    &req,
                )
                .await;

            let elapsed = started.elapsed().as_millis() as u64;
            match res {
                Ok((reply, ver_rec)) => {
                    let _ = store.append_message(
                        &project_id,
                        DirectorMessage {
                            id: format!("msg_{}", &uuid::Uuid::new_v4().to_string()[..8]),
                            role: "director".to_string(),
                            text: reply.clone(),
                            anchor_summary: format!("v{} · {}", ver_rec.version, ver_rec.label),
                            version: Some(ver_rec.version),
                            reasoning_effort: effort.clone(),
                            elapsed_ms: elapsed,
                            created_at: Utc::now().to_rfc3339(),
                        },
                    );
                    {
                        let mut jobs = this.jobs.write().await;
                        if let Some(j) = jobs.iter_mut().find(|x| x.id == id) {
                            j.status = "done".to_string();
                            j.light = "green".to_string();
                            j.current_step = format!("v{} 渲染并验尸通过", ver_rec.version);
                            j.reply = reply;
                            j.elapsed_ms = elapsed;
                            j.steps.push(JobStep {
                                ts: Utc::now().format("%H:%M:%S").to_string(),
                                light: "green".to_string(),
                                label: "ffprobe 验尸通过 · 新版本已落盘".to_string(),
                                detail: format!(
                                    "{:.2}s · {}×{} · {:.2} MB · faststart={}",
                                    ver_rec.metadata.duration_sec,
                                    ver_rec.metadata.width,
                                    ver_rec.metadata.height,
                                    ver_rec.metadata.size_bytes as f64 / 1_048_576.0,
                                    ver_rec.metadata.faststart_ok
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
                            "project_id": project_id,
                            "version": ver_rec,
                        }),
                    });
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    let _ = store.append_message(
                        &project_id,
                        DirectorMessage {
                            id: format!("msg_{}", &uuid::Uuid::new_v4().to_string()[..8]),
                            role: "error".to_string(),
                            text: msg.clone(),
                            anchor_summary: anchor_summary.clone(),
                            version: None,
                            reasoning_effort: effort.clone(),
                            elapsed_ms: elapsed,
                            created_at: Utc::now().to_rfc3339(),
                        },
                    );
                    let mut jobs = this.jobs.write().await;
                    if let Some(j) = jobs.iter_mut().find(|x| x.id == id) {
                        j.status = "error".to_string();
                        j.light = "red".to_string();
                        j.current_step = "渲染失败".to_string();
                        j.error = msg.clone();
                        j.elapsed_ms = elapsed;
                        j.steps.push(JobStep {
                            ts: Utc::now().format("%H:%M:%S").to_string(),
                            light: "red".to_string(),
                            label: "剪辑失败".to_string(),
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
    async fn execute_director_job(
        &self,
        job_id: &str,
        cfg: &AppConfig,
        store: &ProjectStore,
        project_id: &str,
        base: &VersionRecord,
        target_version: u32,
        backend: &str,
        model: &str,
        effort: &str,
        req: &DirectorEditRequest,
    ) -> Result<(String, VersionRecord)> {
        let started = Instant::now();
        let proj = store.load(project_id)?;
        let input_mp4 = store.version_video_path(&proj.id, base.version)?;
        let out_dir = store.version_dir(&proj.id, target_version)?;
        fs::create_dir_all(&out_dir)?;
        let out_mp4 = out_dir.join("render.mp4");
        let out_script = out_dir.join("cut.sh");
        let out_storyboard = out_dir.join("storyboard.png");

        let has_nvenc = cfg.prefer_nvenc && detect_nvenc(&cfg.ffmpeg_bin).await;
        let assets_dir = store.assets_dir(&proj.id)?;
        let all_assets: Vec<(&AssetRecord, String, bool)> = proj
            .assets
            .iter()
            .map(|a| {
                let p = assets_dir
                    .join(&a.stored_name)
                    .to_string_lossy()
                    .to_string();
                let pinned = req.anchor.pinned_asset_ids.contains(&a.id);
                (a, p, pinned)
            })
            .collect();

        let all_contexts: Vec<(&ContextProject, bool)> = proj
            .context_projects
            .iter()
            .map(|c| {
                let pinned = req.anchor.pinned_context_ids.contains(&c.id);
                (c, pinned)
            })
            .collect();

        let surgical_prompt = build_director_prompt(
            cfg,
            &proj,
            &input_mp4,
            base,
            &out_mp4,
            &out_script,
            &out_storyboard,
            has_nvenc,
            &req.anchor,
            &all_assets,
            &all_contexts,
            &req.prompt,
        );

        self.push_step(
            job_id,
            "amber",
            &format!("已派发至 {backend} ({model} · reasoningEffort={effort})"),
            &format!(
                "{:.2}s–{:.2}s ({}) · {} 素材 · {} 关联工程",
                req.anchor.start_sec,
                req.anchor.end_sec,
                req.anchor.scope,
                all_assets.len(),
                all_contexts.len()
            ),
        )
        .await;

        let reply = match backend {
            "t3" => {
                self.dispatch_via_t3(
                    cfg,
                    store,
                    &proj,
                    model,
                    effort,
                    &surgical_prompt,
                    &req.prompt,
                )
                .await?
            }
            "codex" => {
                dispatch_via_codex(cfg, &proj, model, effort, &out_dir, &surgical_prompt).await?
            }
            other => bail!("Unsupported agent backend: {other} (supported: t3, codex)"),
        };

        self.push_step(
            job_id,
            "blue",
            "正在独立 ffprobe 验尸并刷新多轨时间轴胶片条",
            &out_mp4.to_string_lossy(),
        )
        .await;

        let short_label = if req.prompt.chars().count() > 28 {
            let s: String = req.prompt.chars().take(28).collect();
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
                effort,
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
        proj: &ProductionProject,
        model: &str,
        effort: &str,
        surgical_prompt: &str,
        raw_user_prompt: &str,
    ) -> Result<String> {
        let project_root = store.project_dir(&proj.id)?;

        // Register persistent production in T3 Code and mount ALL linked context projects via --track
        let mut add_cmd = Command::new(&cfg.t3_bin);
        add_cmd.args([
            "project",
            "add",
            "--title",
            &format!("Video: {}", proj.title),
        ]);
        for ctx in &proj.context_projects {
            add_cmd.args(["--track", &ctx.path]);
        }
        add_cmd
            .arg(&project_root)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = add_cmd.status().await;

        let effort_opt = format!("reasoningEffort={effort}");

        let out = if proj.t3_thread_id.trim().is_empty() {
            let short_title: String = raw_user_prompt.chars().take(36).collect();
            Command::new(&cfg.t3_bin)
                .args([
                    "thread",
                    "start",
                    "--title",
                    &format!("{} · {short_title}", proj.title),
                    "--provider",
                    &cfg.t3_provider,
                    "--model",
                    model,
                    "--option",
                    &effort_opt,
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
            // Enforce >= high reasoningEffort on existing persistent thread before sending
            let _ = Command::new(&cfg.t3_bin)
                .args([
                    "thread",
                    "configure",
                    &proj.t3_thread_id,
                    "--provider",
                    &cfg.t3_provider,
                    "--model",
                    model,
                    "--option",
                    &effort_opt,
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;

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
    proj: &ProductionProject,
    model: &str,
    effort: &str,
    work_dir: &Path,
    prompt: &str,
) -> Result<String> {
    let mut cmd = Command::new(&cfg.codex_bin);
    cmd.arg("exec")
        .arg("--full-auto")
        .arg("-C")
        .arg(work_dir)
        .arg("-m")
        .arg(model)
        .arg("-c")
        .arg(format!("model_reasoning_effort=\"{effort}\""));
    for ctx in &proj.context_projects {
        cmd.arg("--add-dir").arg(&ctx.path);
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

#[allow(clippy::too_many_arguments)]
fn build_director_prompt(
    cfg: &AppConfig,
    proj: &ProductionProject,
    input_mp4: &Path,
    base: &VersionRecord,
    out_mp4: &Path,
    out_script: &Path,
    out_storyboard: &Path,
    has_nvenc: bool,
    anchor: &EditAnchor,
    all_assets: &[(&AssetRecord, String, bool)],
    all_contexts: &[(&ContextProject, bool)],
    user_prompt: &str,
) -> String {
    let m = &base.metadata;
    let scope_desc = match anchor.scope.as_str() {
        "extract_selected" => {
            "仅提取并处理选定区间 [start_sec, end_sec] 作为成片输出（裁去区间外画面）。"
        }
        "full_video" => "对整条视频应用修改，并参考选定区间作为重点时间段。",
        _ => {
            "手术刀式局部编辑（splice_selected）：仅在 [start_sec, end_sec] 选定区间内施加修改，区间前 [0, start_sec] 与区间后 [end_sec, end] 必须无缝拼回完整视频，禁止改动未选中区间！"
        }
    };

    let box_section = if let Some(nb) = &anchor.norm_box {
        let b = nb.normalized();
        let px = b.to_pixels(m.width, m.height);
        format!(
            "- **画面空间框选 (NormBox)**: 归一化 `({:.4}, {:.4}) -> ({:.4}, {:.4})`；像素矩形 `x={}, y={}, w={}, h={}`（画幅 {}×{}）\n",
            b.x0, b.y0, b.x1, b.y1, px.x, px.y, px.w, px.h, m.width, m.height
        )
    } else {
        "- **画面空间框选**: 未框选（作用于整幅画面）\n".to_string()
    };

    let markers_section = if anchor.markers.is_empty() {
        String::new()
    } else {
        let mut s = String::from("- **时间轴关键标记 (Cue Markers)**:\n");
        for mk in &anchor.markers {
            s.push_str(&format!("  - `{:.3}s`: {}\n", mk.time_sec, mk.label));
        }
        s
    };

    let assets_section = if all_assets.is_empty() {
        String::new()
    } else {
        let mut s = String::from("## 本工程持久化素材库 (Project Media Bin)\n");
        for (a, path, pinned) in all_assets {
            let tag = if *pinned {
                "★本轮重点引用 "
            } else {
                ""
            };
            s.push_str(&format!(
                "- {tag}`@{}` [`{}`] 路径: `{}`{}\n",
                a.filename,
                a.kind,
                path,
                if a.note.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", a.note)
                }
            ));
        }
        s.push('\n');
        s
    };

    let contexts_section = if all_contexts.is_empty() {
        String::new()
    } else {
        let mut s = String::from(
            "## 关联参考工程目录 (Linked Context Projects — 可直接读取代码、实验指标、图表与文档作为视频补充材料)\n",
        );
        for (c, pinned) in all_contexts {
            let tag = if *pinned {
                "★本轮重点引用 "
            } else {
                ""
            };
            s.push_str(&format!(
                "- {tag}`@{}` 路径: `{}`{}\n",
                c.label,
                c.path,
                if c.note.is_empty() {
                    String::new()
                } else {
                    format!(" — {}", c.note)
                }
            ));
        }
        s.push('\n');
        s
    };

    let encoder_hint = if has_nvenc {
        "优先使用 `h264_nvenc` + `-pix_fmt yuv420p -movflags +faststart`，失败时显式回退 `libx264`"
    } else {
        "使用 `libx264 -preset fast -crf 20 -pix_fmt yuv420p -movflags +faststart`"
    };

    let font_line = if cfg.font_path.is_empty() {
        "使用系统可用中文字体".to_string()
    } else {
        format!("中文字体必须指定 `{}`", cfg.font_path)
    };

    format!(
        "你是持续跟进视频工程「{}」的导演级 FFmpeg 精准剪辑引擎。\n\n\
        ## 当前视频版本与精确锚点\n\
        - **输入基线视频 (v{} · 只读，严禁原地修改)**: `{}`\n\
        - **源视频参数**: `{width}×{height}`, `{fps:.2} fps`, 时长 `{dur:.3}s`, 编码 `{codec}/{pix_fmt}`, 音轨 `{audio}`\n\
        - **精确时间选段**: `{start:.3}s` → `{end:.3}s`（播放头 `{play:.3}s`）\n\
        - **选段作用范围**: {scope_desc}\n\
        {box_section}{markers_section}\n\
        {assets_section}{contexts_section}\
        ## 用户本轮剪辑要求\n\
        {user_prompt}\n\n\
        ## 交付契约 (Fail-Closed)\n\
        1. 将完整可执行剪辑脚本写入 `{script}` 并 `chmod +x`。\n\
        2. 执行脚本渲染新版本到 `{out_mp4}`（{encoder_hint}；{font_line}；若遮盖原片旧 HUD 标题，底条不透明度 ≥ 0.92）。\n\
        3. 可选生成 3×2 接触表到 `{storyboard}`，并用 `ffprobe` 校验 `{out_mp4}` 完整可播。\n\
        4. 用简洁中文汇报本轮剪辑决策、引用的素材/工程资料及成片指标。",
        proj.title,
        base.version,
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
