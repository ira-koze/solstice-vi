//! Solstice-Launcher.exe — Frameless native Windows WebView2 desktop app for Solstice VI.

#![cfg_attr(not(test), windows_subsystem = "windows")]

mod backend;
mod bridge;
mod paths;
mod win32;

use std::env;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tao::dpi::{PhysicalPosition, PhysicalSize};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::{Icon, Theme as WindowTheme, WindowBuilder};
use wry::{NewWindowResponse, PageLoadEvent, WebContext, WebViewBuilder};

use crate::backend::{DEFAULT_STUDIO_PORT, ManagedStudioBackend, http_get_json};
use crate::bridge::{INIT_SCRIPT, IpcAction, ResizeZone, diagnostic_boot_error_html, is_trusted_studio_url, parse_ipc_message};
use crate::paths::{FolderKind, LauncherPaths, open_allowed_folder};
use crate::win32::{WINDOW_TITLE, compute_window_geometry};

#[derive(Debug)]
enum AppEvent {
    RevealWindow,
    Ipc(IpcAction),
}

#[derive(Debug, Default)]
struct CliOptions {
    self_test: bool,
    help: bool,
    port: Option<u16>,
    runtime_dir: Option<PathBuf>,
}

fn parse_cli<I, S>(args: I) -> Result<CliOptions>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut opts = CliOptions::default();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_ref() {
            "--self-test" => opts.self_test = true,
            "--help" | "-h" => opts.help = true,
            "--port" => {
                let raw = iter
                    .next()
                    .context("--port requires a port number")?;
                opts.port = Some(raw.as_ref().parse::<u16>().context("invalid --port value")?);
            }
            "--runtime-dir" => {
                let raw = iter
                    .next()
                    .context("--runtime-dir requires a directory path")?;
                opts.runtime_dir = Some(PathBuf::from(raw.as_ref()));
            }
            other if other.starts_with("--port=") => {
                let val = &other["--port=".len()..];
                opts.port = Some(val.parse::<u16>().context("invalid --port value")?);
            }
            other if other.starts_with("--runtime-dir=") => {
                let val = &other["--runtime-dir=".len()..];
                opts.runtime_dir = Some(PathBuf::from(val));
            }
            _ => {}
        }
    }
    Ok(opts)
}

fn main() {
    let opts = match parse_cli(env::args().skip(1)) {
        Ok(o) => o,
        Err(err) => {
            #[cfg(windows)]
            win32::attach_parent_console_if_present();
            eprintln!("Solstice-Launcher argument error: {err:#}");
            std::process::exit(2);
        }
    };

    if opts.help {
        #[cfg(windows)]
        win32::attach_parent_console_if_present();
        println!(
            "Solstice-Launcher.exe — Frameless Native Windows Desktop App for Solstice VI\n\
             Options:\n  \
               --port <PORT>          Loopback Studio port (default: 17660)\n  \
               --runtime-dir <PATH>   Path to darner-run directory\n  \
               --self-test            Verify discovery, Job-Object backend, HTTP APIs & WebView2, then exit 0"
        );
        return;
    }

    if opts.self_test {
        #[cfg(windows)]
        win32::attach_parent_console_if_present();
        match run_self_test(opts.runtime_dir.as_deref()) {
            Ok(()) => return,
            Err(err) => {
                eprintln!("[SELF-TEST FAILED] {err:#}");
                std::process::exit(1);
            }
        }
    }

    if let Err(err) = run_desktop_app(opts) {
        #[cfg(windows)]
        win32::show_error_dialog(
            "Solstice VI Launcher",
            &format!("Solstice Launcher could not start:\n\n{err:#}"),
        );
        std::process::exit(1);
    }
}

fn count_pyc_files(root: &Path) -> usize {
    let mut total = 0usize;
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n == "__pycache__") {
                total += 1;
            }
            total += count_pyc_files(&p);
        } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pyc")) {
            total += 1;
        }
    }
    total
}

