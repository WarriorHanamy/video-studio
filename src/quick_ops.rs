use crate::config::AppConfig;
use crate::media::{VideoMetadata, detect_nvenc};
use crate::project::{EditAnchor, NormBox};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::fs;
use std::path::Path;
use tokio::process::Command;

#[derive(Debug, Clone, Deserialize)]
pub struct QuickOpRequest {
    pub project_id: String,
    pub base_version: u32,
    /// "trim_extract" | "delete_segment" | "speed_segment" | "blur_box" | "crop_box" | "mute_segment"
    pub op: String,
    pub anchor: EditAnchor,
    #[serde(default)]
    pub speed: Option<f64>,
    #[serde(default)]
    pub blur_strength: Option<u32>,
}

fn encoder_args(use_nvenc: bool) -> Vec<String> {
    if use_nvenc {
        vec![
            "-c:v".into(),
            "h264_nvenc".into(),
            "-preset".into(),
            "p4".into(),
            "-cq".into(),
            "21".into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
            "-movflags".into(),
            "+faststart".into(),
        ]
    } else {
        vec![
            "-c:v".into(),
            "libx264".into(),
            "-preset".into(),
            "fast".into(),
            "-crf".into(),
            "20".into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
            "-movflags".into(),
            "+faststart".into(),
        ]
    }
}

fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

fn build_atempo_chain(speed: f64) -> String {
    let mut parts = Vec::new();
    let mut rem = speed.clamp(0.25, 4.0);
    while rem > 2.0 {
        parts.push("atempo=2.0".to_string());
        rem /= 2.0;
    }
    while rem < 0.5 {
        parts.push("atempo=0.5".to_string());
        rem /= 0.5;
    }
    parts.push(format!("atempo={rem:.4}"));
    parts.join(",")
}

