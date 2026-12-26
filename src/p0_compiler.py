#!/usr/bin/env python3
"""Video Studio P0 Code-as-Truth Single-Pass Compiler.

Deterministically compiles all 4 P0 NLE capabilities in ONE FFmpeg pass from the source video:
  1. Transcript deletion & silence jump-cuts (kept segments)
  2. Word-level karaoke & bilingual ASS subtitles (remapped across cuts & speed ramps)
  3. Eased smoothstep zoom/pan anchored to NormBox (4x supersampled zero-jitter crop) & speed ramps
  4. EBU R128 loudnorm (-14 LUFS) & vocal sidechaincompress auto-ducking with Media Bin BGM
"""
import argparse
import json
import math
import subprocess
import sys
from pathlib import Path


def probe_media(path: Path) -> dict:
    cmd = [
        "ffprobe",
        "-v",
        "error",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
        str(path),
    ]
    out = subprocess.check_output(cmd, text=True)
    data = json.loads(out)
    vstream = next(s for s in data["streams"] if s.get("codec_type") == "video")
    astream = next((s for s in data["streams"] if s.get("codec_type") == "audio"), None)
    fps_raw = vstream.get("avg_frame_rate") or vstream.get("r_frame_rate") or "30/1"
    if "/" in fps_raw and fps_raw != "0/0":
        a, b = fps_raw.split("/", 1)
        fps = float(a) / max(1.0, float(b))
    else:
        fps = float(fps_raw or 30.0)
    dur = float(data.get("format", {}).get("duration") or vstream.get("duration") or 0.0)
    return {
        "width": int(vstream["width"]),
        "height": int(vstream["height"]),
        "fps": fps if fps > 0 else 30.0,
        "duration": dur,
        "has_audio": astream is not None,
    }


def merge_intervals(intervals, lo=0.0, hi=1e9):
    cleaned = []
    for s, e in intervals:
        s = max(lo, min(hi, float(s)))
        e = max(lo, min(hi, float(e)))
        if e - s > 0.02:
            cleaned.append((s, e))
    cleaned.sort()
    merged = []
    for s, e in cleaned:
        if merged and s <= merged[-1][1] + 0.02:
            merged[-1] = (merged[-1][0], max(merged[-1][1], e))
        else:
            merged.append((s, e))
    return merged


def subtract_intervals(duration, cuts):
    kept = []
    cur = 0.0
    for cs, ce in merge_intervals(cuts, 0.0, duration):
        if cs - cur > 0.04:
            kept.append((cur, cs))
        cur = max(cur, ce)
    if duration - cur > 0.04:
        kept.append((cur, duration))
    return kept or [(0.0, duration)]


def expand_speed_ramps(ramps, duration):
    """Expand declarative speed ramps (constant or bullet_time curve) into piecewise speed spans."""
    spans = []
    for r in ramps or []:
        s = max(0.0, min(duration, float(r.get("start", 0.0))))
        e = max(0.0, min(duration, float(r.get("end", 0.0))))
        if e - s < 0.08:
            continue
        spd = max(0.25, min(4.0, float(r.get("speed", 1.0))))
        mode = (r.get("mode") or "constant").strip().lower()
        if mode == "bullet_time" and (e - s) >= 0.6:
            # 5-stage smooth ramp: 1.0 -> mid -> target -> mid -> 1.0
            d = e - s
            mid = 1.0 + (spd - 1.0) * 0.45
            edges = [s, s + d * 0.16, s + d * 0.30, s + d * 0.70, s + d * 0.84, e]
            speeds = [1.0, mid, spd, mid, 1.0]
            for i in range(5):
                if edges[i + 1] - edges[i] > 0.03:
                    spans.append((edges[i], edges[i + 1], speeds[i]))
        else:
            spans.append((s, e, spd))
    spans.sort(key=lambda x: x[0])
    return spans


def build_timeline_pieces(duration, cuts, ramps):
    kept = subtract_intervals(duration, cuts)
    ramp_spans = expand_speed_ramps(ramps, duration)
    pieces = []
    for ks, ke in kept:
        pts = {ks, ke}
        for rs, re, _ in ramp_spans:
            if ks < rs < ke:
                pts.add(rs)
            if ks < re < ke:
                pts.add(re)
        sorted_pts = sorted(pts)
        for i in range(len(sorted_pts) - 1):
            a, b = sorted_pts[i], sorted_pts[i + 1]
            if b - a < 0.03:
                continue
            mid_t = 0.5 * (a + b)
            spd = 1.0
            for rs, re, rspd in ramp_spans:
                if rs <= mid_t <= re:
                    spd = rspd
                    break
            pieces.append((a, b, spd))
    return pieces or [(0.0, duration, 1.0)]


