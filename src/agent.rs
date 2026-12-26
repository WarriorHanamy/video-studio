use crate::config::AppConfig;
use crate::media::{
    SceneAnalysis, analyze_mp4_structure, capture_box_crop_png, capture_frame_png, detect_nvenc,
};
use crate::project::{
    AssetRecord, ContextProject, DirectorMessage, EditAnchor, ProductionProject, ProjectStore,
    VersionRecord,
};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::sync::{Mutex, RwLock, broadcast};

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
    pub kind: String, // "recover_code" | "director_edit"
    pub project_id: String,
    pub base_version: u32,
    pub target_version: Option<u32>,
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
    pub git_commit: String,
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
    /// Must be "high" or "xhigh"
    #[serde(default)]
    pub reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RecoverCodeRequest {
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub hint: String,
}

pub struct JobManager {
    jobs: Arc<RwLock<Vec<JobRecord>>>,
    seq: Arc<RwLock<u64>>,
    project_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    busy_projects: Arc<RwLock<HashSet<String>>>,
    events: broadcast::Sender<StudioEvent>,
}

impl JobManager {
    pub fn new(events: broadcast::Sender<StudioEvent>) -> Self {
        Self {
            jobs: Arc::new(RwLock::new(Vec::new())),
            seq: Arc::new(RwLock::new(1)),
            project_locks: Arc::new(Mutex::new(HashMap::new())),
            busy_projects: Arc::new(RwLock::new(HashSet::new())),
            events,
        }
    }

