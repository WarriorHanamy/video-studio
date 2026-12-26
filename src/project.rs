use crate::config::AppConfig;
use crate::media::{
    VideoMetadata, extract_waveform_peaks, generate_filmstrip, generate_storyboard, probe_video,
};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NormBox {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl NormBox {
    pub fn normalized(&self) -> Self {
        let x0 = self.x0.min(self.x1).clamp(0.0, 1.0);
        let x1 = self.x0.max(self.x1).clamp(0.0, 1.0);
        let y0 = self.y0.min(self.y1).clamp(0.0, 1.0);
        let y1 = self.y0.max(self.y1).clamp(0.0, 1.0);
        Self { x0, y0, x1, y1 }
    }

    pub fn to_pixels(&self, width: u32, height: u32) -> PixelRect {
        let b = self.normalized();
        let x = ((b.x0 * width as f64).round() as u32) & !1;
        let y = ((b.y0 * height as f64).round() as u32) & !1;
        let x2 = ((b.x1 * width as f64).round() as u32).min(width);
        let y2 = ((b.y1 * height as f64).round() as u32).min(height);
        let mut w = x2.saturating_sub(x) & !1;
        let mut h = y2.saturating_sub(y) & !1;
        if w < 16 {
            w = 16.min(width.saturating_sub(x));
        }
        if h < 16 {
            h = 16.min(height.saturating_sub(y));
        }
        PixelRect { x, y, w, h }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CueMarker {
    pub time_sec: f64,
    pub label: String,
}

/// Persistent asset living inside a single MP4 production's Media Bin (`assets/`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetRecord {
    pub id: String,
    /// "broll" | "image" | "audio" | "voiceover" | "subtitle" | "frame"
    pub kind: String,
    pub filename: String,
    pub stored_name: String,
    pub size_bytes: u64,
    #[serde(default)]
    pub note: String,
    pub created_at: String,
}

/// External codebase, monograph, or docs repository mounted for supplemental context.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextProject {
    pub id: String,
    pub label: String,
    pub path: String,
    #[serde(default)]
    pub note: String,
    pub added_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditAnchor {
    pub start_sec: f64,
    pub end_sec: f64,
    /// "splice_selected" | "extract_selected" | "full_video"
    #[serde(default = "default_scope")]
    pub scope: String,
    #[serde(default)]
    pub norm_box: Option<NormBox>,
    #[serde(default)]
    pub playhead_sec: f64,
    #[serde(default)]
    pub markers: Vec<CueMarker>,
    /// Explicitly highlighted assets for this turn (full Media Bin is always visible to Astra)
    #[serde(default)]
    pub pinned_asset_ids: Vec<String>,
    /// Explicitly highlighted linked projects for this turn (all linked projects remain accessible)
    #[serde(default)]
    pub pinned_context_ids: Vec<String>,
}

fn default_scope() -> String {
    "splice_selected".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionRecord {
    pub version: u32,
    pub parent_version: Option<u32>,
    pub engine: String,
    pub reasoning_effort: String,
    pub label: String,
    pub prompt: String,
    #[serde(default)]
    pub anchor: Option<EditAnchor>,
    pub metadata: VideoMetadata,
    pub has_storyboard: bool,
    pub has_script: bool,
    pub elapsed_ms: u64,
    pub created_at: String,
}

/// Persistent conversation message stored directly inside the MP4 production bundle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectorMessage {
    pub id: String,
    /// "user" | "director" | "error"
    pub role: String,
    pub text: String,
    #[serde(default)]
    pub anchor_summary: String,
    #[serde(default)]
    pub version: Option<u32>,
    #[serde(default)]
    pub reasoning_effort: String,
    #[serde(default)]
    pub elapsed_ms: u64,
    pub created_at: String,
}

/// Persistent Production Bundle for ONE primary MP4, with Media Bin, Linked Projects,
/// Timeline State, Non-Destructive Version Stack, and Persistent Astra Director Thread.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProductionProject {
    pub id: String,
    pub title: String,
    pub source_path: String,
    pub active_version: u32,
    #[serde(default)]
    pub t3_thread_id: String,
    pub versions: Vec<VersionRecord>,
    #[serde(default)]
    pub assets: Vec<AssetRecord>,
    #[serde(default)]
    pub context_projects: Vec<ContextProject>,
    #[serde(default)]
    pub markers: Vec<CueMarker>,
    #[serde(default)]
    pub last_selection: Option<EditAnchor>,
    #[serde(default)]
    pub messages: Vec<DirectorMessage>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProductionSummary {
    pub id: String,
    pub title: String,
    pub active_version: u32,
    pub version_count: usize,
    pub asset_count: usize,
    pub context_count: usize,
    pub duration_sec: f64,
    pub width: u32,
    pub height: u32,
    pub updated_at: String,
}

pub struct ProjectStore {
    root: PathBuf,
}

impl ProjectStore {
    pub fn new(workspace_dir: &Path) -> Result<Self> {
        let root = workspace_dir.join("productions");
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    pub fn project_dir(&self, id: &str) -> Result<PathBuf> {
        if !AppConfig::is_safe_id(id) {
            bail!("Invalid production id: {id}");
        }
        Ok(self.root.join(id))
    }

    pub fn version_dir(&self, id: &str, version: u32) -> Result<PathBuf> {
        Ok(self
            .project_dir(id)?
            .join("versions")
            .join(format!("v{version}")))
    }

    pub fn assets_dir(&self, id: &str) -> Result<PathBuf> {
        Ok(self.project_dir(id)?.join("assets"))
    }

    pub fn version_video_path(&self, id: &str, version: u32) -> Result<PathBuf> {
        Ok(self.version_dir(id, version)?.join("render.mp4"))
    }

    pub fn list(&self) -> Result<Vec<ProductionSummary>> {
        let mut out = Vec::new();
        if !self.root.exists() {
            return Ok(out);
        }
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let meta_path = entry.path().join("production.json");
            if !meta_path.is_file() {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&meta_path)
                && let Ok(proj) = serde_json::from_str::<ProductionProject>(&raw)
            {
                let cur = proj
                    .versions
                    .iter()
                    .find(|v| v.version == proj.active_version)
                    .or_else(|| proj.versions.last());
                out.push(ProductionSummary {
                    id: proj.id,
                    title: proj.title,
                    active_version: proj.active_version,
                    version_count: proj.versions.len(),
                    asset_count: proj.assets.len(),
                    context_count: proj.context_projects.len(),
                    duration_sec: cur.map(|v| v.metadata.duration_sec).unwrap_or(0.0),
                    width: cur.map(|v| v.metadata.width).unwrap_or(0),
                    height: cur.map(|v| v.metadata.height).unwrap_or(0),
                    updated_at: proj.updated_at,
                });
            }
        }
        out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(out)
    }

    pub fn load(&self, id: &str) -> Result<ProductionProject> {
        let path = self.project_dir(id)?.join("production.json");
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("Production not found: {}", path.display()))?;
        let proj: ProductionProject = serde_json::from_str(&raw)?;
        Ok(proj)
    }

    pub fn save(&self, proj: &ProductionProject) -> Result<()> {
        let dir = self.project_dir(&proj.id)?;
        fs::create_dir_all(&dir)?;
        let path = dir.join("production.json");
        let tmp = dir.join("production.json.tmp");
        let raw = serde_json::to_string_pretty(proj)?;
        fs::write(&tmp, raw)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub async fn import_video(
        &self,
        cfg: &AppConfig,
        title: Option<String>,
        source_path: &Path,
        copy_file: bool,
    ) -> Result<ProductionProject> {
        if !source_path.is_file() {
            bail!("Source video does not exist: {}", source_path.display());
        }
        let stem = source_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("clip");
        let title = title
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| stem.to_string());

        let short_uid = &uuid::Uuid::new_v4().to_string()[..8];
        let slug: String = stem
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .take(28)
            .collect();
        let slug = slug.trim_matches('_');
        let id = if slug.is_empty() {
            format!("prod-{short_uid}")
        } else {
            format!("{slug}-{short_uid}")
        };

        let v0_dir = self.version_dir(&id, 0)?;
        let assets_dir = self.assets_dir(&id)?;
        fs::create_dir_all(&v0_dir)?;
        fs::create_dir_all(&assets_dir)?;

        let render_path = v0_dir.join("render.mp4");
        if copy_file {
            fs::copy(source_path, &render_path)?;
        } else {
            #[cfg(unix)]
            {
                let canon = fs::canonicalize(source_path)?;
                std::os::unix::fs::symlink(canon, &render_path)?;
            }
            #[cfg(not(unix))]
            {
                fs::copy(source_path, &render_path)?;
            }
        }

        let meta = probe_video(&cfg.ffprobe_bin, &render_path).await?;
        let filmstrip_path = v0_dir.join("filmstrip.jpg");
        let _ = generate_filmstrip(
            &cfg.ffmpeg_bin,
            &render_path,
            meta.duration_sec,
            &filmstrip_path,
            18,
        )
        .await;

        let peaks = extract_waveform_peaks(&cfg.ffmpeg_bin, &render_path, meta.has_audio, 200)
            .await
            .unwrap_or_default();
        let _ = fs::write(
            v0_dir.join("waveform.json"),
            serde_json::to_string(&peaks).unwrap_or_else(|_| "[]".to_string()),
        );

        let sb_path = v0_dir.join("storyboard.png");
        let has_sb = generate_storyboard(
            &cfg.ffmpeg_bin,
            &render_path,
            meta.duration_sec,
            &cfg.font_path,
            &sb_path,
        )
        .await
        .is_ok();

        let now = Utc::now().to_rfc3339();
        let dur = meta.duration_sec;
        let proj = ProductionProject {
            id,
            title,
            source_path: source_path.to_string_lossy().to_string(),
            active_version: 0,
            t3_thread_id: String::new(),
            versions: vec![VersionRecord {
                version: 0,
                parent_version: None,
                engine: "source".to_string(),
                reasoning_effort: String::new(),
                label: "v0 · 原始母片".to_string(),
                prompt: String::new(),
                anchor: None,
                metadata: meta,
                has_storyboard: has_sb,
                has_script: false,
                elapsed_ms: 0,
                created_at: now.clone(),
            }],
            assets: Vec::new(),
            context_projects: Vec::new(),
            markers: Vec::new(),
            last_selection: Some(EditAnchor {
                start_sec: 0.0,
                end_sec: dur,
                scope: "splice_selected".to_string(),
                norm_box: None,
                playhead_sec: 0.0,
                markers: Vec::new(),
                pinned_asset_ids: Vec::new(),
                pinned_context_ids: Vec::new(),
            }),
            messages: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
        };
        self.save(&proj)?;
        Ok(proj)
    }

    pub fn add_asset(
        &self,
        project_id: &str,
        kind: &str,
        original_filename: &str,
        bytes: &[u8],
        note: String,
    ) -> Result<AssetRecord> {
        let mut proj = self.load(project_id)?;
        let dir = self.assets_dir(project_id)?;
        fs::create_dir_all(&dir)?;

        let short_id = format!("ast_{}", &uuid::Uuid::new_v4().to_string()[..8]);
        let ext = Path::new(original_filename)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("bin")
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(10)
            .collect::<String>();
        let clean_stem: String = Path::new(original_filename)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("asset")
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .take(28)
            .collect();
        let stored_name = if ext.is_empty() {
            format!("{short_id}_{clean_stem}")
        } else {
            format!("{short_id}_{clean_stem}.{ext}")
        };

        fs::write(dir.join(&stored_name), bytes)?;

        let rec = AssetRecord {
            id: short_id,
            kind: kind.to_string(),
            filename: original_filename.to_string(),
            stored_name,
            size_bytes: bytes.len() as u64,
            note,
            created_at: Utc::now().to_rfc3339(),
        };
        proj.assets.push(rec.clone());
        proj.updated_at = Utc::now().to_rfc3339();
        self.save(&proj)?;
        Ok(rec)
    }

    pub fn delete_asset(&self, project_id: &str, asset_id: &str) -> Result<ProductionProject> {
        let mut proj = self.load(project_id)?;
        if let Some(pos) = proj.assets.iter().position(|a| a.id == asset_id) {
            let removed = proj.assets.remove(pos);
            let path = self.assets_dir(project_id)?.join(&removed.stored_name);
            let _ = fs::remove_file(path);
            proj.updated_at = Utc::now().to_rfc3339();
            self.save(&proj)?;
        }
        Ok(proj)
    }

    pub fn add_context_project(
        &self,
        project_id: &str,
        raw_path: &str,
        label: Option<String>,
        note: String,
    ) -> Result<ContextProject> {
        let p = PathBuf::from(raw_path.trim());
        if !p.is_dir() {
            bail!(
                "Context project path is not an existing directory: {}",
                p.display()
            );
        }
        let canon = fs::canonicalize(&p)?;
        let canon_str = canon.to_string_lossy().to_string();
        let mut proj = self.load(project_id)?;
        if proj.context_projects.iter().any(|c| c.path == canon_str) {
            bail!("Context project already mounted: {canon_str}");
        }
        let derived_label = label.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
            canon
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("project")
                .to_string()
        });
        let rec = ContextProject {
            id: format!("ctx_{}", &uuid::Uuid::new_v4().to_string()[..8]),
            label: derived_label,
            path: canon_str,
            note,
            added_at: Utc::now().to_rfc3339(),
        };
        proj.context_projects.push(rec.clone());
        proj.updated_at = Utc::now().to_rfc3339();
        self.save(&proj)?;
        Ok(rec)
    }

    pub fn remove_context_project(
        &self,
        project_id: &str,
        ctx_id: &str,
    ) -> Result<ProductionProject> {
        let mut proj = self.load(project_id)?;
        proj.context_projects.retain(|c| c.id != ctx_id);
        proj.updated_at = Utc::now().to_rfc3339();
        self.save(&proj)?;
        Ok(proj)
    }

    pub fn save_timeline_state(
        &self,
        project_id: &str,
        markers: Vec<CueMarker>,
        last_selection: Option<EditAnchor>,
    ) -> Result<ProductionProject> {
        let mut proj = self.load(project_id)?;
        proj.markers = markers;
        if let Some(sel) = last_selection {
            proj.last_selection = Some(sel);
        }
        proj.updated_at = Utc::now().to_rfc3339();
        self.save(&proj)?;
        Ok(proj)
    }

    pub fn append_message(&self, project_id: &str, msg: DirectorMessage) -> Result<()> {
        let mut proj = self.load(project_id)?;
        proj.messages.push(msg);
        proj.updated_at = Utc::now().to_rfc3339();
        self.save(&proj)?;
        Ok(())
    }

    pub fn next_version_num(&self, proj: &ProductionProject) -> u32 {
        proj.versions.iter().map(|v| v.version).max().unwrap_or(0) + 1
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn finalize_new_version(
        &self,
        cfg: &AppConfig,
        project_id: &str,
        version: u32,
        parent_version: u32,
        engine: &str,
        reasoning_effort: &str,
        label: String,
        prompt: String,
        anchor: Option<EditAnchor>,
        elapsed_ms: u64,
    ) -> Result<VersionRecord> {
        let vdir = self.version_dir(project_id, version)?;
        let render_path = vdir.join("render.mp4");
        if !render_path.is_file() {
            bail!(
                "Expected rendered output missing at {}",
                render_path.display()
            );
        }

        let meta = probe_video(&cfg.ffprobe_bin, &render_path).await?;
        let filmstrip_path = vdir.join("filmstrip.jpg");
        let _ = generate_filmstrip(
            &cfg.ffmpeg_bin,
            &render_path,
            meta.duration_sec,
            &filmstrip_path,
            18,
        )
        .await;

        let peaks = extract_waveform_peaks(&cfg.ffmpeg_bin, &render_path, meta.has_audio, 200)
            .await
            .unwrap_or_default();
        let _ = fs::write(
            vdir.join("waveform.json"),
            serde_json::to_string(&peaks).unwrap_or_else(|_| "[]".to_string()),
        );

        let sb_path = vdir.join("storyboard.png");
        let has_storyboard = if sb_path.is_file() {
            true
        } else {
            generate_storyboard(
                &cfg.ffmpeg_bin,
                &render_path,
                meta.duration_sec,
                &cfg.font_path,
                &sb_path,
            )
            .await
            .is_ok()
        };

        let has_script = vdir.join("cut.sh").is_file();
        let now = Utc::now().to_rfc3339();
        let rec = VersionRecord {
            version,
            parent_version: Some(parent_version),
            engine: engine.to_string(),
            reasoning_effort: reasoning_effort.to_string(),
            label,
            prompt,
            anchor,
            metadata: meta,
            has_storyboard,
            has_script,
            elapsed_ms,
            created_at: now.clone(),
        };

        let mut proj = self.load(project_id)?;
        proj.versions.push(rec.clone());
        proj.active_version = version;
        proj.updated_at = now;
        self.save(&proj)?;
        Ok(rec)
    }
}

#[cfg(test)]
mod tests {
    use super::NormBox;

    #[test]
    fn norm_box_converts_to_even_pixels() {
        let nb = NormBox {
            x0: 0.75,
            y0: 0.1,
            x1: 0.25,
            y1: 0.5,
        };
        let px = nb.to_pixels(1280, 720);
        assert_eq!(px.x % 2, 0);
        assert_eq!(px.y % 2, 0);
        assert_eq!(px.w % 2, 0);
        assert_eq!(px.h % 2, 0);
        assert_eq!(px.x, 320);
        assert_eq!(px.w, 640);
    }
}
