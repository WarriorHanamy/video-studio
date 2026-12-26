use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoMetadata {
    pub duration_sec: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub nb_frames: u64,
    pub codec: String,
    pub pix_fmt: String,
    pub bitrate: u64,
    pub size_bytes: u64,
    pub has_audio: bool,
    pub audio_codec: String,
    pub faststart_ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilmstripMeta {
    pub count: usize,
    pub tile_width: u32,
    pub tile_height: u32,
    pub duration_sec: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyframeInfo {
    pub index: usize,
    pub time_sec: f64,
    pub reason: String, // "scene_cut" | "overview"
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SilenceSpan {
    pub start_sec: f64,
    pub end_sec: f64,
    pub duration_sec: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneAnalysis {
    pub metadata: VideoMetadata,
    pub scene_cuts_sec: Vec<f64>,
    pub keyframes: Vec<KeyframeInfo>,
    pub silences: Vec<SilenceSpan>,
}

fn parse_fraction(s: &str) -> f64 {
    if let Some((a, b)) = s.split_once('/') {
        let num: f64 = a.trim().parse().unwrap_or(0.0);
        let den: f64 = b.trim().parse().unwrap_or(1.0);
        if den > 0.0 {
            return num / den;
        }
    }
    s.trim().parse().unwrap_or(0.0)
}

pub fn check_faststart(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut buf = vec![0u8; 262_144];
    let n = f.read(&mut buf).unwrap_or(0);
    let head = &buf[..n];
    let moov = head.windows(4).position(|w| w == b"moov");
    let mdat = head.windows(4).position(|w| w == b"mdat");
    match (moov, mdat) {
        (Some(mo), Some(md)) => mo < md,
        (Some(_), None) => true,
        _ => false,
    }
}

pub async fn probe_video(ffprobe_bin: &str, path: &Path) -> Result<VideoMetadata> {
    if !path.exists() {
        bail!("Video file does not exist: {}", path.display());
    }
    let out = Command::new(ffprobe_bin)
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .with_context(|| format!("Failed to invoke ffprobe ({ffprobe_bin})"))?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("ffprobe failed on {}: {}", path.display(), err.trim());
    }

    let val: serde_json::Value =
        serde_json::from_slice(&out.stdout).context("Failed to parse ffprobe JSON")?;

    let streams = val
        .get("streams")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let vstream = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(|v| v.as_str()) == Some("video"))
        .ok_or_else(|| anyhow::anyhow!("No video stream found in {}", path.display()))?;

    let astream = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(|v| v.as_str()) == Some("audio"));

    let format = val.get("format").cloned().unwrap_or_default();

    let duration_sec = format
        .get("duration")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| {
            vstream
                .get("duration")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<f64>().ok())
        })
        .unwrap_or(0.0);

    let width = vstream.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    let height = vstream.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as u32;

    let fps_str = vstream
        .get("avg_frame_rate")
        .and_then(|v| v.as_str())
        .filter(|s| *s != "0/0")
        .or_else(|| vstream.get("r_frame_rate").and_then(|v| v.as_str()))
        .unwrap_or("30/1");
    let fps = parse_fraction(fps_str);

    let nb_frames = vstream
        .get("nb_frames")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_else(|| (duration_sec * fps).round() as u64);

    let codec = vstream
        .get("codec_name")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let pix_fmt = vstream
        .get("pix_fmt")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let bitrate = format
        .get("bit_rate")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let size_bytes = format
        .get("size")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| std::fs::metadata(path).ok().map(|m| m.len()))
        .unwrap_or(0);

    let has_audio = astream.is_some();
    let audio_codec = astream
        .and_then(|a| a.get("codec_name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    Ok(VideoMetadata {
        duration_sec,
        width,
        height,
        fps,
        nb_frames,
        codec,
        pix_fmt,
        bitrate,
        size_bytes,
        has_audio,
        audio_codec,
        faststart_ok: check_faststart(path),
    })
}

