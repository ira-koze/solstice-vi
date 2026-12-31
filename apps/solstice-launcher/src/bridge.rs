//! Native WebView2 IPC bridge (`window.__SOLSTICE_DESKTOP__`) and frameless window ergonomics.

use serde::Deserialize;
use tao::window::{CursorIcon, ResizeDirection};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeZone {
    Client,
    North,
    South,
    East,
    West,
    NorthEast,
    NorthWest,
    SouthEast,
    SouthWest,
}

impl ResizeZone {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "n" | "north" | "top" => Self::North,
            "s" | "south" | "bottom" => Self::South,
            "e" | "east" | "right" => Self::East,
            "w" | "west" | "left" => Self::West,
            "ne" | "northeast" | "top-right" => Self::NorthEast,
            "nw" | "northwest" | "top-left" => Self::NorthWest,
            "se" | "southeast" | "bottom-right" => Self::SouthEast,
            "sw" | "southwest" | "bottom-left" => Self::SouthWest,
            _ => Self::Client,
        }
    }

    pub const fn cursor_icon(self) -> CursorIcon {
        match self {
            Self::Client => CursorIcon::Default,
            Self::North => CursorIcon::NResize,
            Self::South => CursorIcon::SResize,
            Self::East => CursorIcon::EResize,
            Self::West => CursorIcon::WResize,
            Self::NorthEast => CursorIcon::NeResize,
            Self::NorthWest => CursorIcon::NwResize,
            Self::SouthEast => CursorIcon::SeResize,
            Self::SouthWest => CursorIcon::SwResize,
        }
    }

    pub const fn resize_direction(self) -> Option<ResizeDirection> {
        match self {
            Self::Client => None,
            Self::North => Some(ResizeDirection::North),
            Self::South => Some(ResizeDirection::South),
            Self::East => Some(ResizeDirection::East),
            Self::West => Some(ResizeDirection::West),
            Self::NorthEast => Some(ResizeDirection::NorthEast),
            Self::NorthWest => Some(ResizeDirection::NorthWest),
            Self::SouthEast => Some(ResizeDirection::SouthEast),
            Self::SouthWest => Some(ResizeDirection::SouthWest),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcAction {
    Drag,
    Minimize,
    ToggleMaximize,
    Close,
    OpenFolder(String),
    ResizeHover(ResizeZone),
    ResizeDrag(ResizeZone),
}

#[derive(Deserialize)]
struct JsonIpcPayload {
    #[serde(default)]
    cmd: Option<String>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    zone: Option<String>,
}

pub fn parse_ipc_message(raw: &str) -> Option<IpcAction> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 1024 {
        return None;
    }

    if trimmed.starts_with('{')
        && let Ok(payload) = serde_json::from_str::<JsonIpcPayload>(trimmed)
    {
        let verb = payload.cmd.or(payload.action)?;
        let arg = payload.kind.or(payload.target).or(payload.path);
        return match verb.trim() {
            "drag" | "startDrag" | "drag_window" => Some(IpcAction::Drag),
            "minimize" => Some(IpcAction::Minimize),
            "toggle_maximize" | "toggleMaximize" | "maximize" => Some(IpcAction::ToggleMaximize),
            "close" => Some(IpcAction::Close),
            "open_folder" | "openPath" | "openFolder" => Some(IpcAction::OpenFolder(arg?)),
            "resize_hover" => Some(IpcAction::ResizeHover(ResizeZone::parse(
                payload.zone.as_deref().unwrap_or("client"),
            ))),
            "resize_drag" => Some(IpcAction::ResizeDrag(ResizeZone::parse(
                payload.zone.as_deref().unwrap_or("client"),
            ))),
            _ => None,
        };
    }

    if let Some((verb, rest)) = trimmed.split_once(':') {
        return match verb.trim() {
            "open_folder" | "openPath" => Some(IpcAction::OpenFolder(rest.trim().to_owned())),
            "resize_hover" => Some(IpcAction::ResizeHover(ResizeZone::parse(rest))),
            "resize_drag" => Some(IpcAction::ResizeDrag(ResizeZone::parse(rest))),
            _ => None,
        };
    }

    match trimmed {
        "drag" | "startDrag" | "drag_window" => Some(IpcAction::Drag),
        "minimize" => Some(IpcAction::Minimize),
        "toggle_maximize" | "toggleMaximize" | "maximize" => Some(IpcAction::ToggleMaximize),
        "close" => Some(IpcAction::Close),
        _ => None,
    }
}

/// Verifies an IPC or navigation URI originates strictly from our local Studio loopback instance.
pub fn is_trusted_studio_url(url: &str, bound_port: u16) -> bool {
    let trimmed = url.trim();
    if trimmed == "about:blank" {
        return true;
    }
    let expected = format!("http://127.0.0.1:{bound_port}");
    trimmed == expected
        || trimmed
            .strip_prefix(&expected)
            .is_some_and(|rest| rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#'))
}

/// Initialization script injected before page scripts execute:
/// 1. Exposes `window.__SOLSTICE_DESKTOP__ = { isNative: true, minimize(), toggleMaximize(), close(), startDrag(), openPath(relOrKind) }`.
/// 2. Marks `document.documentElement.dataset.solsticeDesktop = "true"`.
/// 3. Provides zero-spam 8-edge/corner Win32 frameless resize hit-testing when unmaximized.
/// 4. Enables native 0ms Win32 dragging on `.topbar-inner` / `[data-drag-region]` and mounts sleek
///    Obsidian Pro window controls automatically if the web UI hasn't rendered its own `[data-window-controls]`.
pub const INIT_SCRIPT: &str = r#"
(function () {
  "use strict";
  if (window.__SOLSTICE_DESKTOP__) return;

  function post(msg) {
    try {
      if (window.ipc && typeof window.ipc.postMessage === "function") {
        window.ipc.postMessage(JSON.stringify(msg));
      }
    } catch (_) {}
  }

  var api = Object.freeze({
    isNative: true,
    minimize: function () { post({ cmd: "minimize" }); },
    toggleMaximize: function () { post({ cmd: "toggle_maximize" }); },
    close: function () { post({ cmd: "close" }); },
    startDrag: function () { post({ cmd: "drag" }); },
    openPath: function (relOrKind) {
      if (typeof relOrKind === "string" && relOrKind.trim().length > 0) {
        post({ cmd: "open_folder", kind: relOrKind.trim() });
      }
    }
  });

  try {
    Object.defineProperty(window, "__SOLSTICE_DESKTOP__", {
      value: api,
      writable: false,
      configurable: false,
      enumerable: true
    });
  } catch (_) {
    window.__SOLSTICE_DESKTOP__ = api;
  }

  function markRoot() {
    var root = document.documentElement;
    if (!root) return;
    root.dataset.solsticeDesktop = "true";
    root.classList.add("is-solstice-desktop");
  }
  markRoot();

  var EDGE_PX = 5;
  var lastZone = "client";

  function computeZone(x, y) {
    if (document.documentElement && document.documentElement.dataset.windowMaximized === "true") {
      return "client";
    }
    var w = window.innerWidth;
    var h = window.innerHeight;
    if (!w || !h) return "client";
    var left = x >= 0 && x < EDGE_PX;
    var right = x <= w && x > w - EDGE_PX;
    var top = y >= 0 && y < EDGE_PX;
    var bottom = y <= h && y > h - EDGE_PX;
    if (top && left) return "nw";
    if (top && right) return "ne";
    if (bottom && left) return "sw";
    if (bottom && right) return "se";
    if (top) return "n";
    if (bottom) return "s";
    if (left) return "w";
    if (right) return "e";
    return "client";
  }

  window.addEventListener("mousemove", function (e) {
    var zone = computeZone(e.clientX, e.clientY);
    if (zone !== lastZone) {
      lastZone = zone;
      post({ cmd: "resize_hover", zone: zone });
    }
  }, true);

  window.addEventListener("mouseleave", function () {
    if (lastZone !== "client") {
      lastZone = "client";
      post({ cmd: "resize_hover", zone: "client" });
    }
  }, true);

  var INTERACTIVE_SEL =
    "button, a, input, select, textarea, label, summary, [role='button'], [role='tab'], [role='menuitem'], [contenteditable='true'], [data-no-drag], .no-drag, .popover, .modal";

  function isDragSurface(target) {
    if (!target || typeof target.closest !== "function") return false;
    if (target.closest(INTERACTIVE_SEL)) return false;
    return Boolean(
      target.closest("[data-drag-region], [data-solstice-drag], .titlebar-drag, .topbar-inner")
    );
  }

  window.addEventListener("mousedown", function (e) {
    if (e.button !== 0) return;
    var zone = computeZone(e.clientX, e.clientY);
    if (zone !== "client") {
      e.preventDefault();
      e.stopPropagation();
      post({ cmd: "resize_drag", zone: zone });
      return;
    }
    if (isDragSurface(e.target)) {
      if (e.detail === 2) {
        e.preventDefault();
        api.toggleMaximize();
      } else {
        api.startDrag();
      }
    }
  }, true);

  function hasAppWindowControls() {
    return Boolean(
      document.querySelector(
        "[data-window-controls], #solstice-win-controls, .solstice-win-controls, [data-win-action]"
      )
    );
  }

  function ensureFallbackWindowControls() {
    markRoot();
    var existingFallback = document.getElementById("solstice-native-win-controls");
    if (hasAppWindowControls()) {
      if (existingFallback) existingFallback.remove();
      return;
    }
    if (existingFallback) return;

    var host = document.querySelector(".topbar-inner") || document.querySelector("header");
    if (!host) return;

    var style = document.createElement("style");
    style.id = "solstice-native-win-style";
    style.textContent = [
      ".solstice-native-wc{display:inline-flex;align-items:center;gap:2px;margin-left:10px;padding-left:10px;border-left:1px solid rgba(255,255,255,0.08);-webkit-user-select:none;user-select:none;flex-shrink:0;}",
      ".solstice-native-wc-btn{width:32px;height:28px;display:inline-flex;align-items:center;justify-content:center;border:none;border-radius:6px;background:transparent;color:rgba(237,239,244,0.72);cursor:pointer;transition:background 120ms ease,color 120ms ease;}",
      ".solstice-native-wc-btn:hover{background:rgba(255,255,255,0.08);color:#edeff4;}",
      ".solstice-native-wc-btn.is-close:hover{background:#d63b42;color:#ffffff;}"
    ].join("\n");
    if (!document.getElementById(style.id) && document.head) {
      document.head.appendChild(style);
    }

    var wrap = document.createElement("div");
    wrap.id = "solstice-native-win-controls";
    wrap.className = "solstice-native-wc no-drag";
    wrap.setAttribute("aria-label", "Window controls");
    wrap.innerHTML = [
      '<button type="button" class="solstice-native-wc-btn" data-native-wc="min" aria-label="Minimize" title="Minimize">',
      '<svg width="10" height="10" viewBox="0 0 10 10" fill="none"><path d="M1.5 5.25H8.5" stroke="currentColor" stroke-width="1.2" stroke-linecap="round"/></svg>',
      "</button>",
      '<button type="button" class="solstice-native-wc-btn" data-native-wc="max" aria-label="Maximize" title="Maximize / Restore">',
      '<svg width="10" height="10" viewBox="0 0 10 10" fill="none"><rect x="1.75" y="1.75" width="6.5" height="6.5" rx="1" stroke="currentColor" stroke-width="1.2"/></svg>',
      "</button>",
      '<button type="button" class="solstice-native-wc-btn is-close" data-native-wc="close" aria-label="Close" title="Close">',
      '<svg width="10" height="10" viewBox="0 0 10 10" fill="none"><path d="M2 2L8 8M8 2L2 8" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/></svg>',
      "</button>"
    ].join("");

    wrap.addEventListener("click", function (ev) {
      var btn = ev.target && ev.target.closest ? ev.target.closest("[data-native-wc]") : null;
      if (!btn) return;
      var act = btn.getAttribute("data-native-wc");
      if (act === "min") api.minimize();
      else if (act === "max") api.toggleMaximize();
      else if (act === "close") api.close();
    });

    var right = host.querySelector(".topbar-right");
    if (right) {
      right.appendChild(wrap);
    } else {
      host.appendChild(wrap);
    }
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", function () {
      ensureFallbackWindowControls();
      try {
        window.dispatchEvent(new CustomEvent("solstice:desktop-ready", { detail: api }));
      } catch (_) {}
    }, { once: true });
  } else {
    ensureFallbackWindowControls();
  }
})();
"#;