fn run_self_test(explicit_runtime: Option<&Path>) -> Result<()> {
    // 1. Verify Studio script & runtime discovery + strict 5-folder allowlist.
    let paths = LauncherPaths::discover(explicit_runtime)
        .context("discovering Solstice-Studio and runtime paths")?;
    if !paths.studio_script.is_file() {
        bail!("discovered studio_script does not exist: {}", paths.studio_script.display());
    }
    for kind in [
        FolderKind::Runtime,
        FolderKind::Saves,
        FolderKind::Mods,
        FolderKind::Captures,
        FolderKind::Logs,
    ] {
        let resolved = paths.resolve_allowed_folder(kind);
        if resolved.as_os_str().is_empty() {
            bail!("empty resolved path for {}", kind.as_str());
        }
    }
    if FolderKind::parse("../evil").is_some() || FolderKind::parse("cmd.exe").is_some() {
        bail!("folder allowlist failed to reject disallowed input");
    }

    // 2. Verify Edge WebView2 Runtime availability.
    let wv2_version = wry::webview_version()
        .context("Microsoft Edge WebView2 Runtime was not detected on this system")?;
    if wv2_version.trim().is_empty() {
        bail!("WebView2 runtime returned an empty version string");
    }

    // 3. Spawn CREATE_NO_WINDOW Job-Object backend on an ephemeral port against an isolated
    //    scratch runtime/cache directory so live darner-run\ files are never touched during self-test.
    let scratch = env::temp_dir().join(format!("solstice-launcher-selftest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let temp_runtime = scratch.join("runtime");
    let temp_cache = scratch.join("cache");
    std::fs::create_dir_all(temp_runtime.join("data").join("7952987A")).unwrap();
    std::fs::create_dir_all(temp_runtime.join("mods")).unwrap();
    std::fs::create_dir_all(&temp_cache).unwrap();

    let studio_tree = paths
        .studio_script
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let pyc_before = count_pyc_files(&studio_tree);

    let selftest_result = (|| -> Result<u16> {
        let mut backend = ManagedStudioBackend::spawn_on_port(
            &paths.studio_script,
            &temp_runtime,
            Some(&temp_cache),
            0,
        )?;
        let port = backend.port;

        // 4. Verify /api/status and /api/health both return 200 OK with expected JSON structures.
        let (status_code, status_json) =
            http_get_json(port, "/api/status", Duration::from_secs(4))?;
        if status_code != 200 || status_json.get("running").is_none() {
            bail!("unexpected /api/status response: HTTP {status_code} {status_json}");
        }

        let (health_code, health_json) =
            http_get_json(port, "/api/health", Duration::from_secs(10))?;
        if health_code != 200
            || health_json.get("gpu").is_none()
            || health_json.get("components").is_none()
        {
            bail!("unexpected /api/health response: HTTP {health_code} {health_json}");
        }

        // 5. Tear down backend & close Job Object, then verify zero orphan processes remain on port.
        backend.shutdown();
        drop(backend);
        Ok(port)
    })();

    let _ = std::fs::remove_dir_all(&scratch);
    let closed_port = selftest_result?;

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut port_closed = false;
    while Instant::now() < deadline {
        if std::net::TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], closed_port)),
            Duration::from_millis(80),
        )
        .is_err()
        {
            port_closed = true;
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    if !port_closed {
        bail!(
            "ephemeral port 127.0.0.1:{closed_port} remained open after Job Object teardown (orphan backend)"
        );
    }

    let pyc_after = count_pyc_files(&studio_tree);
    if pyc_after > pyc_before {
        bail!(
            "self-test created {} unexpected __pycache__/.pyc entries under {}",
            pyc_after - pyc_before,
            studio_tree.display()
        );
    }

    println!(
        "[SELF-TEST OK] studio={} | runtime={} | webview2={} | ephemeral_port={} | orphans=0 | pyc_delta=0",
        paths.studio_script.display(),
        paths.runtime_dir.display(),
        wv2_version.trim(),
        closed_port
    );
    Ok(())
}

#[cfg(windows)]
fn load_embedded_icon() -> Option<Icon> {
    use tao::platform::windows::IconExtWindows;
    // tauri-winres embeds set_icon(...) under resource ordinal 32512.
    Icon::from_resource(32512, None).ok()
}

#[cfg(not(windows))]
fn load_embedded_icon() -> Option<Icon> {
    None
}

