use anyhow::{Context, Result};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::WindowBuilder;
use wry::WebViewBuilder;

pub fn open_native_window(url: &str) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        // Work around WebKitGTK 4.1 DMA-BUF blank window on Linux Wayland + NVIDIA GPUs
        if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
            unsafe {
                std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
            }
        }

        // Restore Fcitx5 Chinese IME popup positioning on GNOME Wayland via XWayland
        let is_wayland = std::env::var("XDG_SESSION_TYPE")
            .map(|v| v.eq_ignore_ascii_case("wayland"))
            .unwrap_or(false)
            || std::env::var_os("WAYLAND_DISPLAY").is_some();
        let uses_fcitx = std::env::var("GTK_IM_MODULE")
            .map(|v| v.to_lowercase().contains("fcitx"))
            .unwrap_or(false)
            || std::env::var("XMODIFIERS")
                .map(|v| v.to_lowercase().contains("fcitx"))
                .unwrap_or(false);
        if is_wayland
            && uses_fcitx
            && std::env::var_os("DISPLAY").is_some()
            && std::env::var_os("GDK_BACKEND").is_none()
        {
            unsafe {
                std::env::set_var("GDK_BACKEND", "x11");
            }
        }
    }

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("Video Studio · Rust FFmpeg & Agentic Editor")
        .with_inner_size(LogicalSize::new(1520.0, 960.0))
        .with_min_inner_size(LogicalSize::new(960.0, 640.0))
        .build(&event_loop)
        .context("Failed to create native window")?;

    let builder = WebViewBuilder::new()
        .with_url(url)
        .with_devtools(true)
        .with_clipboard(true)
        .with_hotkeys_zoom(false);

    #[cfg(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android"
    ))]
    let _webview = builder
        .build(&window)
        .context("Failed to build native webview")?;

    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android"
    )))]
    let _webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window
            .default_vbox()
            .context("Failed to obtain GTK vbox from tao window")?;
        builder
            .build_gtk(vbox)
            .context("Failed to attach WebKitGTK webview on Wayland/X11")?
    };

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            *control_flow = ControlFlow::Exit;
        }
    });
}
