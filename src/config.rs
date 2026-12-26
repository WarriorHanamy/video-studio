use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub bind_addr: String,
    pub workspace_dir: PathBuf,
    pub ffmpeg_bin: String,
    pub ffprobe_bin: String,
    pub prefer_nvenc: bool,
    pub font_path: String,
    /// Persistent editing agent runtime: "t3" (recommended) | "codex"
    pub agent_backend: String,
    pub t3_bin: String,
    pub t3_provider: String,
    /// Always high-capability Astra model (no fast/slow model split)
    pub model: String,
    /// Enforced >= high: "high" | "xhigh"
    pub reasoning_effort: String,
    pub codex_bin: String,
    #[serde(default)]
    pub watch_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub asr_python: String,
    #[serde(default = "default_whisper_model")]
    pub whisper_model: String,
}

fn default_whisper_model() -> String {
    "small".to_string()
}

fn find_bin(home: &Path, name: &str) -> String {
    let local = home.join(".local/bin").join(name);
    if local.exists() {
        return local.to_string_lossy().to_string();
    }
    let brew = PathBuf::from("/opt/homebrew/bin").join(name);
    if brew.exists() {
        return brew.to_string_lossy().to_string();
    }
    name.to_string()
}

fn detect_default_cjk_font() -> String {
    let candidates = [
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Bold.ttc",
        "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/STHeiti Medium.ttc",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    ];
    for c in candidates {
        if Path::new(c).exists() {
            return c.to_string();
        }
    }
    String::new()
}

impl Default for AppConfig {
    fn default() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        let home_dir = PathBuf::from(&home);

        let workspace_dir = home_dir.join(".local/share/video-studio/workspace");
        let bind_addr = "127.0.0.1:7843".to_string();

        let mut watch_dirs = Vec::new();
        let default_inputs = home_dir.join("video-studio/inputs");
        if default_inputs.is_dir() {
            watch_dirs.push(default_inputs);
        }

        Self {
            bind_addr,
            workspace_dir,
            ffmpeg_bin: find_bin(&home_dir, "ffmpeg"),
            ffprobe_bin: find_bin(&home_dir, "ffprobe"),
            prefer_nvenc: true,
            font_path: detect_default_cjk_font(),
            agent_backend: "t3".to_string(),
            t3_bin: find_bin(&home_dir, "t3"),
            t3_provider: "codex".to_string(),
            model: "gpt-6.3-astra".to_string(),
            reasoning_effort: "high".to_string(),
            codex_bin: find_bin(&home_dir, "codex"),
            watch_dirs,
            asr_python: String::new(),
            whisper_model: default_whisper_model(),
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(home).join(".config/video-studio/config.json")
    }

    pub fn validate_effort(effort: &str) -> Result<String> {
        let e = effort.trim().to_ascii_lowercase();
        match e.as_str() {
            "high" | "xhigh" => Ok(e),
            _ => bail!(
                "Reasoning effort must be at least 'high' (allowed: high, xhigh), got '{effort}'"
            ),
        }
    }

    fn apply_env_overrides(mut cfg: Self) -> Self {
        if let Some(ws) = std::env::var("VIDEO_STUDIO_WORKSPACE")
            .ok()
            .filter(|s| !s.trim().is_empty())
        {
            cfg.workspace_dir = PathBuf::from(ws);
        }
        if let Some(bind) = std::env::var("VIDEO_STUDIO_BIND")
            .ok()
            .filter(|s| !s.trim().is_empty())
        {
            cfg.bind_addr = bind;
        }
        cfg
    }

    pub fn load_or_init() -> Result<Self> {
        let path = Self::config_path();
        let base_cfg = if path.exists() {
            let raw = fs::read_to_string(&path)
                .with_context(|| format!("Failed to read config: {}", path.display()))?;
            if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&raw) {
                cfg.reasoning_effort =
                    Self::validate_effort(&cfg.reasoning_effort).unwrap_or_else(|_| "high".into());
                cfg
            } else {
                let def = Self::default();
                def.save()?;
                def
            }
        } else {
            let def = Self::default();
            def.save()?;
            def
        };

        // Apply env overrides strictly in-memory so temporary test/CLI overrides never pollute config.json
        let cfg = Self::apply_env_overrides(base_cfg);
        fs::create_dir_all(&cfg.workspace_dir)?;
        Ok(cfg)
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let raw = serde_json::to_string_pretty(self)?;
        fs::write(&path, raw)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn is_safe_id(s: &str) -> bool {
        !s.is_empty()
            && s.len() <= 128
            && !s.contains("..")
            && !s.contains('/')
            && !s.contains('\\')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    }
}

#[cfg(test)]
mod tests {
    use super::AppConfig;

    #[test]
    fn effort_enforces_at_least_high() {
        assert_eq!(AppConfig::validate_effort("high").unwrap(), "high");
        assert_eq!(AppConfig::validate_effort("xhigh").unwrap(), "xhigh");
        assert!(AppConfig::validate_effort("low").is_err());
        assert!(AppConfig::validate_effort("medium").is_err());
    }

    #[test]
    fn safe_id_rejects_traversal() {
        assert!(AppConfig::is_safe_id("prod-01_v2.mp4"));
        assert!(!AppConfig::is_safe_id("../etc/passwd"));
        assert!(!AppConfig::is_safe_id("a/b"));
    }
}
