# Video Studio

> **Application-native, single-binary Rust Agentic NLE** — select time ranges on a multi-track timeline, drag spatial pixel boxes directly on the video canvas, attach persistent assets & external codebases, and let **Codex (`gpt-6.3-astra`, `reasoningEffort >= high`)** edit your video as **Git-versioned Code-as-Truth** with sub-second NVENC real-time re-rendering.

<p align="center">
  <img src="docs/demo.gif" alt="Video Studio — Live NASA Artemis I Liftoff UI Box Selection + Natural Language Code-as-Truth Editing Demo" width="100%" />
</p>

<p align="center">
  <sub>
    Live end-to-end demo on Public Domain footage (<strong>NASA Artemis I Launch</strong>, 720p + audio):
    <strong>1)</strong> drag <code>[In, Out]</code> onto the roaring audio waveform peak &nbsp;→&nbsp;
    <strong>2)</strong> draw spatial <code>NormBox</code> around the rising SLS rocket &nbsp;→&nbsp;
    <strong>3)</strong> one natural-language prompt compiles <code>code/scene.json</code> + <code>code/pipeline.py</code> in a single NVENC pass &nbsp;→&nbsp;
    <strong>4)</strong> live-playing IMAX grade + <code>2.5×</code> optical PiP magnifier + live ticking <code>T+</code> mission HUD + synchronized <code>A/B</code> split-wipe.
  </sub>
</p>

<table>
  <tr>
    <td><img src="docs/preview_v1.png" alt="Code-as-Truth IMAX Mission HUD & 2.5x Optical PiP Loupe" /></td>
    <td><img src="docs/preview.png" alt="Live A/B Split-Screen Wipe: Raw NASA v0 vs Code-as-Truth v1" /></td>
  </tr>
  <tr>
    <td align="center"><sub><strong>Single-Pass NVENC Output (<code>v1</code>)</strong> · Syntax-highlighted <code>code/scene.json</code> + Live 2.5× Optical Loupe &amp; Ticking Telemetry</sub></td>
    <td align="center"><sub><strong>Synchronized <code>A/B</code> Wipe Review</strong> · Raw Hazy NASA Footage (<code>v0</code>) vs IMAX Mission Control Broadcast (<code>v1</code>)</sub></td>
  </tr>
</table>

## Design Philosophy

- **Code as Truth + Real-Time Re-Render (Zero Manual Clicks)**:
  - Never chain lossy re-encodes (`v0.mp4 → v1.mp4 → v2.mp4`). Every production is backed by a Git-versioned `code/` workspace (`code/scene.json` + `code/pipeline.py`) that compiles every version in **one clean pass from immutable `source.mp4` + `assets/`**.
  - **Automatic MP4 → Code Reverse Recovery**: Importing or uploading a raw `.mp4` automatically triggers structural `ffmpeg` analysis (scene-cut detection, silence spans, keyframe extraction → `analysis/probe_report.json`) and dispatches **Astra (`gpt-6.3-astra`, `reasoningEffort >= high`)** in the background to reconstruct `code/scene.json` + `code/pipeline.py` — no manual recovery button required.
  - **Real-Time Code Watcher & Sub-Second NVENC Re-Render (`src/watcher.rs`)**:
    - While Astra is actively editing, any update to `code/{scene.json,pipeline.py}` or `versions/vN/render.mp4` triggers an isolated NVENC live preview compile (`~500ms`) and immediately pushes `live_preview_ready` over SSE to hot-swap and repaint the Cinema Monitor in real time (`⚡ 实时重渲染预览`).
    - When idle, any edit to `code/` (e.g., from T3 mobile, CLI, or another agent) automatically triggers a deterministic 0-token NVENC re-render, Git commit, and instant Cinema Monitor swap (`version_created`).
  - **Live Astra Progress Streaming & 1:1 Box Crop Anchors**: Real-time SSE streams Astra's intermediate reasoning steps and ticking elapsed time straight into the NLE Director dock, while pre-capturing playhead frames and 1:1 cropped `NormBox` snapshots so Astra sees exact pixels on turn 1.
- **No Fast/Slow Model Split**: Video editing demands frame-accurate timing, audio/video sync, and visual restraint on every pass. Every edit runs unified **Codex (`gpt-6.3-astra`)** with **`reasoningEffort` enforced at `high` or `xhigh`** (never downgraded).
- **Persistent Production Bundle per MP4**: Each primary `.mp4` lives as a durable production (`production.json`) preserving:
  - Non-destructive version stack (`v0` immutable source → `v1`, `v2`, … each with `render.mp4`, `storyboard.png`, and reproducible `cut.sh`)
  - **Persistent Media Bin (`assets/`)**: images/logos, BGM/SFX audio, microphone voiceovers, B-roll clips, SRT subtitles, and captured reference frames — always available across sessions and `@asset`-referenceable in prompts
  - **Linked Context Projects (`context_projects[]`)**: mount any local Git repo, experiment folder, monograph, or Obsidian vault (automatically registered via `t3 project add --track` or `codex --add-dir`) so Astra pulls accurate metrics, formulas, terminology, and supplemental visuals directly into the video
  - **Persistent Timeline State & Director Thread**: In/Out range, spatial `NormBox`, cue markers, and full per-MP4 conversation history survive restarts