class TimelineMapper:
    """Maps original source timestamps onto the post-cut / post-speed-ramp output timeline."""

    def __init__(self, pieces):
        self.segments = []
        out_cursor = 0.0
        for s, e, spd in pieces:
            out_dur = (e - s) / spd
            self.segments.append((s, e, spd, out_cursor, out_cursor + out_dur))
            out_cursor += out_dur
        self.out_duration = out_cursor

    def map_point(self, t_src: float) -> float:
        for s, e, spd, os_, oe in self.segments:
            if t_src <= s:
                return os_
            if s <= t_src <= e:
                return os_ + (t_src - s) / spd
        return self.out_duration

    def map_interval(self, a: float, b: float):
        if b <= a:
            return None
        mapped_start = None
        mapped_end = None
        for s, e, spd, os_, oe in self.segments:
            ov_s = max(a, s)
            ov_e = min(b, e)
            if ov_e - ov_s > 0.01:
                m0 = os_ + (ov_s - s) / spd
                m1 = os_ + (ov_e - s) / spd
                if mapped_start is None:
                    mapped_start = m0
                mapped_end = m1
        if mapped_start is None or mapped_end is None or mapped_end - mapped_start < 0.03:
            return None
        return (mapped_start, mapped_end)


def fmt_ass_time(sec: float) -> str:
    sec = max(0.0, float(sec))
    h = int(sec // 3600)
    m = int((sec % 3600) // 60)
    s = int(sec % 60)
    cs = int(round((sec - math.floor(sec)) * 100))
    if cs >= 100:
        cs = 0
        s += 1
    return f"{h}:{m:02d}:{s:02d}.{cs:02d}"


def esc_ass_text(s: str) -> str:
    return (s or "").replace("\\", "\\\\").replace("{", "\\{").replace("}", "\\}").replace("\n", "\\N")


def write_ass_file(ass_path: Path, width: int, height: int, transcript: list, style_cfg: dict, mapper: TimelineMapper) -> bool:
    if not style_cfg.get("enabled", True):
        return False
    preset = (style_cfg.get("preset") or "cinema_bilingual").strip().lower()
    font_name = style_cfg.get("font_name") or "Noto Sans CJK SC"
    font_size = int(style_cfg.get("font_size") or max(28, round(height * 0.052)))
    sec_size = max(18, round(font_size * 0.68))
    margin_v = int(style_cfg.get("margin_v") or round(height * 0.065))
    show_secondary = bool(style_cfg.get("show_secondary", True))

    # ASS colours are &HAABBGGRR
    presets = {
        "cinema_bilingual": {
            "primary": "&H00FFFFFF",
            "secondary": "&H0022D3EE",
            "outline": "&H00080A0E",
            "back": "&H8807080A",
            "border_style": 1,
            "outline_w": 2.4,
            "shadow": 1.6,
            "bold": -1,
        },
        "karaoke_pop": {
            "primary": "&H0022EEFF",   # Active highlighted gold-cyan
            "secondary": "&H00FFFFFF", # Before spoken: crisp white
            "outline": "&H00120B05",
            "back": "&H80000000",
            "border_style": 1,
            "outline_w": 3.0,
            "shadow": 2.0,
            "bold": -1,
        },
        "editorial_box": {
            "primary": "&H00F8FAFC",
            "secondary": "&H0022D3EE",
            "outline": "&H7007080A",
            "back": "&H7007080A",
            "border_style": 3,
            "outline_w": 8.0,
            "shadow": 0.0,
            "bold": -1,
        },
        "minimal_clean": {
            "primary": "&H00FFFFFF",
            "secondary": "&H00CBD5E1",
            "outline": "&H40000000",
            "back": "&H00000000",
            "border_style": 1,
            "outline_w": 1.5,
            "shadow": 1.8,
            "bold": 0,
        },
    }
    p = presets.get(preset, presets["cinema_bilingual"])

    lines = [
        "[Script Info]",
        "ScriptType: v4.00+",
        f"PlayResX: {width}",
        f"PlayResY: {height}",
        "WrapStyle: 2",
        "ScaledBorderAndShadow: yes",
        "",
        "[V4+ Styles]",
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding",
        f"Style: Default,{font_name},{font_size},{p['primary']},{p['secondary']},{p['outline']},{p['back']},{p['bold']},0,0,0,100,100,0.4,0,{p['border_style']},{p['outline_w']},{p['shadow']},2,36,36,{margin_v},1",
        f"Style: Secondary,{font_name},{sec_size},&H00E2E8F0,&H00E2E8F0,{p['outline']},{p['back']},0,0,0,0,100,100,0.3,0,{p['border_style']},{max(1.2, p['outline_w']*0.75):.1f},{p['shadow']},2,36,36,{max(8, margin_v - sec_size - 6)},1",
        "",
        "[Events]",
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text",
    ]

    emitted = 0
    for seg in transcript or []:
        if seg.get("deleted"):
            continue
        mapped = mapper.map_interval(float(seg.get("start", 0.0)), float(seg.get("end", 0.0)))
        if not mapped:
            continue
        m_start, m_end = mapped
        primary_txt = (seg.get("text") or "").strip()
        secondary_txt = (seg.get("secondary_text") or "").strip()
        if not primary_txt:
            continue

        words = seg.get("words") or []
        if preset == "karaoke_pop" and words:
            k_parts = []
            for w in words:
                wm = mapper.map_interval(float(w.get("start", 0.0)), float(w.get("end", 0.0)))
                if not wm:
                    continue
                cs = max(4, int(round((wm[1] - wm[0]) * 100)))
                k_parts.append(f"{{\\kf{cs}}}{esc_ass_text(w.get('text', ''))}")
            body = "".join(k_parts) if k_parts else esc_ass_text(primary_txt)
        else:
            body = esc_ass_text(primary_txt)

        if show_secondary and secondary_txt:
            body = f"{body}\\N{{\\fs{sec_size}\\c&H00D8F3FF&}}{esc_ass_text(secondary_txt)}"

        lines.append(f"Dialogue: 0,{fmt_ass_time(m_start)},{fmt_ass_time(m_end)},Default,,0,0,0,,{body}")
        emitted += 1

    if emitted == 0:
        return False
    ass_path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return True


def atempo_chain(speed: float) -> str:
    """Decompose any speed factor into valid FFmpeg atempo stages in [0.5, 2.0]."""
    stages = []
    rem = max(0.25, min(4.0, float(speed)))
    while rem > 2.0:
        stages.append("atempo=2.0")
        rem /= 2.0
    while rem < 0.5:
        stages.append("atempo=0.5")
        rem /= 0.5
    if abs(rem - 1.0) > 1e-3:
        stages.append(f"atempo={rem:.6f}")
    return ",".join(stages) if stages else "anull"


def build_zoom_expr(zoom_fx: list, mapper: TimelineMapper, fps: float) -> tuple[str, str, str] | None:
    """Builds smoothstep eased zoom z(t) and center (cx, cy) expressions using zoompan frame index `in`."""
    active = []
    for fx in zoom_fx or []:
        mapped = mapper.map_interval(float(fx.get("start", 0.0)), float(fx.get("end", 0.0)))
        if not mapped:
            continue
        t0, t1 = mapped
        scale = max(1.05, min(3.5, float(fx.get("scale", 1.6))))
        cx = max(0.05, min(0.95, float(fx.get("cx", 0.5))))
        cy = max(0.05, min(0.95, float(fx.get("cy", 0.5))))
        ramp = min(float(fx.get("ramp_sec", 0.55)), max(0.12, (t1 - t0) * 0.35))
        active.append((t0, t1, scale, cx, cy, ramp))
    if not active:
        return None

    # In zoompan, `in` is the 0-based input frame index -> t_sec = in / fps
    t_var = f"(in/{fps:.4f})"
    z_terms = ["1"]
    cx_expr = "0.5"
    cy_expr = "0.5"
    for t0, t1, scale, cx, cy, r in active:
        u_in = f"clip(({t_var}-{t0:.4f})/{r:.4f},0,1)"
        u_out = f"clip(({t1:.4f}-{t_var})/{r:.4f},0,1)"
        e_in = f"({u_in}*{u_in}*(3-2*{u_in}))"
        e_out = f"({u_out}*{u_out}*(3-2*{u_out}))"
        env = f"min({e_in},{e_out})"
        z_terms.append(f"({scale - 1.0:.4f}*{env})")
        cx_expr = f"if(between({t_var},{t0:.4f},{t1:.4f}),{cx:.4f},{cx_expr})"
        cy_expr = f"if(between({t_var},{t0:.4f},{t1:.4f}),{cy:.4f},{cy_expr})"

    return ("+".join(z_terms), cx_expr, cy_expr)


def esc_filter_path(p: Path) -> str:
    return str(p).replace("\\", "\\\\").replace(":", "\\:").replace("'", "\\'")


def run_ffmpeg_encode(cmd_base: list, out_mp4: Path, prefer_nvenc: bool):
    if prefer_nvenc:
        nv = cmd_base + [
            "-c:v", "h264_nvenc", "-preset", "p4", "-cq", "19",
            "-pix_fmt", "yuv420p", "-movflags", "+faststart", str(out_mp4),
        ]
        r = subprocess.run(nv, capture_output=True, text=True)
        if r.returncode == 0 and out_mp4.is_file():
            return "h264_nvenc"
        print(f"[p0_compiler] h264_nvenc failed, falling back to libx264: {r.stderr[-300:]}", file=sys.stderr)

    cpu = cmd_base + [
        "-c:v", "libx264", "-preset", "fast", "-crf", "19",
        "-pix_fmt", "yuv420p", "-movflags", "+faststart", str(out_mp4),
    ]
    r = subprocess.run(cpu, capture_output=True, text=True)
    if r.returncode != 0:
        raise RuntimeError(f"FFmpeg P0 compile failed:\n{r.stderr}")
    return "libx264"


def main():
    ap = argparse.ArgumentParser(description="Video Studio P0 Single-Pass Code-as-Truth Compiler")
    ap.add_argument("--source", required=True)
    ap.add_argument("--assets", required=True)
    ap.add_argument("--spec", required=True)
    ap.add_argument("--ass", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--storyboard", default="")
    ap.add_argument("--no-nvenc", action="store_true")
    args = ap.parse_args()

    source = Path(args.source)
    assets_dir = Path(args.assets)
    spec = json.loads(Path(args.spec).read_text(encoding="utf-8"))
    ass_path = Path(args.ass)
    out_mp4 = Path(args.out)
    out_mp4.parent.mkdir(parents=True, exist_ok=True)

    meta = probe_media(source)
    width, height, dur, has_audio = meta["width"], meta["height"], meta["duration"], meta["has_audio"]

    # 1. Compute kept timeline pieces (cuts + speed ramps)
    cuts = list(spec.get("cuts") or [])
    for seg in spec.get("transcript") or []:
        if seg.get("deleted"):
            cuts.append((float(seg["start"]), float(seg["end"])))
    pieces = build_timeline_pieces(dur, cuts, spec.get("speed_ramps") or [])
    mapper = TimelineMapper(pieces)

    # 2. Generate remapped ASS subtitles if transcript exists & subtitles enabled
    has_ass = write_ass_file(
        ass_path, width, height, spec.get("transcript") or [], spec.get("subtitle_style") or {}, mapper
    )

    # 3. Resolve optional BGM from Media Bin
    audio_mix = spec.get("audio_mix") or {}
    bgm_file = None
    bgm_name = (audio_mix.get("bgm_stored_name") or "").strip()
    if bgm_name:
        cand = assets_dir / bgm_name
        if cand.is_file():
            bgm_file = cand

    inputs = ["-i", str(source)]
    if bgm_file is not None:
        inputs += ["-stream_loop", "-1", "-i", str(bgm_file)]

    fc = []
    # Build video & primary audio trim/speed concat chain
    n = len(pieces)
    v_labels = []
    a_labels = []
    for idx, (s, e, spd) in enumerate(pieces):
        v_lab = f"v{idx}"
        fc.append(f"[0:v]trim=start={s:.4f}:end={e:.4f},setpts=(PTS-STARTPTS)/{spd:.6f}[{v_lab}]")
        v_labels.append(f"[{v_lab}]")
        if has_audio:
            a_lab = f"a{idx}"
            fc.append(f"[0:a]atrim=start={s:.4f}:end={e:.4f},asetpts=PTS-STARTPTS,{atempo_chain(spd)}[{a_lab}]")
            a_labels.append(f"[{a_lab}]")

    if n == 1:
        cur_v = "v0"
        cur_a = "a0" if has_audio else None
    else:
        if has_audio:
            pairs = "".join(f"{v_labels[i]}{a_labels[i]}" for i in range(n))
            fc.append(f"{pairs}concat=n={n}:v=1:a=1[vcat][acat]")
            cur_v, cur_a = "vcat", "acat"
        else:
            fc.append(f"{''.join(v_labels)}concat=n={n}:v=1:a=0[vcat]")
            cur_v, cur_a = "vcat", None

    # 4. Eased Smoothstep Zoom/Pan anchored to NormBox (2x supersampled zero-jitter zoompan)
    zoom_expr = build_zoom_expr(spec.get("zoom_fx") or [], mapper, meta["fps"])
    if zoom_expr:
        z_str, cx_str, cy_str = zoom_expr
        fc.append(
            f"[{cur_v}]scale=iw*2:ih*2:flags=bicubic,"
            f"zoompan=z='{z_str}':"
            f"x='clip(({cx_str})*iw-(iw/zoom)/2,0,iw-iw/zoom)':"
            f"y='clip(({cy_str})*ih-(ih/zoom)/2,0,ih-ih/zoom)':"
            f"d=1:s={width}x{height}:fps={meta['fps']:.4f}[vzoom]"
        )
        cur_v = "vzoom"

    # 5. Burn remapped ASS subtitles (bilingual / word-level karaoke)
    if has_ass:
        fc.append(f"[{cur_v}]ass='{esc_filter_path(ass_path)}'[vsub]")
        cur_v = "vsub"

    # Ensure constant output pixel format
    fc.append(f"[{cur_v}]format=yuv420p[vout]")

    # 6. Audio Mixing: Vocal Auto-Ducking (sidechaincompress) + Loudnorm (-14 LUFS)
    out_dur = max(0.2, mapper.out_duration)
    bgm_vol = max(0.02, min(1.5, float(audio_mix.get("bgm_volume", 0.30))))
    fade_in = max(0.0, min(out_dur * 0.4, float(audio_mix.get("bgm_fade_in", 0.8))))
    fade_out = max(0.0, min(out_dur * 0.4, float(audio_mix.get("bgm_fade_out", 1.2))))
    auto_duck = bool(audio_mix.get("auto_ducking", True))
    loudnorm_on = bool(audio_mix.get("loudnorm_enabled", False))
    target_lufs = float(audio_mix.get("target_lufs", -14.0))

    final_a = None
    if bgm_file is not None:
        fade_parts = [f"atrim=0:{out_dur:.4f}", "asetpts=PTS-STARTPTS", f"volume={bgm_vol:.4f}"]
        if fade_in > 0.05:
            fade_parts.append(f"afade=t=in:st=0:d={fade_in:.3f}")
        if fade_out > 0.05:
            fade_parts.append(f"afade=t=out:st={max(0.0, out_dur - fade_out):.3f}:d={fade_out:.3f}")
        fc.append(f"[1:a]{','.join(fade_parts)}[bgm_base]")

        if cur_a is not None:
            if auto_duck:
                fc.append(f"[{cur_a}]asplit=2[v_main][v_key]")
                fc.append("[bgm_base][v_key]sidechaincompress=threshold=0.025:ratio=6:attack=35:release=320:makeup=1[bgm_duck]")
                fc.append("[v_main][bgm_duck]amix=inputs=2:duration=first:dropout_transition=2:normalize=0[amix_raw]")
            else:
                fc.append(f"[{cur_a}][bgm_base]amix=inputs=2:duration=first:dropout_transition=2:normalize=0[amix_raw]")
            final_a = "amix_raw"
        else:
            final_a = "bgm_base"
    elif cur_a is not None:
        final_a = cur_a

    if final_a is not None:
        if loudnorm_on:
            fc.append(f"[{final_a}]loudnorm=I={target_lufs:.1f}:TP=-1.5:LRA=11[aout]")
        else:
            fc.append(f"[{final_a}]anull[aout]")

    cmd_base = ["ffmpeg", "-y", "-v", "error"] + inputs + [
        "-filter_complex", ";".join(fc),
        "-map", "[vout]",
    ]
    if final_a is not None:
        cmd_base += ["-map", "[aout]", "-c:a", "aac", "-b:a", "192k"]
    else:
        cmd_base += ["-an"]

    enc = run_ffmpeg_encode(cmd_base, out_mp4, prefer_nvenc=not args.no_nvenc)

    if args.storyboard:
        sb_path = Path(args.storyboard)
        fps_expr = 6.0 / max(0.2, out_dur)
        subprocess.run(
            [
                "ffmpeg", "-y", "-v", "error", "-i", str(out_mp4),
                "-vf", f"fps={fps_expr:.6f},scale=480:-2,tile=3x2:padding=4:margin=4:color=0x07080a",
                "-frames:v", "1", str(sb_path),
            ],
            check=False,
        )

    print(json.dumps({
        "ok": True,
        "encoder": enc,
        "pieces": len(pieces),
        "out_duration": round(out_dur, 3),
        "has_ass": has_ass,
        "has_zoom": zoom_expr is not None,
        "has_bgm": bgm_file is not None,
        "auto_ducking": auto_duck and bgm_file is not None and has_audio,
        "loudnorm": loudnorm_on and final_a is not None,
    }))


if __name__ == "__main__":
    main()