pub async fn detect_nvenc(ffmpeg_bin: &str) -> bool {
    let Ok(out) = Command::new(ffmpeg_bin)
        .args(["-hide_banner", "-encoders"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    if !text.contains("h264_nvenc") {
        return false;
    }
    let probe = Command::new(ffmpeg_bin)
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=256x256:d=0.1",
            "-c:v",
            "h264_nvenc",
            "-f",
            "null",
            "-",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
    matches!(probe, Ok(s) if s.success())
}

pub async fn generate_filmstrip(
    ffmpeg_bin: &str,
    video_path: &Path,
    duration_sec: f64,
    out_jpg: &Path,
    count: usize,
) -> Result<FilmstripMeta> {
    let count = count.clamp(4, 24);
    let safe_dur = duration_sec.max(0.2);
    let fps_expr = (count as f64) / safe_dur;
    let tile_w = 160u32;
    let tile_h = 90u32;
    let vf = format!(
        "fps={fps_expr:.6},scale={tile_w}:{tile_h}:force_original_aspect_ratio=decrease,pad={tile_w}:{tile_h}:(ow-iw)/2:(oh-ih)/2:color=0x07080a,tile={count}x1"
    );

    let out = Command::new(ffmpeg_bin)
        .args(["-y", "-v", "error", "-i"])
        .arg(video_path)
        .args(["-vf", &vf, "-frames:v", "1", "-q:v", "4"])
        .arg(out_jpg)
        .output()
        .await
        .context("Failed to run ffmpeg for filmstrip")?;

    if !out.status.success() {
        bail!(
            "ffmpeg filmstrip failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }

    Ok(FilmstripMeta {
        count,
        tile_width: tile_w,
        tile_height: tile_h,
        duration_sec,
    })
}

pub async fn extract_waveform_peaks(
    ffmpeg_bin: &str,
    video_path: &Path,
    has_audio: bool,
    bins: usize,
) -> Result<Vec<f32>> {
    if !has_audio {
        return Ok(Vec::new());
    }
    let bins = bins.clamp(32, 320);
    let out = Command::new(ffmpeg_bin)
        .args(["-v", "error", "-i"])
        .arg(video_path)
        .args(["-vn", "-ac", "1", "-ar", "8000", "-f", "s16le", "pipe:1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .context("Failed to run ffmpeg waveform extraction")?;

    if !out.status.success() || out.stdout.len() < 4 {
        return Ok(Vec::new());
    }

    let sample_count = out.stdout.len() / 2;
    let chunk_size = (sample_count / bins).max(1);
    let mut peaks = Vec::with_capacity(bins);
    let mut max_peak = 1.0f32;

    for b in 0..bins {
        let start = b * chunk_size;
        if start >= sample_count {
            peaks.push(0.0);
            continue;
        }
        let end = ((b + 1) * chunk_size).min(sample_count);
        let mut p = 0.0f32;
        for i in start..end {
            let lo = out.stdout[i * 2];
            let hi = out.stdout[i * 2 + 1];
            let s = i16::from_le_bytes([lo, hi]).unsigned_abs() as f32;
            if s > p {
                p = s;
            }
        }
        if p > max_peak {
            max_peak = p;
        }
        peaks.push(p);
    }

    for p in &mut peaks {
        *p = (*p / max_peak).clamp(0.0, 1.0);
    }
    Ok(peaks)
}

pub async fn capture_frame_png(
    ffmpeg_bin: &str,
    video_path: &Path,
    time_sec: f64,
    out_png: &Path,
) -> Result<()> {
    let ts = format!("{:.3}", time_sec.max(0.0));
    let out = Command::new(ffmpeg_bin)
        .args(["-y", "-v", "error", "-ss", &ts, "-i"])
        .arg(video_path)
        .args(["-frames:v", "1"])
        .arg(out_png)
        .output()
        .await
        .context("Failed to invoke ffmpeg for frame capture")?;

    if !out.status.success() {
        bail!(
            "ffmpeg capture frame failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn capture_box_crop_png(
    ffmpeg_bin: &str,
    video_path: &Path,
    time_sec: f64,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    out_png: &Path,
) -> Result<()> {
    let ts = format!("{:.3}", time_sec.max(0.0));
    let crop = format!("crop={w}:{h}:{x}:{y}");
    let out = Command::new(ffmpeg_bin)
        .args(["-y", "-v", "error", "-ss", &ts, "-i"])
        .arg(video_path)
        .args(["-vf", &crop, "-frames:v", "1"])
        .arg(out_png)
        .output()
        .await
        .context("Failed to invoke ffmpeg for box crop capture")?;

    if !out.status.success() {
        bail!(
            "ffmpeg capture box crop failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

pub async fn generate_storyboard(
    ffmpeg_bin: &str,
    video_path: &Path,
    duration_sec: f64,
    font_path: &str,
    out_png: &Path,
) -> Result<()> {
    let safe_dur = duration_sec.max(0.2);
    let fps_expr = 6.0 / safe_dur;
    let draw_ts = if !font_path.is_empty() && Path::new(font_path).exists() {
        format!(
            ",drawtext=fontfile='{}':text='%{{pts\\:hms}}':x=10:y=h-th-10:fontsize=20:fontcolor=white:box=1:boxcolor=black@0.75:boxborderw=5",
            font_path.replace(':', "\\:")
        )
    } else {
        String::new()
    };
    let vf = format!(
        "fps={fps_expr:.6},scale=480:-2{draw_ts},tile=3x2:padding=4:margin=4:color=0x07080a"
    );

    let out = Command::new(ffmpeg_bin)
        .args(["-y", "-v", "error", "-i"])
        .arg(video_path)
        .args(["-vf", &vf, "-frames:v", "1"])
        .arg(out_png)
        .output()
        .await
        .context("Failed to run ffmpeg for storyboard")?;

    if !out.status.success() {
        bail!(
            "ffmpeg storyboard failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Structural analysis of a raw MP4 for Astra Code-as-Truth reverse recovery:
/// detects scene cuts, audio silence spans, and extracts crisp inspection keyframes.
pub async fn analyze_mp4_structure(
    ffmpeg_bin: &str,
    ffprobe_bin: &str,
    video_path: &Path,
    analysis_dir: &Path,
) -> Result<SceneAnalysis> {
    let meta = probe_video(ffprobe_bin, video_path).await?;
    let kf_dir = analysis_dir.join("keyframes");
    fs::create_dir_all(&kf_dir)?;

    // 1. Detect scene transitions via ffmpeg showinfo
    let mut scene_cuts = Vec::new();
    if let Ok(out) = Command::new(ffmpeg_bin)
        .args(["-i"])
        .arg(video_path)
        .args(["-vf", "select='gt(scene,0.28)',showinfo", "-f", "null", "-"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
    {
        let stderr = String::from_utf8_lossy(&out.stderr);
        for line in stderr.lines() {
            if let Some(pos) = line.find("pts_time:") {
                let rest = &line[pos + 9..];
                let num_str = rest.split_whitespace().next().unwrap_or("");
                if let Ok(t) = num_str.parse::<f64>()
                    && scene_cuts
                        .last()
                        .map(|&prev: &f64| (t - prev).abs() > 0.8)
                        .unwrap_or(true)
                {
                    scene_cuts.push((t * 1000.0).round() / 1000.0);
                    if scene_cuts.len() >= 12 {
                        break;
                    }
                }
            }
        }
    }

    // 2. Detect silence spans if audio exists
    let mut silences = Vec::new();
    if meta.has_audio
        && let Ok(out) = Command::new(ffmpeg_bin)
            .args(["-i"])
            .arg(video_path)
            .args(["-af", "silencedetect=noise=-35dB:d=0.6", "-f", "null", "-"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .await
    {
        let stderr = String::from_utf8_lossy(&out.stderr);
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
                    silences.push(SilenceSpan {
                        start_sec: (st * 1000.0).round() / 1000.0,
                        end_sec: (en * 1000.0).round() / 1000.0,
                        duration_sec: ((en - st).max(0.0) * 1000.0).round() / 1000.0,
                    });
                }
            }
        }
    }

    // 3. Extract 6 evenly-spaced overview frames + up to 4 scene-cut frames for Astra visual inspection
    let dur = meta.duration_sec.max(0.2);
    let mut sample_points: Vec<(f64, &str)> = (0..6)
        .map(|i| {
            let frac = (i as f64 + 0.5) / 6.0;
            (((dur * frac) * 1000.0).round() / 1000.0, "overview")
        })
        .collect();
    for &cut in scene_cuts.iter().take(4) {
        if sample_points.iter().all(|(t, _)| (t - cut).abs() > 0.7) {
            sample_points.push((cut, "scene_cut"));
        }
    }
    sample_points.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut keyframes = Vec::new();
    for (idx, (t, reason)) in sample_points.into_iter().enumerate() {
        let fname = format!("kf_{:02}_{:.2}s_{}.png", idx + 1, t, reason);
        let out_png = kf_dir.join(&fname);
        if capture_frame_png(ffmpeg_bin, video_path, t, &out_png)
            .await
            .is_ok()
        {
            keyframes.push(KeyframeInfo {
                index: idx + 1,
                time_sec: t,
                reason: reason.to_string(),
                path: out_png.to_string_lossy().to_string(),
            });
        }
    }

    let analysis = SceneAnalysis {
        metadata: meta,
        scene_cuts_sec: scene_cuts,
        keyframes,
        silences,
    };
    fs::write(
        analysis_dir.join("probe_report.json"),
        serde_json::to_string_pretty(&analysis)?,
    )?;
    Ok(analysis)
}

#[cfg(test)]
mod tests {
    use super::parse_fraction;

    #[test]
    fn fraction_parsing_works() {
        assert!((parse_fraction("20/1") - 20.0).abs() < 1e-6);
        assert!((parse_fraction("30000/1001") - 29.97002997).abs() < 1e-4);
        assert!((parse_fraction("25") - 25.0).abs() < 1e-6);
    }
}