    pub async fn lock_for_project(&self, project_id: &str) -> Arc<Mutex<()>> {
        let mut map = self.project_locks.lock().await;
        map.entry(project_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    pub async fn is_project_busy(&self, project_id: &str) -> bool {
        self.busy_projects.read().await.contains(project_id)
    }

    async fn mark_busy(&self, project_id: &str, busy: bool) {
        let mut set = self.busy_projects.write().await;
        if busy {
            set.insert(project_id.to_string());
        } else {
            set.remove(project_id);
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

    async fn update_elapsed(&self, job_id: &str, elapsed_ms: u64) {
        let mut jobs = self.jobs.write().await;
        if let Some(j) = jobs.iter_mut().find(|x| x.id == job_id) {
            j.elapsed_ms = elapsed_ms;
        }
    }

    /// Reverse-recovers a raw MP4 into Code-as-Truth (`code/scene.json` + `code/pipeline.py`)
    /// using structural ffmpeg analysis + Astra (>= high) visual & codebase inspection.
    pub async fn start_recover_code(
        self: Arc<Self>,
        cfg: AppConfig,
        store: Arc<ProjectStore>,
        project_id: String,
        req: RecoverCodeRequest,
    ) -> Result<JobRecord> {
        let proj = store.load(&project_id)?;
        let effort_raw = req
            .reasoning_effort
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&cfg.reasoning_effort);
        let effort = AppConfig::validate_effort(effort_raw)?;

        let id = {
            let mut s = self.seq.write().await;
            let cur = *s;
            *s += 1;
            format!("RECOVER-{cur}")
        };

        let prompt_label = if req.hint.trim().is_empty() {
            "从纯 MP4 逆向恢复 Code-as-Truth (scene.json + pipeline.py)".to_string()
        } else {
            format!("从 MP4 逆向恢复 Code-as-Truth：{}", req.hint.trim())
        };

        let rec = JobRecord {
            id: id.clone(),
            kind: "recover_code".to_string(),
            project_id: project_id.clone(),
            base_version: 0,
            target_version: None,
            backend: cfg.agent_backend.clone(),
            model: cfg.model.clone(),
            reasoning_effort: effort.clone(),
            prompt: prompt_label.clone(),
            anchor_summary: format!("MP4 → code/ ({} · {effort})", cfg.model),
            status: "running".to_string(),
            light: "blue".to_string(),
            current_step: "探测 MP4 场景切点、静音区间并提取关键帧".to_string(),
            steps: vec![JobStep {
                ts: Utc::now().format("%H:%M:%S").to_string(),
                light: "blue".to_string(),
                label: "启动 MP4 → Code 逆向恢复".to_string(),
                detail: format!("{} ({effort})", cfg.model),
            }],
            reply: String::new(),
            error: String::new(),
            git_commit: String::new(),
            created_at: Utc::now().to_rfc3339(),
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
            let plock = this.lock_for_project(&project_id).await;
            let _guard = plock.lock().await;
            this.mark_busy(&project_id, true).await;
            let started = Instant::now();
            let res = this
                .execute_recover_code(&id, &cfg, &store, &proj, &effort, &req.hint)
                .await;
            this.mark_busy(&project_id, false).await;
            let elapsed = started.elapsed().as_millis() as u64;
            match res {
                Ok((reply, sha)) => {
                    let _ = store.append_message(
                        &project_id,
                        DirectorMessage {
                            id: format!("msg_{}", &uuid::Uuid::new_v4().to_string()[..8]),
                            role: "system".to_string(),
                            text: reply.clone(),
                            anchor_summary: format!("Code-as-Truth 已恢复 · #{sha}"),
                            version: None,
                            git_commit: sha.clone(),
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
                            j.current_step = format!("已恢复 code/ 并提交 #{sha}");
                            j.reply = reply;
                            j.git_commit = sha.clone();
                            j.elapsed_ms = elapsed;
                            j.steps.push(JobStep {
                                ts: Utc::now().format("%H:%M:%S").to_string(),
                                light: "green".to_string(),
                                label: "Code-as-Truth 恢复并自检通过".to_string(),
                                detail: format!("git #{sha} · code/scene.json + code/pipeline.py"),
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
                        kind: "code_recovered".to_string(),
                        payload: serde_json::json!({
                            "project_id": project_id,
                            "git_commit": sha,
                        }),
                    });
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    let mut jobs = this.jobs.write().await;
                    if let Some(j) = jobs.iter_mut().find(|x| x.id == id) {
                        j.status = "error".to_string();
                        j.light = "red".to_string();
                        j.current_step = "逆向恢复失败".to_string();
                        j.error = msg.clone();
                        j.elapsed_ms = elapsed;
                        j.steps.push(JobStep {
                            ts: Utc::now().format("%H:%M:%S").to_string(),
                            light: "red".to_string(),
                            label: "失败".to_string(),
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

    async fn execute_recover_code(
        self: &Arc<Self>,
        job_id: &str,
        cfg: &AppConfig,
        store: &ProjectStore,
        proj: &ProductionProject,
        effort: &str,
        hint: &str,
    ) -> Result<(String, String)> {
        let source_mp4 = store.source_mp4_path(&proj.id)?;
        let analysis_dir = store.analysis_dir(&proj.id)?;
        let code_dir = store.code_dir(&proj.id)?;
        fs::create_dir_all(&code_dir)?;
        fs::create_dir_all(&analysis_dir)?;

        let analysis = analyze_mp4_structure(
            &cfg.ffmpeg_bin,
            &cfg.ffprobe_bin,
            &source_mp4,
            &analysis_dir,
        )
        .await?;

        let has_nvenc = cfg.prefer_nvenc && detect_nvenc(&cfg.ffmpeg_bin).await;
        self.push_step(
            job_id,
            "amber",
            &format!(
                "已提取 {} 帧关键帧，交由 Astra ({effort}) 逆向建模 Code",
                analysis.keyframes.len()
            ),
            &format!(
                "检测到 {} 个场景切点 · {} 关联工程",
                analysis.scene_cuts_sec.len(),
                proj.context_projects.len()
            ),
        )
        .await;

        let prompt = build_recover_code_prompt(
            cfg,
            proj,
            &source_mp4,
            &store.assets_dir(&proj.id)?,
            &code_dir,
            &analysis_dir,
            &analysis,
            has_nvenc,
            hint,
        );

        let reply = self
            .dispatch_to_agent(
                job_id,
                cfg,
                store,
                proj,
                effort,
                &code_dir,
                &prompt,
                "逆向恢复 Code-as-Truth",
            )
            .await?;

        let pipeline_py = code_dir.join("pipeline.py");
        let scene_json = code_dir.join("scene.json");
        if !pipeline_py.is_file() || !scene_json.is_file() {
            bail!(
                "Code recovery incomplete: expected both {} and {}",
                scene_json.display(),
                pipeline_py.display()
            );
        }

        // Syntax-verify pipeline.py cleanly (fail-fast)
        self.push_step(
            job_id,
            "blue",
            "正在校验 code/pipeline.py 语法与 scene.json 结构并提交 Git",
            &code_dir.to_string_lossy(),
        )
        .await;

        let py_chk = Command::new("python3")
            .args(["-m", "py_compile"])
            .arg(&pipeline_py)
            .output()
            .await?;
        if !py_chk.status.success() {
            bail!(
                "Recovered code/pipeline.py failed syntax check: {}",
                String::from_utf8_lossy(&py_chk.stderr).trim()
            );
        }
        let scene_raw = fs::read_to_string(&scene_json)?;
        let _: serde_json::Value = serde_json::from_str(&scene_raw)
            .context("Recovered code/scene.json is invalid JSON")?;

        let sha = store
            .commit_code_truth(&proj.id, "chore: recover code-as-truth from source MP4")
            .await?;

        let mut updated = store.load(&proj.id)?;
        updated.code_ready = true;
        updated.code_summary = reply.chars().take(600).collect();
        updated.updated_at = Utc::now().to_rfc3339();
        store.save(&updated)?;

        Ok((reply, sha))
    }

    /// Executes a Code-as-Truth surgical edit:
    /// Mutates `code/scene.json` & `code/pipeline.py` (auto-recovering from MP4 first if needed!),
    /// compiles `v(N)/render.mp4` in ONE clean pass from immutable `source.mp4` + `assets/`,
    /// and commits the exact code diff to Git.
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
        let anchor_summary = format!(
            "Code → v{} · {:.2}s–{:.2}s ({}){}",
            target_version, req.anchor.start_sec, req.anchor.end_sec, req.anchor.scope, box_str
        );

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
                git_commit: String::new(),
                reasoning_effort: effort.clone(),
                elapsed_ms: 0,
                created_at: Utc::now().to_rfc3339(),
            },
        );

        let rec = JobRecord {
            id: id.clone(),
            kind: "director_edit".to_string(),
            project_id: project_id.clone(),
            base_version: req.base_version,
            target_version: Some(target_version),
            backend: backend.clone(),
            model: model.clone(),
            reasoning_effort: effort.clone(),
            prompt: req.prompt.clone(),
            anchor_summary: anchor_summary.clone(),
            status: "running".to_string(),
            light: "blue".to_string(),
            current_step: if proj.code_ready {
                format!("准备基于 code/ 增量修改 ({model} · {effort})")
            } else {
                format!("首次从 MP4 恢复 Code 并执行修改 ({model} · {effort})")
            },
            steps: vec![JobStep {
                ts: Utc::now().format("%H:%M:%S").to_string(),
                light: "blue".to_string(),
                label: "已受理 Code-as-Truth 剪辑任务".to_string(),
                detail: format!("{backend} / {model} (reasoningEffort={effort})"),
            }],
            reply: String::new(),
            error: String::new(),
            git_commit: String::new(),
            created_at: Utc::now().to_rfc3339(),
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
            let plock = this.lock_for_project(&project_id).await;
            let _guard = plock.lock().await;
            this.mark_busy(&project_id, true).await;
            let started = Instant::now();
            let res = this
                .execute_director_edit(
                    &id,
                    &cfg,
                    &store,
                    &project_id,
                    &base,
                    target_version,
                    &effort,
                    &req,
                )
                .await;
            this.mark_busy(&project_id, false).await;

            let elapsed = started.elapsed().as_millis() as u64;
            match res {
                Ok((reply, ver_rec)) => {
                    let _ = store.append_message(
                        &project_id,
                        DirectorMessage {
                            id: format!("msg_{}", &uuid::Uuid::new_v4().to_string()[..8]),
                            role: "director".to_string(),
                            text: reply.clone(),
                            anchor_summary: format!(
                                "v{} · #{} · {}",
                                ver_rec.version, ver_rec.git_commit, ver_rec.label
                            ),
                            version: Some(ver_rec.version),
                            git_commit: ver_rec.git_commit.clone(),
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
                            j.current_step = format!(
                                "v{} 已从 Code 单次编译上线 (#{})",
                                ver_rec.version, ver_rec.git_commit
                            );
                            j.reply = reply;
                            j.git_commit = ver_rec.git_commit.clone();
                            j.elapsed_ms = elapsed;
                            j.steps.push(JobStep {
                                ts: Utc::now().format("%H:%M:%S").to_string(),
                                light: "green".to_string(),
                                label: "Code 提交 + ffprobe 验尸通过".to_string(),
                                detail: format!(
                                    "git #{} · {:.2}s · {}×{} · {:.2} MB",
                                    ver_rec.git_commit,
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
                            git_commit: String::new(),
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
                            label: "失败".to_string(),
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

    /// Translates `proj.p0.transcript` into crisp bilingual subtitles (`secondary_text`) via Astra (high)
    /// and immediately compiles the updated subtitles in one NVENC pass.
    pub async fn start_bilingual_translate(
        self: Arc<Self>,
        cfg: AppConfig,
        store: Arc<ProjectStore>,
        project_id: String,
        target_lang: String,
    ) -> Result<JobRecord> {
        let proj = store.load(&project_id)?;
        if proj.p0.transcript.is_empty() {
            bail!("Transcript is empty; run Whisper ASR or import SRT before translating.");
        }
        let effort = AppConfig::validate_effort(&cfg.reasoning_effort)?;
        let id = {
            let mut s = self.seq.write().await;
            let cur = *s;
            *s += 1;
            format!("SUB-{cur}")
        };

        let rec = JobRecord {
            id: id.clone(),
            kind: "bilingual_sub".to_string(),
            project_id: project_id.clone(),
            base_version: proj.active_version,
            target_version: Some(store.next_version_num(&proj)),
            backend: cfg.agent_backend.clone(),
            model: cfg.model.clone(),
            reasoning_effort: effort.clone(),
            prompt: format!("双语字幕翻译 ({target_lang})"),
            anchor_summary: format!("T1 字幕轨 → {} 条双语字幕", proj.p0.transcript.len()),
            status: "running".to_string(),
            light: "amber".to_string(),
            current_step: format!(
                "交由 Astra ({effort}) 翻译 {} 条字幕为双语",
                proj.p0.transcript.len()
            ),
            steps: vec![JobStep {
                ts: Utc::now().format("%H:%M:%S").to_string(),
                light: "blue".to_string(),
                label: "已受理双语字幕翻译任务".to_string(),
                detail: format!("目标第二语言：{target_lang}"),
            }],
            reply: String::new(),
            error: String::new(),
            git_commit: String::new(),
            created_at: Utc::now().to_rfc3339(),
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
            let plock = this.lock_for_project(&project_id).await;
            let _guard = plock.lock().await;
            this.mark_busy(&project_id, true).await;
            let started = Instant::now();
            let res: Result<(String, VersionRecord)> = async {
                let mut cur_proj = store.load(&project_id)?;
                let code_dir = store.code_dir(&project_id)?;
                fs::create_dir_all(&code_dir)?;
                let in_json = code_dir.join("bilingual_in.json");
                let out_json = code_dir.join("bilingual_out.json");
                let pairs: Vec<serde_json::Value> = cur_proj
                    .p0
                    .transcript
                    .iter()
                    .map(|s| serde_json::json!({ "id": s.id, "text": s.text }))
                    .collect();
                fs::write(&in_json, serde_json::to_string_pretty(&pairs)?)?;

                let prompt = format!(
                    "请将 `{}` 中的视频字幕逐条翻译为地道简洁的 `{target_lang}`（适合双语视频字幕排版，单行简练自然，保留专业术语准确度），并将结果以 JSON 数组写入 `{}`，格式严格为 `[{{\"id\": \"seg_001\", \"secondary_text\": \"...\"}}]`，覆盖全部 {} 条记录。",
                    in_json.display(),
                    out_json.display(),
                    pairs.len()
                );

                let reply = this
                    .dispatch_to_agent(
                        &id,
                        &cfg,
                        &store,
                        &cur_proj,
                        &effort,
                        &code_dir,
                        &prompt,
                        "双语字幕翻译",
                    )
                    .await?;

                let raw = fs::read_to_string(&out_json)
                    .with_context(|| format!("Astra did not produce {}", out_json.display()))?;
                let translated: Vec<serde_json::Value> = serde_json::from_str(&raw)
                    .context("Invalid bilingual_out.json produced by Astra")?;
                let mut map = HashMap::new();
                for item in translated {
                    if let (Some(sid), Some(sec)) = (
                        item.get("id").and_then(|v| v.as_str()),
                        item.get("secondary_text").and_then(|v| v.as_str()),
                    ) {
                        map.insert(sid.to_string(), sec.trim().to_string());
                    }
                }
                for seg in &mut cur_proj.p0.transcript {
                    if let Some(sec) = map.get(&seg.id) {
                        seg.secondary_text = sec.clone();
                    }
                }
                cur_proj.p0.subtitle_style.enabled = true;
                cur_proj.p0.subtitle_style.show_secondary = true;
                store.save(&cur_proj)?;
                let _ = fs::remove_file(&in_json);
                let _ = fs::remove_file(&out_json);

                this.push_step(&id, "blue", "正在单次 NVENC 烧录双语 ASS 字幕", "")
                    .await;
                let ver = crate::p0_ops::compile_p0_production(
                    &cfg,
                    &store,
                    &project_id,
                    cur_proj.active_version,
                    format!("双语字幕 ({target_lang})"),
                )
                .await?;
                Ok((reply, ver))
            }
            .await;
            this.mark_busy(&project_id, false).await;
            let elapsed = started.elapsed().as_millis() as u64;

            match res {
                Ok((reply, ver)) => {
                    let mut jobs = this.jobs.write().await;
                    if let Some(j) = jobs.iter_mut().find(|x| x.id == id) {
                        j.status = "done".to_string();
                        j.light = "green".to_string();
                        j.current_step = format!("v{} 双语字幕已烧录上线", ver.version);
                        j.reply = reply;
                        j.git_commit = ver.git_commit.clone();
                        j.elapsed_ms = elapsed;
                        let snap = j.clone();
                        drop(jobs);
                        let _ = this.events.send(StudioEvent {
                            kind: "job_update".to_string(),
                            payload: serde_json::to_value(snap).unwrap_or_default(),
                        });
                    }
                    let _ = this.events.send(StudioEvent {
                        kind: "version_created".to_string(),
                        payload: serde_json::json!({
                            "project_id": project_id,
                            "version": ver,
                        }),
                    });
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    let mut jobs = this.jobs.write().await;
                    if let Some(j) = jobs.iter_mut().find(|x| x.id == id) {
                        j.status = "error".to_string();
                        j.light = "red".to_string();
                        j.current_step = "双语翻译失败".to_string();
                        j.error = msg;
                        j.elapsed_ms = elapsed;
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
    async fn execute_director_edit(
        self: &Arc<Self>,
        job_id: &str,
        cfg: &AppConfig,
        store: &ProjectStore,
        project_id: &str,
        base: &VersionRecord,
        target_version: u32,
        effort: &str,
        req: &DirectorEditRequest,
    ) -> Result<(String, VersionRecord)> {
        let started = Instant::now();
        let proj = store.load(project_id)?;
        let source_ver = proj
            .versions
            .iter()
            .find(|v| v.version == 0)
            .cloned()
            .unwrap_or_else(|| base.clone());
        let source_mp4 = store.source_mp4_path(&proj.id)?;
        let base_mp4 = store.version_video_path(&proj.id, base.version)?;
        let code_dir = store.code_dir(&proj.id)?;
        let analysis_dir = store.analysis_dir(&proj.id)?;
        let out_dir = store.version_dir(&proj.id, target_version)?;
        fs::create_dir_all(&code_dir)?;
        fs::create_dir_all(&analysis_dir)?;
        fs::create_dir_all(&out_dir)?;

        let out_mp4 = out_dir.join("render.mp4");
        let out_storyboard = out_dir.join("storyboard.png");

        // Auto-extract structural analysis if code/ isn't recovered yet
        let analysis_opt = if !proj.code_ready && !analysis_dir.join("probe_report.json").is_file()
        {
            self.push_step(
                job_id,
                "blue",
                "检测到纯 MP4 尚未恢复为 Code，先提取关键帧与场景结构",
                &analysis_dir.to_string_lossy(),
            )
            .await;
            analyze_mp4_structure(
                &cfg.ffmpeg_bin,
                &cfg.ffprobe_bin,
                &source_mp4,
                &analysis_dir,
            )
            .await
            .ok()
        } else {
            fs::read_to_string(analysis_dir.join("probe_report.json"))
                .ok()
                .and_then(|s| serde_json::from_str::<SceneAnalysis>(&s).ok())
        };

        // Pre-capture playhead frame + 1:1 cropped NormBox image (<150ms) so Astra sees exact pixels on turn 1
        let playhead_png = analysis_dir.join("anchor_playhead_full.png");
        let playhead_snap = if capture_frame_png(
            &cfg.ffmpeg_bin,
            &base_mp4,
            req.anchor.playhead_sec,
            &playhead_png,
        )
        .await
        .is_ok()
        {
            Some(playhead_png)
        } else {
            None
        };
        let box_crop_png = analysis_dir.join("anchor_box_crop.png");
        let box_crop_snap = if let Some(nb) = &req.anchor.norm_box {
            let px = nb.to_pixels(base.metadata.width, base.metadata.height);
            if capture_box_crop_png(
                &cfg.ffmpeg_bin,
                &base_mp4,
                req.anchor.playhead_sec,
                px.x,
                px.y,
                px.w,
                px.h,
                &box_crop_png,
            )
            .await
            .is_ok()
            {
                Some(box_crop_png)
            } else {
                None
            }
        } else {
            None
        };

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

        let prompt = build_code_truth_edit_prompt(
            cfg,
            &proj,
            &source_mp4,
            &source_ver,
            &assets_dir,
            &code_dir,
            &analysis_dir,
            analysis_opt.as_ref(),
            base,
            playhead_snap.as_deref(),
            box_crop_snap.as_deref(),
            &out_mp4,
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
            &format!("已派发 Astra ({effort}) 修改 code/ 并从母片单次编译 v{target_version}"),
            &format!(
                "{:.2}s–{:.2}s ({}) · code_ready={}",
                req.anchor.start_sec, req.anchor.end_sec, req.anchor.scope, proj.code_ready
            ),
        )
        .await;

        let reply = self
            .dispatch_to_agent(
                job_id,
                cfg,
                store,
                &proj,
                effort,
                &code_dir,
                &prompt,
                &req.prompt,
            )
            .await?;

        // Fail-Closed Code-as-Truth verification: pipeline.py & scene.json MUST exist
        let pipeline_py = code_dir.join("pipeline.py");
        let scene_json = code_dir.join("scene.json");
        if !pipeline_py.is_file() || !scene_json.is_file() {
            bail!(
                "Code-as-Truth invariant violated: agent did not produce code/pipeline.py and code/scene.json"
            );
        }

        // If the agent updated code/ but didn't write out_mp4 yet, run pipeline.py deterministically
        if !out_mp4.is_file() {
            self.push_step(
                job_id,
                "blue",
                "执行 code/pipeline.py 单次编译渲染",
                &out_mp4.to_string_lossy(),
            )
            .await;
            let run = Command::new("python3")
                .current_dir(&code_dir)
                .arg(&pipeline_py)
                .arg("--source")
                .arg(&source_mp4)
                .arg("--assets")
                .arg(&assets_dir)
                .arg("--scene")
                .arg(&scene_json)
                .arg("--out")
                .arg(&out_mp4)
                .arg("--storyboard")
                .arg(&out_storyboard)
                .output()
                .await?;
            if !run.status.success() {
                bail!(
                    "code/pipeline.py render failed: {}",
                    String::from_utf8_lossy(&run.stderr).trim()
                );
            }
        }

        self.push_step(
            job_id,
            "blue",
            "正在提交 Git 代码真相、ffprobe 验尸并生成时间轴胶片条",
            &out_mp4.to_string_lossy(),
        )
        .await;

        let short_label = if req.prompt.chars().count() > 28 {
            let s: String = req.prompt.chars().take(28).collect();
            format!("v{target_version} · {s}…")
        } else {
            format!("v{target_version} · {}", req.prompt)
        };

        let sha = store
            .commit_code_truth(&proj.id, &format!("v{target_version}: {}", req.prompt))
            .await
            .unwrap_or_default();

        let ver = store
            .finalize_new_version(
                cfg,
                &proj.id,
                target_version,
                base.version,
                &format!("{}:{}", cfg.agent_backend, cfg.model),
                effort,
                short_label,
                req.prompt.clone(),
                Some(req.anchor.clone()),
                sha,
                started.elapsed().as_millis() as u64,
            )
            .await?;

        Ok((reply, ver))
    }

    #[allow(clippy::too_many_arguments)]
    async fn dispatch_to_agent(
        self: &Arc<Self>,
        job_id: &str,
        cfg: &AppConfig,
        store: &ProjectStore,
        proj: &ProductionProject,
        effort: &str,
        work_dir: &Path,
        prompt: &str,
        title_hint: &str,
    ) -> Result<String> {
        match cfg.agent_backend.as_str() {
            "t3" => {
                let project_root = store.project_dir(&proj.id)?;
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
                let latest_proj = store.load(&proj.id)?;
                let existing_tid = latest_proj.t3_thread_id.trim().to_string();

                // Snapshot previous latestRunId so the live poller only streams NEW thoughts from THIS turn
                let prev_run_id = if !existing_tid.is_empty() {
                    query_t3_thread_state(&cfg.t3_bin, &existing_tid)
                        .await
                        .map(|s| s.latest_run_id)
                        .unwrap_or_default()
                } else {
                    String::new()
                };

                // Spawn real-time Astra progress tailer (aborted cleanly when t3 exits)
                let tail_mgr = self.clone();
                let tail_job_id = job_id.to_string();
                let tail_t3_bin = cfg.t3_bin.clone();
                let tail_proj_root = project_root.clone();
                let mut tail_tid = existing_tid.clone();
                let tail_started = Instant::now();
                let poller = tokio::spawn(async move {
                    let mut seen_texts: HashSet<String> = HashSet::new();
                    let mut last_items: u64 = 0;
                    loop {
                        tokio::time::sleep(Duration::from_millis(1600)).await;
                        let elapsed_ms = tail_started.elapsed().as_millis() as u64;
                        tail_mgr.update_elapsed(&tail_job_id, elapsed_ms).await;

                        if tail_tid.is_empty()
                            && let Some(found) =
                                discover_running_t3_thread(&tail_t3_bin, &tail_proj_root).await
                        {
                            tail_tid = found;
                        }
                        if tail_tid.is_empty() {
                            continue;
                        }
                        if let Some(snap) = query_t3_thread_state(&tail_t3_bin, &tail_tid).await {
                            let active_run = if !snap.active_run_id.is_empty() {
                                snap.active_run_id.as_str()
                            } else if !snap.latest_run_id.is_empty()
                                && snap.latest_run_id != prev_run_id
                            {
                                snap.latest_run_id.as_str()
                            } else {
                                ""
                            };

                            if !active_run.is_empty() {
                                let mut pushed_msg = false;
                                for (run_id, text) in &snap.assistant_msgs {
                                    if run_id == active_run && !text.trim().is_empty() {
                                        let norm = text.trim();
                                        let first_line = norm
                                            .lines()
                                            .find(|l| !l.trim().is_empty())
                                            .unwrap_or(norm);
                                        let short_detail: String =
                                            first_line.chars().take(180).collect();
                                        if seen_texts.insert(short_detail.clone()) {
                                            tail_mgr
                                                .push_step(
                                                    &tail_job_id,
                                                    "amber",
                                                    "Astra 实时进展",
                                                    &short_detail,
                                                )
                                                .await;
                                            pushed_msg = true;
                                        }
                                    }
                                }
                                if !pushed_msg && snap.item_count > last_items {
                                    last_items = snap.item_count;
                                }
                            }
                        }
                    }
                });

                let out = if existing_tid.is_empty() {
                    let short_title: String = title_hint.chars().take(36).collect();
                    Command::new(&cfg.t3_bin)
                        .args([
                            "thread",
                            "start",
                            "--title",
                            &format!("{} · {short_title}", proj.title),
                            "--provider",
                            &cfg.t3_provider,
                            "--model",
                            &cfg.model,
                            "--option",
                            &effort_opt,
                            "--wait",
                            "--json",
                        ])
                        .arg(&project_root)
                        .arg(prompt)
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .output()
                        .await
                        .with_context(|| format!("Failed to invoke t3 CLI ({})", cfg.t3_bin))?
                } else {
                    let _ = Command::new(&cfg.t3_bin)
                        .args([
                            "thread",
                            "configure",
                            &existing_tid,
                            "--provider",
                            &cfg.t3_provider,
                            "--model",
                            &cfg.model,
                            "--option",
                            &effort_opt,
                        ])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .await;

                    Command::new(&cfg.t3_bin)
                        .args(["thread", "send", "--wait", "--json", &existing_tid, prompt])
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .output()
                        .await
                        .with_context(|| {
                            format!("Failed to invoke t3 thread send ({})", cfg.t3_bin)
                        })?
                };

                poller.abort();

                if !out.status.success() {
                    bail!(
                        "t3 failed (code {:?}): {} {}",
                        out.status.code(),
                        String::from_utf8_lossy(&out.stderr).trim(),
                        String::from_utf8_lossy(&out.stdout).trim()
                    );
                }
                let val: serde_json::Value =
                    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| serde_json::json!({}));
                if let Some(tid) = val.get("threadId").and_then(|v| v.as_str())
                    && !tid.is_empty()
                    && existing_tid.is_empty()
                    && let Ok(mut p) = store.load(&proj.id)
                {
                    p.t3_thread_id = tid.to_string();
                    let _ = store.save(&p);
                }
                Ok(val
                    .get("reply")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| String::from_utf8_lossy(&out.stdout).to_string()))
            }
            "codex" => {
                let mut cmd = Command::new(&cfg.codex_bin);
                cmd.arg("exec")
                    .arg("--full-auto")
                    .arg("-C")
                    .arg(work_dir)
                    .arg("-m")
                    .arg(&cfg.model)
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
            other => bail!("Unsupported agent backend: {other}"),
        }
    }
}

struct T3ThreadSnap {
    active_run_id: String,
    latest_run_id: String,
    item_count: u64,
    assistant_msgs: Vec<(String, String)>,
}

async fn query_t3_thread_state(t3_bin: &str, thread_id: &str) -> Option<T3ThreadSnap> {
    let out = Command::new(t3_bin)
        .args(["thread", "show", thread_id, "--messages", "12", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let thread = val.get("thread")?;
    let active_run_id = thread
        .get("activeRunId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let latest_run_id = thread
        .get("latestRunId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let item_count = thread
        .get("itemCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let mut assistant_msgs = Vec::new();
    if let Some(arr) = val.get("messages").and_then(|v| v.as_array()) {
        for m in arr {
            if m.get("role").and_then(|v| v.as_str()) == Some("assistant") {
                let rid = m
                    .get("runId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let txt = m
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                assistant_msgs.push((rid, txt));
            }
        }
    }
    Some(T3ThreadSnap {
        active_run_id,
        latest_run_id,
        item_count,
        assistant_msgs,
    })
}

async fn discover_running_t3_thread(t3_bin: &str, project_root: &Path) -> Option<String> {
    let out = Command::new(t3_bin)
        .args(["thread", "list", "--project"])
        .arg(project_root)
        .arg("--json")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let arr: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).ok()?;
    for item in &arr {
        if item.get("status").and_then(|v| v.as_str()) == Some("running")
            && let Some(tid) = item.get("threadId").and_then(|v| v.as_str())
            && !tid.is_empty()
        {
            return Some(tid.to_string());
        }
    }
    arr.first()
        .and_then(|x| x.get("threadId"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

#[allow(clippy::too_many_arguments)]
fn build_recover_code_prompt(
    cfg: &AppConfig,
    proj: &ProductionProject,
    source_mp4: &Path,
    assets_dir: &Path,
    code_dir: &Path,
    analysis_dir: &Path,
    analysis: &SceneAnalysis,
    has_nvenc: bool,
    hint: &str,
) -> String {
    let m = &analysis.metadata;
    let kf_lines: String = analysis
        .keyframes
        .iter()
        .map(|k| format!("  - `{:.2}s` ({}): `{}`\n", k.time_sec, k.reason, k.path))
        .collect();
    let ctx_lines: String = if proj.context_projects.is_empty() {
        "（暂无挂载外部参考工程）\n".to_string()
    } else {
        proj.context_projects
            .iter()
            .map(|c| format!("  - `@{}`: `{}` ({})\n", c.label, c.path, c.note))
            .collect()
    };
    let enc = if has_nvenc {
        "优先 h264_nvenc（失败回退 libx264）"
    } else {
        "libx264 -preset fast -crf 20"
    };
    let font = if cfg.font_path.is_empty() {
        "自动探测系统 CJK 字体".to_string()
    } else {
        cfg.font_path.clone()
    };

    format!(
        "你是 Video Studio 的 **Code-as-Truth 逆向重建引擎**。当前用户仅导入了一个原始视频 MP4，你需要借助视觉关键帧、探测报告与关联工程，将其逆向恢复为可编辑、可 Git 版本化、可单次确定性重编译的声明式视频代码工程。\n\n\
        ## 输入资产\n\
        - **不可变母片 `source.mp4`**: `{}` ({}×{}, {:.2} fps, {:.3}s, {}, audio={})\n\
        - **持久化素材库目录**: `{}`\n\
        - **探测报告 JSON**: `{}`\n\
        - **提取的视觉关键帧（请主动查看分析画面布局、HUD 区域、场景节奏与已有文字）**:\n{kf_lines}\
        - **已挂载关联参考工程（若视频由其代码/实验生成，请主动关联真实术语与参数）**:\n{ctx_lines}\
        {}\n\
        ## 必须在 `{}` 下生成的 Code-as-Truth 文件\n\
        1. **`code/scene.json`**：结构化声明式时间线真相，至少包含：\n\
           - `meta`: 源片参数、识别出的画面主体/布局分区（如 HUD 区域归一化坐标 `detected_regions`）、关联工程来源说明；\n\
           - `segments`: 按时间切分的片段表（`id`, `start`, `end`, `speed`, `keep`, `description`），默认完整保留原片；\n\
           - `overlays`: 可编辑叠加层列表（标题条、字幕、水印、局部打码、放大特写，默认空或标注检测到的旧 HUD 遮罩模板）；\n\
           - `audio_tracks`: 音轨与混音配置；\n\
           - `encoding`: 编码预设（`{enc}`, `pix_fmt=yuv420p`, `faststart=true`, `font_path=\"{font}\"`）。\n\
        2. **`code/pipeline.py`**：清晰、模块化的 Python 3 单次渲染编译器，**严格遵守以下 CLI 契约**：\n\
           ```bash\n\
           python3 code/pipeline.py --source <source.mp4> --assets <assets_dir> --scene <scene.json> --out <render.mp4> [--storyboard <storyboard.png>]\n\
           ```\n\
           - **永远从 `--source` 不可变母片单次编译**（零多代有损压制！）；\n\
           - 读取 `--scene` 的 `segments`、`overlays`、`audio_tracks` 与 `encoding`，自动构造 FFmpeg `filter_complex` 并支持 NVENC 优先 + libx264 回退 + `yuv420p` + `-movflags +faststart`；\n\
           - 支持常见声明式操作（时间段裁剪/变速拼接、顶部/底部/框选区不透明底条+CJK 文字、局部打码、空间裁切/放大、图片水印、音频混音、淡入淡出），确保后续修改只改 `scene.json` 或小幅扩展 `pipeline.py` 即可重出片。\n\
        3. 请用 `python3 -m py_compile` 检查语法并做一次 `--help` 或快速验证，最后用简洁中文总结你从 MP4 画面里逆向识别出的场景结构、HUD 分区和代码用法。",
        source_mp4.display(),
        m.width,
        m.height,
        m.fps,
        m.duration_sec,
        m.codec,
        if m.has_audio {
            m.audio_codec.as_str()
        } else {
            "none"
        },
        assets_dir.display(),
        analysis_dir.join("probe_report.json").display(),
        if hint.trim().is_empty() {
            String::new()
        } else {
            format!("- **用户补充提示**: {}\n", hint.trim())
        },
        code_dir.display()
    )
}

#[allow(clippy::too_many_arguments)]
fn build_code_truth_edit_prompt(
    cfg: &AppConfig,
    proj: &ProductionProject,
    source_mp4: &Path,
    source_ver: &VersionRecord,
    assets_dir: &Path,
    code_dir: &Path,
    analysis_dir: &Path,
    analysis: Option<&SceneAnalysis>,
    base: &VersionRecord,
    playhead_snap: Option<&Path>,
    box_crop_snap: Option<&Path>,
    out_mp4: &Path,
    out_storyboard: &Path,
    has_nvenc: bool,
    anchor: &EditAnchor,
    all_assets: &[(&AssetRecord, String, bool)],
    all_contexts: &[(&ContextProject, bool)],
    user_prompt: &str,
) -> String {
    let sm = &source_ver.metadata;
    let m = &base.metadata;
    let scope_desc = match anchor.scope.as_str() {
        "extract_selected" => {
            "仅提取并输出选定区间 [start_sec, end_sec]（基于当前 vN 时间线映射到 scene.json 的 segments）。"
        }
        "full_video" => "对整条视频生效，选定区间作为重点参考段。",
        _ => {
            "手术刀式局部编辑（splice_selected）：仅在 [start_sec, end_sec] 区间施加效果，其余区间保持原样并无缝拼接。"
        }
    };

    let box_section = if let Some(nb) = &anchor.norm_box {
        let b = nb.normalized();
        let px = b.to_pixels(m.width, m.height);
        let crop_note = box_crop_snap
            .map(|p| {
                format!(
                    "；已预截取框选区 1:1 像素特写供你直接查看：`{}`",
                    p.display()
                )
            })
            .unwrap_or_default();
        format!(
            "- **画面空间框选 (NormBox)**: 归一化 `({:.4}, {:.4}) -> ({:.4}, {:.4})`；像素 `x={}, y={}, w={}, h={}`（画幅 {}×{}）{crop_note}\n",
            b.x0, b.y0, b.x1, b.y1, px.x, px.y, px.w, px.h, m.width, m.height
        )
    } else {
        "- **画面空间框选**: 未框选（全画幅）\n".to_string()
    };

    let playhead_note = playhead_snap
        .map(|p| {
            format!(
                "- **当前播放头画面快照 (`v{}` @ {:.3}s)**: `{}`\n",
                base.version,
                anchor.playhead_sec,
                p.display()
            )
        })
        .unwrap_or_default();

    let markers_section = if anchor.markers.is_empty() {
        String::new()
    } else {
        let mut s = String::from("- **时间轴标记点**:\n");
        for mk in &anchor.markers {
            s.push_str(&format!("  - `{:.3}s`: {}\n", mk.time_sec, mk.label));
        }
        s
    };

    let assets_section = if all_assets.is_empty() {
        String::new()
    } else {
        let mut s = String::from("## 持久化素材库 (assets/)\n");
        for (a, path, pinned) in all_assets {
            let tag = if *pinned {
                "★本轮重点引用 "
            } else {
                ""
            };
            s.push_str(&format!(
                "- {tag}`@{}` [`{}`] `{}`\n",
                a.filename, a.kind, path
            ));
        }
        s.push('\n');
        s
    };

    let contexts_section = if all_contexts.is_empty() {
        String::new()
    } else {
        let mut s =
            String::from("## 关联参考工程目录 (可直接读取代码、数据、图表与文档作视频补充材料)\n");
        for (c, pinned) in all_contexts {
            let tag = if *pinned {
                "★本轮重点引用 "
            } else {
                ""
            };
            s.push_str(&format!("- {tag}`@{}` `{}` {}\n", c.label, c.path, c.note));
        }
        s.push('\n');
        s
    };

    let bootstrap_note = if proj.code_ready {
        format!(
            "## Code-as-Truth 工作方式（严格遵守）\n\
            - 真相代码目录已就绪：`{}`（含 `scene.json` 与 `pipeline.py`）。\n\
            - **严禁把上一版 MP4 当输入二次有损重压**！请先阅读现有 `code/scene.json` 与 `code/pipeline.py`，直接在代码层增量修改（或修改之前的叠加层/参数），然后执行 `python3 code/pipeline.py` 从不可变母片 `{}` 单次编译输出。\n",
            code_dir.display(),
            source_mp4.display()
        )
    } else {
        let kfs = analysis
            .map(|a| {
                a.keyframes
                    .iter()
                    .map(|k| format!("`{:.2}s: {}`", k.time_sec, k.path))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        format!(
            "## Code-as-Truth 首次冷启动（MP4 → Code + 本轮编辑一步到位）\n\
            - 当前工程仅有纯 MP4，尚未生成 `code/`。请先参考探测报告 `{}` 与关键帧（{kfs}）将视频结构逆向建模为声明式 `code/scene.json` 与可执行 `code/pipeline.py`（必须支持 CLI 参数 `--source --assets --scene --out [--storyboard]`），同时将用户的本轮编辑需求编码进去。\n\
            - **永远从不可变母片 `{}` 单次编译输出**，绝不做有损串行重压。\n",
            analysis_dir.join("probe_report.json").display(),
            source_mp4.display()
        )
    };

    let enc = if has_nvenc {
        "h264_nvenc 优先（失败显式回退 libx264），强制 -pix_fmt yuv420p -movflags +faststart"
    } else {
        "libx264 -preset fast -crf 20 -pix_fmt yuv420p -movflags +faststart"
    };
    let font = if cfg.font_path.is_empty() {
        "系统可用中文字体".to_string()
    } else {
        cfg.font_path.clone()
    };

    format!(
        "你是视频工程「{}」的 Code-as-Truth 导演与 FFmpeg 编译器工程师。\n\n\
        {bootstrap_note}\n\
        ## 当前画面上下文与选段锚点\n\
        - **不可变母片 `source.mp4` (`v0`)**: `{}` ({}×{}, {:.2}fps, {:.3}s, audio={})\n\
        - **用户当前审看的基线版本 (`v{}`)**: 时长 `{:.3}s` ({}×{}, {:.2}fps) —— 以下时间选段与播放头均以 `v{}` 的成片时间线为坐标系\n\
        - **时间选段 (`v{}` 时间线)**: `{:.3}s` → `{:.3}s`（播放头 `{:.3}s`）\n\
        - **作用范围**: {scope_desc}\n\
        {playhead_note}{box_section}{markers_section}\n\
        {assets_section}{contexts_section}\
        ## 用户本轮编辑指令\n\
        {user_prompt}\n\n\
        ## 交付契约 (Fail-Closed)\n\
        1. 更新并保持 `{}/scene.json` 与 `{}/pipeline.py` 为唯一真相（中文字体 `{font}`，遮盖旧 HUD 底条不透明度 ≥ 0.92，编码：{enc}）。\n\
        2. 必须通过运行下面这条标准命令生成本轮交付物：\n\
           ```bash\n\
           python3 \"{}/pipeline.py\" --source \"{}\" --assets \"{}\" --scene \"{}/scene.json\" --out \"{}\" --storyboard \"{}\"\n\
           ```\n\
        3. 用 `ffprobe` 校验成片完整可播，并用简洁中文汇报代码修改点与成片参数。",
        proj.title,
        source_mp4.display(),
        sm.width,
        sm.height,
        sm.fps,
        sm.duration_sec,
        if sm.has_audio {
            sm.audio_codec.as_str()
        } else {
            "无"
        },
        base.version,
        m.duration_sec,
        m.width,
        m.height,
        m.fps,
        base.version,
        base.version,
        anchor.start_sec,
        anchor.end_sec,
        anchor.playhead_sec,
        code_dir.display(),
        code_dir.display(),
        code_dir.display(),
        source_mp4.display(),
        assets_dir.display(),
        code_dir.display(),
        out_mp4.display(),
        out_storyboard.display(),
    )
}