pub fn diagnostic_boot_error_html(error_summary: &str) -> String {
    let escaped = error_summary
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>Solstice Studio — Startup Error</title>
  <style>
    * {{ box-sizing: border-box; margin: 0; padding: 0; }}
    body {{
      background: #07080a;
      color: #edeff4;
      font-family: "Segoe UI Variable Text", "Segoe UI", system-ui, sans-serif;
      height: 100vh;
      display: flex;
      flex-direction: column;
      border: 1px solid rgba(255,255,255,0.08);
    }}
    .topbar-inner {{
      height: 44px;
      padding: 0 16px;
      display: flex;
      align-items: center;
      justify-content: space-between;
      background: #0d0f14;
      border-bottom: 1px solid rgba(255,255,255,0.07);
      user-select: none;
    }}
    .title {{ font-weight: 600; font-size: 13px; letter-spacing: 0.02em; color: #e0b05c; }}
    .card {{
      margin: auto;
      max-width: 580px;
      padding: 28px;
      background: #0d0f14;
      border: 1px solid rgba(224, 176, 92, 0.25);
      border-radius: 12px;
    }}
    h1 {{ font-size: 18px; margin-bottom: 10px; color: #edeff4; }}
    p {{ font-size: 13px; line-height: 1.55; color: #a0a7b5; margin-bottom: 14px; }}
    pre {{
      font-family: "Cascadia Mono", Consolas, monospace;
      font-size: 12px;
      padding: 12px;
      border-radius: 8px;
      background: #07080a;
      border: 1px solid rgba(255,255,255,0.08);
      color: #f3a5a8;
      white-space: pre-wrap;
      word-break: break-word;
    }}
  </style>
</head>
<body>
  <header><div class="topbar-inner" data-drag-region><span class="title">SOLSTICE VI — LAUNCHER</span><div class="topbar-right"></div></div></header>
  <section class="card">
    <h1>Solstice Studio Backend Could Not Start</h1>
    <p>Ensure Python 3.10+ and <code>Solstice-Studio\solstice_studio.py</code> are available beside <code>Solstice-Launcher.exe</code>.</p>
    <pre>{escaped}</pre>
  </section>
</body>
</html>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_and_string_ipc_commands() {
        assert_eq!(
            parse_ipc_message(r#"{"cmd":"drag"}"#),
            Some(IpcAction::Drag)
        );
        assert_eq!(
            parse_ipc_message(r#"{"cmd":"minimize"}"#),
            Some(IpcAction::Minimize)
        );
        assert_eq!(
            parse_ipc_message(r#"{"cmd":"toggle_maximize"}"#),
            Some(IpcAction::ToggleMaximize)
        );
        assert_eq!(
            parse_ipc_message(r#"{"action":"toggleMaximize"}"#),
            Some(IpcAction::ToggleMaximize)
        );
        assert_eq!(
            parse_ipc_message(r#"{"cmd":"close"}"#),
            Some(IpcAction::Close)
        );
        assert_eq!(
            parse_ipc_message(r#"{"cmd":"open_folder","kind":"saves"}"#),
            Some(IpcAction::OpenFolder("saves".to_owned()))
        );
        assert_eq!(
            parse_ipc_message("openPath:captures"),
            Some(IpcAction::OpenFolder("captures".to_owned()))
        );
        assert_eq!(
            parse_ipc_message(r#"{"cmd":"resize_drag","zone":"se"}"#),
            Some(IpcAction::ResizeDrag(ResizeZone::SouthEast))
        );
        assert_eq!(parse_ipc_message(""), None);
        assert_eq!(parse_ipc_message(r#"{"cmd":"exec","kind":"calc.exe"}"#), None);
    }

    #[test]
    fn trusted_studio_url_accepts_only_bound_loopback_origin() {
        assert!(is_trusted_studio_url("http://127.0.0.1:17660/", 17660));
        assert!(is_trusted_studio_url("http://127.0.0.1:17660/index.html?tab=mods", 17660));
        assert!(is_trusted_studio_url("about:blank", 17660));

        assert!(!is_trusted_studio_url("http://127.0.0.1:17661/", 17660));
        assert!(!is_trusted_studio_url("http://127.0.0.1:176600/", 17660));
        assert!(!is_trusted_studio_url("https://evil.example/", 17660));
        assert!(!is_trusted_studio_url("http://localhost:17660/", 17660));
    }
}