- **Application-Native 3-Column + Full-Width Multi-Track NLE Layout**:
  - **Left Dock**: **`✂ 剪辑台` (P0 Pro NLE Workbench)** · Persistent Media Bin · Linked Context Projects · Syntax-Highlighted `</> Code` Truth Viewer · Non-Destructive Cuts/Versions
  - **Center Cinema Monitor**: 16:9 darkroom monitor · A/B Wipe Split Compare · Spatial `NormBox` pixel coordinate picker · 16:9 Safe-Area Guides · Frame-accurate transport (`±1f`, `±0.5s`, `I/O/M`)
  - **Right Director Dock**: Millisecond Selection Inspector · Persistent Astra (`high`/`xhigh`) Thread with Rendered Markdown & Live Progress Streaming · Multimodal Composer (Voice Recording + Web Speech, Frame Capture, `@asset`/`@project` mentions)
  - **Bottom Full-Width Multi-Track Timeline**: Timecode Ruler · **V1** Filmstrip · **T1** Interactive Subtitle Track · **A1** Audio Waveform + Silence Bands · **FX** Clickable Edit History Blocks
- **Built-In P0 Pro NLE Workbench (0-Token Single-Pass NVENC + Code-as-Truth `code/p0_spec.json`)**:
  - **Transcript-Based Editing & Silence Jump-Cut**: Local GPU `faster-whisper` word-level ASR (or `.srt`/`.vtt` import) + FFmpeg `silencedetect`; click any sentence to seek or strike-through to cut dead air & filler words cleanly.
  - **Bilingual & Karaoke `T1` Subtitles (`libass`)**: Dedicated `T1` subtitle track with 4 presets (`cinema_bilingual`, word-level `\kf` `karaoke_pop`, `editorial_box`, `minimal_clean`), one-click Astra bilingual translation, and automatic timestamp remapping across cuts & speed ramps.
  - **Broadcast Audio Mixing (`-14 LUFS` + Vocal Auto-Ducking)**: Pick any BGM from the persistent Media Bin with real FFmpeg `sidechaincompress` vocal auto-ducking and EBU R128 `loudnorm`.
  - **Eased Smoothstep Zoom/Pan & Speed Ramp**: Anchor `1.5×–2.2×` zero-jitter supersampled eased push-in/pull-out directly to your drawn `NormBox` + `[In, Out]`, and add constant (`0.5×`/`2.0×`) or 5-stage smooth `bullet_time` speed ramps with pitch-preserved `atempo` audio.

## Quick Start

```bash
# Linux prerequisites (WebKitGTK 4.1 + GTK3 + FFmpeg)
sudo apt-get install -y libwebkit2gtk-4.1-dev libgtk-3-dev ffmpeg

# Build & launch native desktop app (tao + wry, zero Chrome)
./scripts/launch_app.sh

# Or run headless web server (browser / mobile / remote)
./target/release/video-studio --headless --bind 127.0.0.1:7843

# Optional: auto-import a primary MP4 on launch
./target/release/video-studio --headless --import /path/to/main.mp4

# Install desktop menu launcher (Ubuntu / GNOME)
./scripts/install_desktop.sh
```

## Configuration

Stored at `~/.config/video-studio/config.json` (`0600` permissions) and editable live via **⚙ Settings**:

- `agent_backend`: `"t3"` (default, runs via `t3 project add --track ...` + `t3 thread start/send --option reasoningEffort=high`) or `"codex"` (`codex exec -c model_reasoning_effort="high" --add-dir ...`).
- `model`: `"gpt-6.3-astra"` (default).
- `reasoning_effort`: `"high"` (minimum floor) or `"xhigh"`.
- `prefer_nvenc`: live-probed `h264_nvenc` GPU acceleration with explicit fallback to `libx264` (`yuv420p + faststart`).

## Architecture

```text
src/
├── main.rs      # Axum server, HTTP 206 Byte-Range streaming, live-preview endpoint, SSE
├── config.rs    # Persistent config (in-memory env overrides) + reasoning_effort >= high floor
├── media.rs       # ffprobe metadata, live NVENC probe, filmstrip, waveform, box-crop capture
├── p0_ops.rs      # P0 NLE engine: GPU faster-whisper ASR, silencedetect, SRT, single-pass compile
├── p0_compiler.py # Embedded single-pass NVENC compiler (cuts, karaoke ASS, zoompan, ducking, loudnorm)
├── project.rs     # Persistent ProductionProject (MP4 + Code-as-Truth Git + Media Bin + Thread)
├── agent.rs     # Unified Astra (high/xhigh) prompt builder, live T3 progress poller & runner
├── watcher.rs   # Always-on notify watcher for sub-second NVENC live preview & auto re-render
└── window.rs    # tao + wry native desktop WebView (Wayland/NVIDIA/Fcitx5 ready)
ui/              # Application-native NLE darkroom HTML/CSS/JS (zero external CDN/npm)
```

## License

MIT License © 2026 WarriorHanamy
