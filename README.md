# Video Studio

Application-native, single-binary **Rust Agentic NLE (Non-Linear Video Editor)** built for **persistent single-MP4 video productions** — combining a pro darkroom 3-column monitor + full-width multi-track timeline, persistent Media Bin, linked codebase/document context projects, and unified high-rigor **Codex (`gpt-6.3-astra`, `reasoningEffort >= high`)** surgical FFmpeg rendering via **T3 Code**.

## Design Philosophy

- **Code as Truth (Even When Input Is Only a Raw `.mp4`)**:
  - Never chain lossy re-encodes (`v0.mp4 → v1.mp4 → v2.mp4`). Every production is backed by a Git-versioned `code/` workspace (`code/scene.json` + `code/pipeline.py`) that compiles every version in **one clean pass from immutable `source.mp4` + `assets/`**.
  - **MP4 → Code Reverse Recovery**: When you start from a raw `.mp4` alone, Video Studio runs structural `ffmpeg` analysis (scene-cut detection, silence spans, keyframe extraction → `analysis/probe_report.json`) and invokes **Astra (`gpt-6.3-astra`, `reasoningEffort >= high`)** to inspect the frames & any linked projects and reconstruct an editable declarative `code/scene.json` + executable `code/pipeline.py`.
  - **Direct Code Tweak + 0-Token Re-Render**: Inspect and edit `code/scene.json` or `code/pipeline.py` right inside the `</> Code` dock tab, view exact `git diff` per version, and re-render deterministically with zero LLM tokens.
- **No Fast/Slow Model Split**: Video editing demands frame-accurate timing, audio/video sync, and visual restraint on every pass. Every edit runs unified **Codex (`gpt-6.3-astra`)** with **`reasoningEffort` enforced at `high` or `xhigh`** (never downgraded).
- **Persistent Production Bundle per MP4**: Each primary `.mp4` lives as a durable production (`production.json`) preserving:
  - Non-destructive version stack (`v0` immutable source → `v1`, `v2`, … each with `render.mp4`, `storyboard.png`, and reproducible `cut.sh`)
  - **Persistent Media Bin (`assets/`)**: images/logos, BGM/SFX audio, microphone voiceovers, B-roll clips, SRT subtitles, and captured reference frames — always available across sessions and `@asset`-referenceable in prompts
  - **Linked Context Projects (`context_projects[]`)**: mount any local Git repo, experiment folder, monograph, or Obsidian vault (automatically registered via `t3 project add --track` or `codex --add-dir`) so Astra pulls accurate metrics, formulas, terminology, and supplemental visuals directly into the video
  - **Persistent Timeline State & Director Thread**: In/Out range, spatial `NormBox`, cue markers, and full per-MP4 conversation history survive restarts
- **Application-Native 3-Column + Full-Width Multi-Track NLE Layout**:
  - **Left Dock**: Persistent Media Bin · Linked Context Projects · Non-Destructive Cuts/Versions
  - **Center Cinema Monitor**: 16:9 darkroom monitor · A/B Wipe Split Compare · Spatial `NormBox` pixel coordinate picker · 16:9 Safe-Area Guides · Frame-accurate transport (`±1f`, `±0.5s`, `I/O/M`)
  - **Right Director Dock**: Millisecond Selection Inspector · Persistent Astra (`high`/`xhigh`) Thread · Multimodal Composer (Voice Recording + Web Speech, Frame Capture, `@asset`/`@project` mentions)
  - **Bottom Full-Width Multi-Track Timeline**: Timecode Ruler · **V1** Filmstrip · **A1** Audio Waveform · **FX** Clickable Edit History Blocks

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
├── main.rs      # Axum server, HTTP 206 Byte-Range streaming, multipart bin upload, SSE
├── config.rs    # Persistent config + fail-closed reasoning_effort >= high validation
├── media.rs     # ffprobe metadata, live NVENC probe, filmstrip, waveform, storyboard
├── project.rs   # Persistent ProductionProject (MP4 + Media Bin + Context Projects + Thread)
├── agent.rs     # Unified Astra (high/xhigh) surgical prompt builder & T3/Codex runner
└── window.rs    # tao + wry native desktop WebView (Wayland/NVIDIA/Fcitx5 ready)
ui/              # Application-native NLE darkroom HTML/CSS/JS (zero external CDN/npm)
```

## License

MIT License © 2026 WarriorHanamy