fn run_desktop_app(opts: CliOptions) -> Result<()> {
    #[cfg(windows)]
    let _instance_guard = match win32::acquire_single_instance() {
        win32::SingleInstanceOutcome::Primary(guard) => guard,
        win32::SingleInstanceOutcome::AlreadyRunning => return Ok(()),
    };

    if let Err(err) = wry::webview_version() {
        bail!(
            "Microsoft Edge WebView2 Runtime is required to run Solstice Launcher ({err}). \
             Install the Evergreen WebView2 Runtime from Microsoft and try again."
        );
    }

    let paths = Arc::new(LauncherPaths::discover(opts.runtime_dir.as_deref())?);
    let _ = std::fs::create_dir_all(&paths.webview_profile_dir);

    let preferred_port = opts.port.unwrap_or(DEFAULT_STUDIO_PORT);
    let mut backend = match ManagedStudioBackend::ensure_running(
        &paths.studio_script,
        &paths.runtime_dir,
        None,
        preferred_port,
    ) {
        Ok(b) => Some(b),
        Err(err) => {
            // Fall back to embedded diagnostic page inside our frameless window rather than crashing silently.
            return run_window_loop(paths, None, Err(format!("{err:#}")));
        }
    };

    let target_url = backend
        .as_ref()
        .map(|b| (b.port, b.base_url.clone()))
        .expect("backend initialized");
    let res = run_window_loop(paths, backend.take(), Ok(target_url));
    res
}