pub async fn run_quick_op(
    cfg: &AppConfig,
    input_path: &Path,
    meta: &VideoMetadata,
    out_dir: &Path,
    req: &QuickOpRequest,
) -> Result<String> {
    fs::create_dir_all(out_dir)?;
    let out_mp4 = out_dir.join("render.mp4");
    let use_nvenc = cfg.prefer_nvenc && detect_nvenc(&cfg.ffmpeg_bin).await;
    let enc = encoder_args(use_nvenc);

    let dur = meta.duration_sec.max(0.1);
    let s = req.anchor.start_sec.clamp(0.0, dur);
    let e = req.anchor.end_sec.clamp(s, dur);
    if (e - s) < 0.05 && req.op != "crop_box" {
        bail!("Selected segment is too short ({s:.2}s -> {e:.2}s)");
    }

    let mut args: Vec<String> = vec!["-y".into(), "-v".into(), "error".into()];
    let label: String;

    match req.op.as_str() {
        "trim_extract" => {
            label = format!("精准裁剪 {s:.2}s–{e:.2}s");
            args.extend([
                "-ss".into(),
                format!("{s:.3}"),
                "-to".into(),
                format!("{e:.3}"),
                "-i".into(),
                input_path.to_string_lossy().to_string(),
            ]);
            args.extend(enc);
            if meta.has_audio {
                args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()]);
            }
            args.push(out_mp4.to_string_lossy().to_string());
        }
        "delete_segment" => {
            if s <= 0.05 && e >= dur - 0.05 {
                bail!("Cannot delete the entire video.");
            }
            label = format!("删去片段 {s:.2}s–{e:.2}s");
            args.extend(["-i".into(), input_path.to_string_lossy().to_string()]);
            let mut f = String::new();
            let mut segs = 0usize;
            let mut v_concat = String::new();
            let mut a_concat = String::new();
            if s > 0.05 {
                f.push_str(&format!(
                    "[0:v]trim=start=0:end={s:.3},setpts=PTS-STARTPTS[v0];"
                ));
                v_concat.push_str("[v0]");
                if meta.has_audio {
                    f.push_str(&format!(
                        "[0:a]atrim=start=0:end={s:.3},asetpts=PTS-STARTPTS[a0];"
                    ));
                    a_concat.push_str("[a0]");
                }
                segs += 1;
            }
            if e < dur - 0.05 {
                f.push_str(&format!(
                    "[0:v]trim=start={e:.3},setpts=PTS-STARTPTS[v{segs}];"
                ));
                v_concat.push_str(&format!("[v{segs}]"));
                if meta.has_audio {
                    f.push_str(&format!(
                        "[0:a]atrim=start={e:.3},asetpts=PTS-STARTPTS[a{segs}];"
                    ));
                    a_concat.push_str(&format!("[a{segs}]"));
                }
                segs += 1;
            }
            if meta.has_audio {
                f.push_str(&format!(
                    "{v_concat}concat=n={segs}:v=1:a=0[vout];{a_concat}concat=n={segs}:v=0:a=1[aout]"
                ));
                args.extend([
                    "-filter_complex".into(),
                    f,
                    "-map".into(),
                    "[vout]".into(),
                    "-map".into(),
                    "[aout]".into(),
                ]);
                args.extend(enc);
                args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()]);
            } else {
                f.push_str(&format!("{v_concat}concat=n={segs}:v=1:a=0[vout]"));
                args.extend(["-filter_complex".into(), f, "-map".into(), "[vout]".into()]);
                args.extend(enc);
            }
            args.push(out_mp4.to_string_lossy().to_string());
        }
        "speed_segment" => {
            let spd = req.speed.unwrap_or(1.5).clamp(0.25, 4.0);
            let pts_mul = 1.0 / spd;
            let atempo = build_atempo_chain(spd);
            label = format!("选段 {s:.2}s–{e:.2}s 变速 {spd:.2}×");
            args.extend(["-i".into(), input_path.to_string_lossy().to_string()]);
            let mut f = String::new();
            let mut segs = 0usize;
            let mut v_concat = String::new();
            let mut a_concat = String::new();
            if s > 0.05 {
                f.push_str(&format!(
                    "[0:v]trim=start=0:end={s:.3},setpts=PTS-STARTPTS[v{segs}];"
                ));
                v_concat.push_str(&format!("[v{segs}]"));
                if meta.has_audio {
                    f.push_str(&format!(
                        "[0:a]atrim=start=0:end={s:.3},asetpts=PTS-STARTPTS[a{segs}];"
                    ));
                    a_concat.push_str(&format!("[a{segs}]"));
                }
                segs += 1;
            }
            f.push_str(&format!(
                "[0:v]trim=start={s:.3}:end={e:.3},setpts={pts_mul:.5}*(PTS-STARTPTS)[v{segs}];"
            ));
            v_concat.push_str(&format!("[v{segs}]"));
            if meta.has_audio {
                f.push_str(&format!(
                    "[0:a]atrim=start={s:.3}:end={e:.3},asetpts=PTS-STARTPTS,{atempo}[a{segs}];"
                ));
                a_concat.push_str(&format!("[a{segs}]"));
            }
            segs += 1;
            if e < dur - 0.05 {
                f.push_str(&format!(
                    "[0:v]trim=start={e:.3},setpts=PTS-STARTPTS[v{segs}];"
                ));
                v_concat.push_str(&format!("[v{segs}]"));
                if meta.has_audio {
                    f.push_str(&format!(
                        "[0:a]atrim=start={e:.3},asetpts=PTS-STARTPTS[a{segs}];"
                    ));
                    a_concat.push_str(&format!("[a{segs}]"));
                }
                segs += 1;
            }
            if meta.has_audio {
                f.push_str(&format!(
                    "{v_concat}concat=n={segs}:v=1:a=0[vout];{a_concat}concat=n={segs}:v=0:a=1[aout]"
                ));
                args.extend([
                    "-filter_complex".into(),
                    f,
                    "-map".into(),
                    "[vout]".into(),
                    "-map".into(),
                    "[aout]".into(),
                ]);
                args.extend(enc);
                args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()]);
            } else {
                f.push_str(&format!("{v_concat}concat=n={segs}:v=1:a=0[vout]"));
                args.extend(["-filter_complex".into(), f, "-map".into(), "[vout]".into()]);
                args.extend(enc);
            }
            args.push(out_mp4.to_string_lossy().to_string());
        }
        "blur_box" => {
            let nb: &NormBox = req
                .anchor
                .norm_box
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("请在视频画面上框选要模糊/打码的区域"))?;
            let px = nb.to_pixels(meta.width, meta.height);
            let max_luma_r = (px.w.min(px.h) / 2).saturating_sub(1).max(1);
            let luma_r = req.blur_strength.unwrap_or(18).clamp(2, 40).min(max_luma_r);
            let max_chroma_r = (px.w.min(px.h) / 4).saturating_sub(1).max(1);
            let chroma_r = (luma_r / 2).max(1).min(max_chroma_r);
            label = format!(
                "局部打码 ({}×{}@{},{}) {s:.2}s–{e:.2}s",
                px.w, px.h, px.x, px.y
            );
            let fc = format!(
                "[0:v]split=2[base][tmp];[tmp]crop={}:{}:{}:{},boxblur={}:2:{}:2[blurred];[base][blurred]overlay={}:{}:enable='between(t,{:.3},{:.3})'[vout]",
                px.w, px.h, px.x, px.y, luma_r, chroma_r, px.x, px.y, s, e
            );
            args.extend([
                "-i".into(),
                input_path.to_string_lossy().to_string(),
                "-filter_complex".into(),
                fc,
                "-map".into(),
                "[vout]".into(),
            ]);
            if meta.has_audio {
                args.extend(["-map".into(), "0:a?".into(), "-c:a".into(), "copy".into()]);
            }
            args.extend(enc);
            args.push(out_mp4.to_string_lossy().to_string());
        }
        "crop_box" => {
            let nb: &NormBox = req
                .anchor
                .norm_box
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("请在视频画面上框选要裁切的画面区域"))?;
            let px = nb.to_pixels(meta.width, meta.height);
            label = format!("空间裁切 {}×{} @({},{})", px.w, px.h, px.x, px.y);
            if req.anchor.scope == "extract_selected" && (e - s) >= 0.05 {
                args.extend([
                    "-ss".into(),
                    format!("{s:.3}"),
                    "-to".into(),
                    format!("{e:.3}"),
                ]);
            }
            args.extend([
                "-i".into(),
                input_path.to_string_lossy().to_string(),
                "-vf".into(),
                format!("crop={}:{}:{}:{}", px.w, px.h, px.x, px.y),
            ]);
            args.extend(enc);
            if meta.has_audio {
                args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()]);
            }
            args.push(out_mp4.to_string_lossy().to_string());
        }
        "mute_segment" => {
            if !meta.has_audio {
                bail!("当前视频不含音轨，无需静音。");
            }
            label = format!("选段静音 {s:.2}s–{e:.2}s");
            args.extend([
                "-i".into(),
                input_path.to_string_lossy().to_string(),
                "-c:v".into(),
                "copy".into(),
                "-af".into(),
                format!("volume=enable='between(t,{s:.3},{e:.3})':volume=0"),
                "-c:a".into(),
                "aac".into(),
                "-b:a".into(),
                "192k".into(),
                "-movflags".into(),
                "+faststart".into(),
                out_mp4.to_string_lossy().to_string(),
            ]);
        }
        other => bail!("Unsupported quick op: {other}"),
    }

    // Write reproducible cut.sh
    let mut script = String::from("#!/usr/bin/env bash\nset -euo pipefail\n");
    script.push_str(&shell_escape(&cfg.ffmpeg_bin));
    for a in &args {
        script.push(' ');
        script.push_str(&shell_escape(a));
    }
    script.push('\n');
    let script_path = out_dir.join("cut.sh");
    fs::write(&script_path, &script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755));
    }

    let out = Command::new(&cfg.ffmpeg_bin)
        .args(&args)
        .output()
        .await
        .context("Failed to execute ffmpeg quick op")?;

    if !out.status.success() {
        bail!(
            "ffmpeg failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }

    Ok(label)
}
