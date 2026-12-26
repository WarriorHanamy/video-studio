# Video Studio

Pure-Rust, single-binary **Agentic FFmpeg Video Studio** (`axum 0.8` + `tokio` + `tao`/`wry` native WebView, zero npm/webpack/CDN dependencies) designed for **multimodal, surgical segment video editing** backed by **T3 Code (`Codex` / `Antigravity`)** and hardware-accelerated **FFmpeg (NVIDIA NVENC / `libx264`)**.

Sister project to [typst-studio](https://github.com/WarriorHanamy/typst-studio) — extending the same **visual coordinate anchoring + surgical agent edit + SSE breathing-light + instant hot-refresh** paradigm from vector PDFs to video timelines.

## Key Capabilities

- **4-Dimensional Multimodal Input (Beyond Text)**:
  - **Interactive Filmstrip & Audio Waveform Timeline**: Drag `[In, Out]` handles, step frame-by-frame (`±1f`, `±0.5s`), press `I`/`O`/`M` to lock millisecond segments & cue markers, and loop-preview the exact selected range.
  - **Spatial Box Anchoring Directly on Video (`NormBox`)**: Drag a selection rectangle on any paused frame; exact even-aligned pixel coordinates (`x, y, w, h`) are passed straight into FFmpeg filters (`boxblur`, `crop`, `overlay`, `drawtext`, zoom/PiP).
  - **Multimodal Attachments & Frame Snapshots**: Drag-and-drop images/logos, BGM/SFX audio, B-roll clips, `.srt/.ass` subtitles, or click **Capture Current Frame** to give the editing agent exact visual context.
  - **Live Voice Recording (`MediaRecorder` + Web Speech)**: Record voice instructions or drop-in voiceover narration directly into the selected segment.
- **Two-Tier Execution Engine**:
  - **L1 — Instant Deterministic FFmpeg (0 Token)**: Sub-second hardware-accelerated trim, delete-segment splice, per-segment speed ramp (preserving before/after intact), localized box blur/mosaic, spatial crop, and segment mute.
  - **L2 — Agentic Surgical Edit (`T3 Code` → `Codex` / `Antigravity`)**: Dispatches structured multimodal anchor payloads with scope control (`splice_selected` / `extract_selected` / `full_video`), streams live SSE breathing-light steps, enforces iOS-playable `H.264 yuv420p + faststart`, writes reproducible `cut.sh`, and independently `ffprobe`-verifies every render.
- **Non-Destructive Version Stack & A/B Split-Screen Review**:
  - Every edit commits an immutable revision (`v0 → v1 → v2…`) with `render.mp4`, `storyboard.png` (3×2 timestamped contact sheet), and `cut.sh`.
  - Synchronized **A/B Split-Screen Wipe Slider** lets you scrub two versions side-by-side in lockstep.
- **Native Desktop + Headless Web / Mobile Mode**:
  - Launches as a native desktop app (`tao` + `wry`) with zero Chrome dependency, OR runs `--headless --bind 0.0.0.0:7843` with full HTTP Byte-Range (`206 Partial Content`) scrubbing for browser/mobile access.

## Quick Start

```bash
# Linux build prerequisites (WebKitGTK 4.1 + GTK3 + FFmpeg)
sudo apt-get install -y libwebkit2gtk-4.1-dev libgtk-3-dev ffmpeg

# Build & launch native desktop app
./scripts/launch_app.sh

# Or run headless web server (desktop browser / mobile / Tailscale)
./target/release/video-studio --headless --bind 127.0.0.1:7843

# Optional: auto-import a video on launch
./target/release/video-studio --headless --import /path/to/clip.mp4

# Install Linux desktop icon (Ubuntu / GNOME)
./scripts/install_desktop.sh
```

## Configuration

On first launch, Video Studio writes `~/.config/video-studio/config.json` (`0600` permissions). You can also edit all settings live from the **Settings** tab:

- `agent_backend`: `"t3"` (default, runs via `t3 thread start/send` so edits also appear in your T3 Code mobile app), `"codex"` (`codex exec`), or `"agy"` (`agy --mode accept-edits`).
- `t3_provider` / `t3_model`: defaults to `"codex"` / `"gpt-6.3-astra"`.
- `prefer_nvenc`: probes `h264_nvenc` with a live 1-frame GPU test at startup and cleanly falls back to `libx264` if no NVIDIA GPU is present.
- `VIDEO_STUDIO_WORKSPACE` / `VIDEO_STUDIO_BIND`: environment variable overrides.

## Architecture

```text
src/
├── main.rs        # Axum HTTP server, 206 Byte-Range streaming, multipart upload, SSE
├── config.rs      # Persistent ~/.config/video-studio/config.json + safety validators
├── media.rs       # ffprobe metadata, live NVENC probe, filmstrip, waveform, storyboard
├── project.rs     # Immutable v0..vN version store, NormBox pixel mapping, attachments
├── quick_ops.rs   # L1 instant 0-token FFmpeg ops + reproducible cut.sh writer
├── agent.rs       # L2 multimodal surgical prompt builder & T3/Codex/Agy dispatcher
└── window.rs      # tao + wry native desktop WebView (Wayland/NVIDIA/Fcitx5 ready)
ui/                # Zero-dependency embedded HTML/CSS/JS studio frontend
```

## License

MIT License © 2026 WarriorHanamy
