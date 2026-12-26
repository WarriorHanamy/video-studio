use crate::config::AppConfig;
use crate::project::{ProjectStore, VersionRecord};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

const P0_COMPILER_PY: &str = include_str!("p0_compiler.py");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptWord {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptSegment {
    pub id: String,
    pub start: f64,
    pub end: f64,
    pub text: String,
    #[serde(default)]
    pub secondary_text: String,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub words: Vec<TranscriptWord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SilenceCut {
    pub start: f64,
    pub end: f64,
    pub duration: f64,
    #[serde(default = "default_true")]
    pub cut: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleStyle {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// "cinema_bilingual" | "karaoke_pop" | "editorial_box" | "minimal_clean"
    #[serde(default = "default_sub_preset")]
    pub preset: String,
    #[serde(default = "default_true")]
    pub show_secondary: bool,
    #[serde(default)]
    pub font_size: u32,
    #[serde(default)]
    pub margin_v: u32,
    #[serde(default = "default_font_name")]
    pub font_name: String,
}

fn default_sub_preset() -> String {
    "cinema_bilingual".to_string()
}

fn default_font_name() -> String {
    "Noto Sans CJK SC".to_string()
}

impl Default for SubtitleStyle {
    fn default() -> Self {
        Self {
            enabled: true,
            preset: default_sub_preset(),
            show_secondary: true,
            font_size: 0,
            margin_v: 0,
            font_name: default_font_name(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioMixConfig {
    #[serde(default)]
    pub loudnorm_enabled: bool,
    #[serde(default = "default_lufs")]
    pub target_lufs: f64,
    #[serde(default)]
    pub bgm_asset_id: Option<String>,
    #[serde(default)]
    pub bgm_stored_name: String,
    #[serde(default = "default_bgm_vol")]
    pub bgm_volume: f64,
    #[serde(default = "default_true")]
    pub auto_ducking: bool,
    #[serde(default = "default_fade_in")]
    pub bgm_fade_in: f64,
    #[serde(default = "default_fade_out")]
    pub bgm_fade_out: f64,
}

fn default_lufs() -> f64 {
    -14.0
}
fn default_bgm_vol() -> f64 {
    0.30
}
fn default_fade_in() -> f64 {
    0.8
}
fn default_fade_out() -> f64 {
    1.2
}

impl Default for AudioMixConfig {
    fn default() -> Self {
        Self {
            loudnorm_enabled: false,
            target_lufs: default_lufs(),
            bgm_asset_id: None,
            bgm_stored_name: String::new(),
            bgm_volume: default_bgm_vol(),
            auto_ducking: true,
            bgm_fade_in: default_fade_in(),
            bgm_fade_out: default_fade_out(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoomFx {
    pub id: String,
    pub start: f64,
    pub end: f64,
    pub cx: f64,
    pub cy: f64,
    pub scale: f64,
    #[serde(default = "default_ramp_sec")]
    pub ramp_sec: f64,
    #[serde(default)]
    pub label: String,
}

fn default_ramp_sec() -> f64 {
    0.55
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeedRampFx {
    pub id: String,
    pub start: f64,
    pub end: f64,
    pub speed: f64,
    /// "constant" | "bullet_time"
    #[serde(default = "default_ramp_mode")]
    pub mode: String,
    #[serde(default)]
    pub label: String,
}

fn default_ramp_mode() -> String {
    "bullet_time".to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct P0State {
    #[serde(default)]
    pub transcript: Vec<TranscriptSegment>,
    #[serde(default)]
    pub silences: Vec<SilenceCut>,
    #[serde(default)]
    pub subtitle_style: SubtitleStyle,
    #[serde(default)]
    pub audio_mix: AudioMixConfig,
    #[serde(default)]
    pub zoom_fx: Vec<ZoomFx>,
    #[serde(default)]
    pub speed_ramps: Vec<SpeedRampFx>,
}

/// Detect audio silence spans using FFmpeg `silencedetect`.
pub async fn detect_silences(
    ffmpeg_bin: &str,
    video_path: &Path,
    noise_db: f64,
    min_dur: f64,
) -> Result<Vec<SilenceCut>> {
    let af = format!(
        "silencedetect=noise={:.1}dB:d={:.2}",
        noise_db.clamp(-70.0, -10.0),
        min_dur.clamp(0.15, 5.0)
    );
    let out = Command::new(ffmpeg_bin)
        .args(["-i"])
        .arg(video_path)
        .args(["-af", &af, "-f", "null", "-"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
        .context("Failed to run ffmpeg silencedetect")?;

    let stderr = String::from_utf8_lossy(&out.stderr);
    let mut silences = Vec::new();
    let mut cur_start: Option<f64> = None;
    for line in stderr.lines() {
        if let Some(p) = line.find("silence_start:") {
            let v = line[p + 14..].split_whitespace().next().unwrap_or("");
            cur_start = v.parse::<f64>().ok();
        } else if let Some(p) = line.find("silence_end:") {
            let rest = &line[p + 12..];
            let end_s = rest
                .split_whitespace()
                .next()
                .unwrap_or("")
                .parse::<f64>()
                .ok();
            if let (Some(st), Some(en)) = (cur_start.take(), end_s) {
                let dur = (en - st).max(0.0);
                if dur >= min_dur * 0.9 {
                    silences.push(SilenceCut {
                        start: (st * 1000.0).round() / 1000.0,
                        end: (en * 1000.0).round() / 1000.0,
                        duration: (dur * 1000.0).round() / 1000.0,
                        cut: true,
                    });
                }
            }
        }
    }
    Ok(silences)
}

fn find_asr_python(cfg: &AppConfig) -> Option<PathBuf> {
    if !cfg.asr_python.trim().is_empty() {
        let p = PathBuf::from(cfg.asr_python.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    let venv_py = PathBuf::from(&home).join(".local/share/video-studio/asr-venv/bin/python");
    if venv_py.is_file() {
        return Some(venv_py);
    }
    None
}

/// Transcribe audio to word-level timestamped segments via local GPU/CPU `faster-whisper`.
/// Fail-Closed: returns an actionable installation error if `faster-whisper` is unavailable.
pub async fn transcribe_local_whisper(
    cfg: &AppConfig,
    video_path: &Path,
    language: Option<&str>,
    model_name: Option<&str>,
) -> Result<Vec<TranscriptSegment>> {
    let py = find_asr_python(cfg).unwrap_or_else(|| PathBuf::from("python3"));
    let model = model_name.filter(|s| !s.trim().is_empty()).unwrap_or(
        if cfg.whisper_model.trim().is_empty() {
            "small"
        } else {
            cfg.whisper_model.trim()
        },
    );
    let lang = language.unwrap_or("").trim();

    let script = r#"
import json, sys
try:
    import ctranslate2
    from faster_whisper import WhisperModel
except ImportError as e:
    sys.stderr.write(
        "[FATAL] faster-whisper is not installed. Run:\n"
        "  uv venv ~/.local/share/video-studio/asr-venv --python 3.12 && "
        "uv pip install --python ~/.local/share/video-studio/asr-venv/bin/python faster-whisper\n"
    )
    sys.exit(42)

video_path, model_name, lang = sys.argv[1], sys.argv[2], sys.argv[3]
use_cuda = ctranslate2.get_cuda_device_count() > 0
device = "cuda" if use_cuda else "cpu"
compute = "float16" if use_cuda else "int8"
try:
    wm = WhisperModel(model_name, device=device, compute_type=compute)
except Exception:
    wm = WhisperModel(model_name, device="cpu", compute_type="int8")

kwargs = {"word_timestamps": True, "vad_filter": True}
if lang:
    kwargs["language"] = lang

segs_iter, info = wm.transcribe(video_path, **kwargs)
out = []
for idx, seg in enumerate(segs_iter, 1):
    words = []
    for w in (seg.words or []):
        words.append({
            "start": round(float(w.start), 3),
            "end": round(float(w.end), 3),
            "text": w.word,
        })
    txt = (seg.text or "").strip()
    if not txt:
        continue
    out.append({
        "id": f"seg_{idx:03d}",
        "start": round(float(seg.start), 3),
        "end": round(float(seg.end), 3),
        "text": txt,
        "secondary_text": "",
        "deleted": False,
        "words": words,
    })
print(json.dumps({"language": info.language, "segments": out}, ensure_ascii=False))
"#;

    let out = Command::new(&py)
        .args(["-c", script])
        .arg(video_path)
        .arg(model)
        .arg(lang)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .with_context(|| format!("Failed to launch Whisper ASR via {}", py.display()))?;

    if !out.status.success() {
        bail!(
            "Local Whisper ASR failed (code {:?}): {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }

    let val: serde_json::Value =
        serde_json::from_slice(&out.stdout).context("Invalid JSON returned from Whisper ASR")?;
    let segs: Vec<TranscriptSegment> = serde_json::from_value(
        val.get("segments")
            .cloned()
            .unwrap_or_else(|| serde_json::json!([])),
    )?;
    Ok(segs)
}

/// Parse standard `.srt` or `.vtt` subtitle text into `TranscriptSegment` items.
pub fn parse_srt_to_transcript(raw: &str) -> Vec<TranscriptSegment> {
    let mut out = Vec::new();
    let normalized = raw.replace("\r\n", "\n");
    for block in normalized.split("\n\n") {
        let lines: Vec<&str> = block
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect();
        let Some(arrow_idx) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let parts: Vec<&str> = lines[arrow_idx].split("-->").collect();
        if parts.len() != 2 {
            continue;
        }
        let Some(start) = parse_sub_timestamp(parts[0].trim()) else {
            continue;
        };
        let Some(end) = parse_sub_timestamp(parts[1].split_whitespace().next().unwrap_or(""))
        else {
            continue;
        };
        let text_lines = &lines[arrow_idx + 1..];
        if text_lines.is_empty() {
            continue;
        }
        let primary = text_lines[0].to_string();
        let secondary = if text_lines.len() > 1 {
            text_lines[1..].join(" ")
        } else {
            String::new()
        };
        out.push(TranscriptSegment {
            id: format!("seg_{:03}", out.len() + 1),
            start,
            end,
            text: primary,
            secondary_text: secondary,
            deleted: false,
            words: Vec::new(),
        });
    }
    out
}

fn parse_sub_timestamp(ts: &str) -> Option<f64> {
    let clean = ts.replace(',', ".");
    let parts: Vec<&str> = clean.split(':').collect();
    match parts.len() {
        3 => {
            let h: f64 = parts[0].parse().ok()?;
            let m: f64 = parts[1].parse().ok()?;
            let s: f64 = parts[2].parse().ok()?;
            Some(((h * 3600.0 + m * 60.0 + s) * 1000.0).round() / 1000.0)
        }
        2 => {
            let m: f64 = parts[0].parse().ok()?;
            let s: f64 = parts[1].parse().ok()?;
            Some(((m * 60.0 + s) * 1000.0).round() / 1000.0)
        }
        _ => None,
    }
}

/// Resolve the clean non-P0 root video to compile from (prevents cumulative multi-gen lossy re-encodes
/// across repeated P0 tweaks while preserving any upstream Astra VFX version if active).
fn resolve_p0_source_version(proj: &crate::project::ProductionProject, base_version: u32) -> u32 {
    let mut cur = base_version;
    for _ in 0..32 {
        let Some(v) = proj.versions.iter().find(|x| x.version == cur) else {
            return 0;
        };
        if v.version == 0 || !v.engine.starts_with("p0:") {
            return v.version;
        }
        match v.parent_version {
            Some(p) if p != cur => cur = p,
            _ => return 0,
        }
    }
    0
}

/// Deterministically compile all P0 specs (`transcript` cuts, `silences`, `subtitle_style`,
/// `audio_mix` loudnorm + auto-ducking, `zoom_fx`, `speed_ramps`) in ONE single NVENC pass,
/// commit `code/p0_spec.json` + `code/subtitles.ass` to Git, and register the new version.
pub async fn compile_p0_production(
    cfg: &AppConfig,
    store: &ProjectStore,
    project_id: &str,
    base_version: u32,
    label: String,
) -> Result<VersionRecord> {
    let started = std::time::Instant::now();
    let mut proj = store.load(project_id)?;
    let root_ver = resolve_p0_source_version(&proj, base_version);
    let source_mp4 = store.version_video_path(project_id, root_ver)?;
    let code_dir = store.code_dir(project_id)?;
    let assets_dir = store.assets_dir(project_id)?;
    fs::create_dir_all(&code_dir)?;

    // Resolve BGM asset stored filename cleanly from Media Bin
    if let Some(bgm_id) = proj.p0.audio_mix.bgm_asset_id.clone() {
        if let Some(att) = proj.assets.iter().find(|a| a.id == bgm_id) {
            proj.p0.audio_mix.bgm_stored_name = att.stored_name.clone();
        } else {
            proj.p0.audio_mix.bgm_asset_id = None;
            proj.p0.audio_mix.bgm_stored_name.clear();
        }
    } else {
        proj.p0.audio_mix.bgm_stored_name.clear();
    }
    store.save(&proj)?;

    // Compute silence cuts with 0.08s natural breath padding so speech never clips
    let mut cuts: Vec<(f64, f64)> = Vec::new();
    for s in &proj.p0.silences {
        if s.cut && s.duration > 0.22 {
            let cs = s.start + 0.08;
            let ce = s.end - 0.08;
            if ce - cs > 0.06 {
                cuts.push((cs, ce));
            }
        }
    }

    let spec_val = serde_json::json!({
        "source_version": root_ver,
        "cuts": cuts,
        "transcript": proj.p0.transcript,
        "subtitle_style": proj.p0.subtitle_style,
        "audio_mix": proj.p0.audio_mix,
        "zoom_fx": proj.p0.zoom_fx,
        "speed_ramps": proj.p0.speed_ramps,
    });

    let compiler_py = code_dir.join("p0_compiler.py");
    let spec_json = code_dir.join("p0_spec.json");
    let ass_file = code_dir.join("subtitles.ass");
    fs::write(&compiler_py, P0_COMPILER_PY)?;
    fs::write(&spec_json, serde_json::to_string_pretty(&spec_val)?)?;

    let target_version = store.next_version_num(&proj);
    let out_dir = store.version_dir(project_id, target_version)?;
    fs::create_dir_all(&out_dir)?;
    let out_mp4 = out_dir.join("render.mp4");
    let out_sb = out_dir.join("storyboard.png");

    let mut cmd = Command::new("python3");
    cmd.current_dir(&code_dir)
        .arg(&compiler_py)
        .arg("--source")
        .arg(&source_mp4)
        .arg("--assets")
        .arg(&assets_dir)
        .arg("--spec")
        .arg(&spec_json)
        .arg("--ass")
        .arg(&ass_file)
        .arg("--out")
        .arg(&out_mp4)
        .arg("--storyboard")
        .arg(&out_sb);
    if !cfg.prefer_nvenc {
        cmd.arg("--no-nvenc");
    }

    let out = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .context("Failed to invoke code/p0_compiler.py")?;

    if !out.status.success() {
        bail!(
            "P0 compiler failed:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout).trim(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }

    let sha = store
        .commit_code_truth(project_id, &format!("v{target_version} (P0): {label}"))
        .await
        .unwrap_or_default();

    store
        .finalize_new_version(
            cfg,
            project_id,
            target_version,
            root_ver,
            "p0:compiler",
            "deterministic",
            format!("v{target_version} · {label}"),
            label,
            proj.last_selection.clone(),
            sha,
            started.elapsed().as_millis() as u64,
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::parse_srt_to_transcript;

    #[test]
    fn parses_bilingual_srt_cleanly() {
        let srt = "1\n00:00:01,200 --> 00:00:03,500\n欢迎使用 Video Studio\nWelcome to Video Studio\n\n2\n00:00:04,000 --> 00:00:06,250\n单次编译零画质损失\n";
        let segs = parse_srt_to_transcript(srt);
        assert_eq!(segs.len(), 2);
        assert!((segs[0].start - 1.2).abs() < 1e-6);
        assert_eq!(segs[0].text, "欢迎使用 Video Studio");
        assert_eq!(segs[0].secondary_text, "Welcome to Video Studio");
        assert_eq!(segs[1].secondary_text, "");
    }
}