fn run_window_loop(
    paths: Arc<LauncherPaths>,
    mut backend: Option<ManagedStudioBackend>,
    startup_target: std::result::Result<(u16, String), String>,
) -> Result<()> {
    let mut event_loop_builder = EventLoopBuilder::<AppEvent>::with_user_event();
    #[cfg(windows)]
    {
        use tao::platform::windows::EventLoopBuilderExtWindows;
        event_loop_builder.with_theme(Some(WindowTheme::Dark));
    }
    let event_loop = event_loop_builder.build();

    let scale_factor = event_loop
        .primary_monitor()
        .map(|m| m.scale_factor())
        .unwrap_or_else(|| {
            #[cfg(windows)]
            {
                win32::system_scale_factor()
            }
            #[cfg(not(windows))]
            {
                1.0
            }
        });

    #[cfg(windows)]
    let work_area = win32::primary_work_area();
    #[cfg(not(windows))]
    let work_area = win32::WorkArea {
        x: 0,
        y: 0,
        width: 1920,
        height: 1032,
    };

    let geom = compute_window_geometry(work_area, scale_factor);
    let icon = load_embedded_icon();

    let mut win_builder = WindowBuilder::new()
        .with_title(WINDOW_TITLE)
        .with_decorations(false)
        .with_resizable(true)
        .with_visible(false)
        .with_theme(Some(WindowTheme::Dark))
        .with_inner_size(PhysicalSize::new(geom.width, geom.height))
        .with_min_inner_size(PhysicalSize::new(geom.min_width, geom.min_height))
        .with_position(PhysicalPosition::new(geom.x, geom.y))
        .with_window_icon(icon.clone());

    #[cfg(windows)]
    {
        use tao::platform::windows::WindowBuilderExtWindows;
        win_builder = win_builder
            .with_window_classname(win32::WINDOW_CLASS_NAME)
            .with_undecorated_shadow(true)
            .with_taskbar_icon(icon);
    }

    let window = win_builder
        .build(&event_loop)
        .context("failed to create frameless Win32 window")?;

    #[cfg(windows)]
    {
        use tao::platform::windows::WindowExtWindows;
        win32::apply_obsidian_window_frame(window.hwnd());
    }

    let mut web_context = WebContext::new(Some(paths.webview_profile_dir.clone()));
    let bound_port = startup_target.as_ref().map(|(p, _)| *p).unwrap_or(0);

    let proxy_ipc = event_loop.create_proxy();
    let proxy_load = event_loop.create_proxy();
    let proxy_fallback = event_loop.create_proxy();

    // Safety fallback timer so the window always reveals promptly (<= 380 ms) even if a subresource stalls.
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(380));
        let _ = proxy_fallback.send_event(AppEvent::RevealWindow);
    });

    let mut wv_builder = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_background_color((7, 8, 10, 255))
        .with_clipboard(true)
        .with_hotkeys_zoom(false)
        .with_devtools(cfg!(debug_assertions))
        .with_initialization_script(INIT_SCRIPT)
        .with_on_page_load_handler(move |event, _url| {
            if matches!(event, PageLoadEvent::Finished) {
                let _ = proxy_load.send_event(AppEvent::RevealWindow);
            }
        })
        .with_new_window_req_handler(|url, _features| {
            #[cfg(windows)]
            if url.starts_with("https://") {
                let _ = paths::open_external_https_url(&url);
            }
            NewWindowResponse::Deny
        })
        .with_navigation_handler(move |url| {
            if bound_port != 0 && is_trusted_studio_url(&url, bound_port) {
                return true;
            }
            if bound_port == 0 && (url == "about:blank" || url.starts_with("data:")) {
                return true;
            }
            #[cfg(windows)]
            if url.starts_with("https://") {
                let _ = paths::open_external_https_url(&url);
            }
            false
        })
        .with_ipc_handler(move |req| {
            let uri = req.uri().to_string();
            if bound_port != 0 && !is_trusted_studio_url(&uri, bound_port) {
                return;
            }
            if let Some(action) = parse_ipc_message(req.body()) {
                let _ = proxy_ipc.send_event(AppEvent::Ipc(action));
            }
        });

    #[cfg(windows)]
    {
        use wry::WebViewBuilderExtWindows;
        wv_builder = wv_builder.with_theme(wry::Theme::Dark);
    }

    wv_builder = match startup_target {
        Ok((_port, url)) => wv_builder.with_url(url),
        Err(err_text) => wv_builder.with_html(diagnostic_boot_error_html(&err_text)),
    };

    let webview = wv_builder
        .build(&window)
        .context("failed to initialize WebView2 inside Solstice Launcher window")?;

    let mut webview = Some(webview);
    let mut revealed = false;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                let _ = webview.take();
                if let Some(mut b) = backend.take() {
                    b.shutdown();
                }
                *control_flow = ControlFlow::Exit;
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(_),
                ..
            } => {
                if let Some(wv) = webview.as_ref() {
                    let is_max = window.is_maximized();
                    let js = format!(
                        "if(document.documentElement)document.documentElement.dataset.windowMaximized='{}';",
                        if is_max { "true" } else { "false" }
                    );
                    let _ = wv.evaluate_script(&js);
                }
            }
            Event::UserEvent(AppEvent::RevealWindow) => {
                if !revealed {
                    revealed = true;
                    window.set_visible(true);
                    window.set_focus();
                }
            }
            Event::UserEvent(AppEvent::Ipc(action)) => match action {
                IpcAction::Drag => {
                    if !window.is_maximized() {
                        let _ = window.drag_window();
                    }
                }
                IpcAction::Minimize => {
                    window.set_minimized(true);
                }
                IpcAction::ToggleMaximize => {
                    window.set_maximized(!window.is_maximized());
                }
                IpcAction::Close => {
                    let _ = webview.take();
                    if let Some(mut b) = backend.take() {
                        b.shutdown();
                    }
                    *control_flow = ControlFlow::Exit;
                }
                IpcAction::OpenFolder(kind) => {
                    let _ = open_allowed_folder(&paths, &kind);
                }
                IpcAction::ResizeHover(zone) => {
                    let active = if window.is_maximized() {
                        ResizeZone::Client
                    } else {
                        zone
                    };
                    window.set_cursor_icon(active.cursor_icon());
                }
                IpcAction::ResizeDrag(zone) => {
                    if !window.is_maximized()
                        && let Some(dir) = zone.resize_direction()
                    {
                        let _ = window.drag_resize_window(dir);
                    }
                }
            },
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parser_handles_self_test_port_and_runtime_dir() {
        let opts = parse_cli(["--self-test", "--port", "18888", "--runtime-dir=D:\\run"]).unwrap();
        assert!(opts.self_test);
        assert_eq!(opts.port, Some(18888));
        assert_eq!(opts.runtime_dir, Some(PathBuf::from(r"D:\run")));

        let def = parse_cli(std::iter::empty::<&str>()).unwrap();
        assert!(!def.self_test);
        assert!(!def.help);
        assert_eq!(def.port, None);
    }
}
