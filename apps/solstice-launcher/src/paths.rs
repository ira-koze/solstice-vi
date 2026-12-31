//! Runtime/Studio path discovery and strict 5-folder Explorer allowlist.

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Strict allowlist of local directories `window.__SOLSTICE_DESKTOP__.openPath(kind)` can open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderKind {
    Runtime,
    Saves,
    Mods,
    Captures,
    Logs,
}

impl FolderKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "runtime" => Some(Self::Runtime),
            "saves" => Some(Self::Saves),
            "mods" => Some(Self::Mods),
            "captures" => Some(Self::Captures),
            "logs" => Some(Self::Logs),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Runtime => "runtime",
            Self::Saves => "saves",
            Self::Mods => "mods",
            Self::Captures => "captures",
            Self::Logs => "logs",
        }
    }
}

#[derive(Debug, Clone)]
pub struct LauncherPaths {
    pub studio_script: PathBuf,
    pub runtime_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub local_darner_dir: PathBuf,
    pub webview_profile_dir: PathBuf,
}

impl LauncherPaths {
    pub fn discover(explicit_runtime: Option<&Path>) -> Result<Self> {
        let exe_dir = env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let cwd = env::current_dir().ok();
        let studio_script = discover_studio_script(exe_dir.as_deref(), cwd.as_deref())?;
        let runtime_dir = discover_runtime_dir(explicit_runtime, exe_dir.as_deref(), &studio_script);

        let local_appdata = env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| runtime_dir.clone());
        let local_darner_dir = local_appdata.join("darner");
        let webview_profile_dir = local_appdata.join("SolsticeStudio").join("webview2");

        let cache_dir = env::var_os("SOLSTICE_CACHE_DIR")
            .or_else(|| env::var_os("DARNER_CACHE_DIR"))
            .map(PathBuf::from)
            .unwrap_or_else(|| local_darner_dir.join("cache"));

        Ok(Self {
            studio_script,
            runtime_dir,
            cache_dir,
            local_darner_dir,
            webview_profile_dir,
        })
    }

    /// Resolves the target directory for one of the 5 allowlisted folder kinds without ever
    /// mutating or creating files inside `saves`.
    pub fn resolve_allowed_folder(&self, kind: FolderKind) -> PathBuf {
        match kind {
            FolderKind::Runtime => self.runtime_dir.clone(),
            FolderKind::Saves => {
                let title_dir = self.runtime_dir.join("data").join("7952987A");
                let saves = title_dir.join("saves");
                if saves.is_dir() {
                    saves
                } else if title_dir.is_dir() {
                    title_dir
                } else {
                    self.runtime_dir.clone()
                }
            }
            FolderKind::Mods => {
                let mods = self.runtime_dir.join("mods");
                if mods.is_dir() {
                    mods
                } else {
                    self.runtime_dir.clone()
                }
            }
            FolderKind::Captures => {
                let captures = self.cache_dir.join("captures");
                if captures.is_dir() {
                    captures
                } else if self.cache_dir.is_dir() {
                    self.cache_dir.clone()
                } else {
                    self.runtime_dir.clone()
                }
            }
            FolderKind::Logs => {
                let local_logs = self.local_darner_dir.join("logs");
                let runtime_logs = self.runtime_dir.join("logs");
                if local_logs.is_dir() {
                    local_logs
                } else if runtime_logs.is_dir() {
                    runtime_logs
                } else if self.local_darner_dir.is_dir() {
                    self.local_darner_dir.clone()
                } else {
                    self.runtime_dir.clone()
                }
            }
        }
    }
}

pub fn discover_studio_script(exe_dir: Option<&Path>, cwd: Option<&Path>) -> Result<PathBuf> {
    if let Some(override_path) = env::var_os("SOLSTICE_STUDIO_SCRIPT") {
        let p = PathBuf::from(override_path);
        if p.is_file() {
            return Ok(canonical_or_clean(&p));
        }
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    let push_search_roots = |base: &Path, out: &mut Vec<PathBuf>| {
        // Staged inside darner-run\ (Solstice-Launcher.exe beside Solstice-Studio\solstice_studio.py)
        out.push(base.join("Solstice-Studio").join("solstice_studio.py"));
        // Placed directly inside Solstice-Studio\
        out.push(base.join("solstice_studio.py"));
        // Sibling inside apps/
        out.push(base.join("..").join("solstice-studio").join("solstice_studio.py"));
        for ancestor in base.ancestors().take(6) {
            out.push(ancestor.join("Solstice-Studio").join("solstice_studio.py"));
            out.push(ancestor.join("apps").join("solstice-studio").join("solstice_studio.py"));
            out.push(
                ancestor
                    .join("darner-native")
                    .join("apps")
                    .join("solstice-studio")
                    .join("solstice_studio.py"),
            );
            out.push(
                ancestor
                    .join("darner-run")
                    .join("Solstice-Studio")
                    .join("solstice_studio.py"),
            );
        }
    };

    if let Some(dir) = exe_dir {
        push_search_roots(dir, &mut candidates);
    }
    if let Some(dir) = cwd {
        push_search_roots(dir, &mut candidates);
    }

    // Dev build fallbacks when binary runs from D:\darner-launcher-target\{debug,release}\
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    push_search_roots(manifest_dir, &mut candidates);

    for candidate in candidates {
        if candidate.is_file() {
            return Ok(canonical_or_clean(&candidate));
        }
    }

    bail!(
        "Could not locate Solstice-Studio\\solstice_studio.py beside Solstice-Launcher.exe or in ../solstice-studio/"
    )
}

pub fn discover_runtime_dir(
    explicit: Option<&Path>,
    exe_dir: Option<&Path>,
    studio_script: &Path,
) -> PathBuf {
    if let Some(dir) = explicit {
        return canonical_or_clean(dir);
    }
    if let Some(env_dir) = env::var_os("SOLSTICE_RUNTIME_DIR").or_else(|| env::var_os("DARNER_RUN_DIR")) {
        let p = PathBuf::from(env_dir);
        if !p.as_os_str().is_empty() {
            return canonical_or_clean(&p);
        }
    }
    let looks_like_runtime = |dir: &Path| {
        dir.join("darner.exe").is_file() || dir.join("data").join("7952987A").is_dir()
    };

    if let Some(exe_parent) = exe_dir
        && looks_like_runtime(exe_parent)
    {
        return canonical_or_clean(exe_parent);
    }

    if let Some(studio_root) = studio_script.parent() {
        if let Some(parent) = studio_root.parent() {
            if looks_like_runtime(parent) {
                return canonical_or_clean(parent);
            }
            // Dev tree layout: <work>/darner-native/apps/solstice-studio -> <work>/darner-run
            if let Some(repo_parent) = parent.parent().and_then(Path::parent) {
                let sibling_run = repo_parent.join("darner-run");
                if sibling_run.is_dir() {
                    return canonical_or_clean(&sibling_run);
                }
            }
            return canonical_or_clean(parent);
        }
        return canonical_or_clean(studio_root);
    }

    exe_dir
        .map(canonical_or_clean)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Strip `\\?\` verbatim prefix after canonicalization so Python and `explorer.exe` receive normal Win32 paths.
pub fn canonical_or_clean(path: &Path) -> PathBuf {
    match std::fs::canonicalize(path) {
        Ok(canon) => {
            let s = canon.to_string_lossy();
            if let Some(stripped) = s.strip_prefix(r"\\?\") {
                PathBuf::from(stripped)
            } else {
                canon
            }
        }
        Err(_) => path.to_path_buf(),
    }
}

/// Validates `raw_kind` against the strict 5-folder allowlist and opens the resolved local folder
/// in `%SystemRoot%\explorer.exe` with `CREATE_NO_WINDOW`.
pub fn open_allowed_folder(paths: &LauncherPaths, raw_kind: &str) -> Result<PathBuf> {
    let Some(kind) = FolderKind::parse(raw_kind) else {
        bail!("Refusing non-allowlisted folder key: {raw_kind:?}");
    };
    let target = paths.resolve_allowed_folder(kind);
    if !target.is_dir() {
        bail!(
            "Target directory for '{}' does not exist: {}",
            kind.as_str(),
            target.display()
        );
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let windir = env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let explorer = PathBuf::from(windir).join("explorer.exe");
        let program = if explorer.is_file() {
            explorer
        } else {
            PathBuf::from("explorer.exe")
        };
        Command::new(program)
            .arg(&target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .with_context(|| format!("failed to open {} in Explorer", target.display()))?;
    }

    Ok(target)
}

/// Opens an external `https://` URL (e.g. upstream Credits links) in the user's default browser.
/// Strictly refuses `file://`, `http://`, custom schemes, or shell metacharacters.
#[cfg(windows)]
pub fn open_external_https_url(url: &str) -> Result<()> {
    let trimmed = url.trim();
    if !trimmed.starts_with("https://")
        || trimmed.len() > 2048
        || trimmed.chars().any(|c| c.is_control() || matches!(c, '"' | '\'' | '`' | ' '))
    {
        bail!("Refusing non-HTTPS external URL");
    }
    let wide: Vec<u16> = trimmed.encode_utf16().chain(std::iter::once(0)).collect();
    let verb: Vec<u16> = "open\0".encode_utf16().collect();
    // SAFETY: NUL-terminated UTF-16 verb and validated https:// URL with null parameters/directory.
    let rc = unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            wide.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    } as isize;
    if rc <= 32 {
        bail!("ShellExecuteW failed with code {rc}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_accepts_only_five_known_folder_kinds() {
        assert_eq!(FolderKind::parse("runtime"), Some(FolderKind::Runtime));
        assert_eq!(FolderKind::parse(" SAVES "), Some(FolderKind::Saves));
        assert_eq!(FolderKind::parse("Mods"), Some(FolderKind::Mods));
        assert_eq!(FolderKind::parse("captures"), Some(FolderKind::Captures));
        assert_eq!(FolderKind::parse("logs"), Some(FolderKind::Logs));

        for rejected in [
            "",
            "cmd",
            "powershell",
            "..",
            "../saves",
            r"C:\Windows\System32",
            "https://example.com",
            "settings.ini",
        ] {
            assert_eq!(FolderKind::parse(rejected), None, "must reject {rejected:?}");
        }
    }

    #[test]
    fn studio_script_and_runtime_discovery_handle_staged_and_dev_layouts() {
        let scratch = env::temp_dir().join(format!("solstice-launcher-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        let staged_run = scratch.join("darner-run");
        let staged_studio = staged_run.join("Solstice-Studio");
        std::fs::create_dir_all(staged_run.join("data").join("7952987A").join("saves")).unwrap();
        std::fs::create_dir_all(staged_run.join("mods")).unwrap();
        std::fs::create_dir_all(&staged_studio).unwrap();
        let script = staged_studio.join("solstice_studio.py");
        std::fs::write(&script, "# stub\n").unwrap();

        let found_script = discover_studio_script(Some(&staged_run), None).unwrap();
        assert_eq!(found_script, canonical_or_clean(&script));

        let found_runtime = discover_runtime_dir(None, Some(&staged_run), &found_script);
        assert_eq!(found_runtime, canonical_or_clean(&staged_run));

        let lp = LauncherPaths {
            studio_script: found_script,
            runtime_dir: found_runtime.clone(),
            cache_dir: scratch.join("cache"),
            local_darner_dir: scratch.join("local-darner"),
            webview_profile_dir: scratch.join("wv2"),
        };
        assert_eq!(lp.resolve_allowed_folder(FolderKind::Runtime), found_runtime);
        assert_eq!(
            lp.resolve_allowed_folder(FolderKind::Saves),
            found_runtime.join("data").join("7952987A").join("saves")
        );
        assert_eq!(
            lp.resolve_allowed_folder(FolderKind::Mods),
            found_runtime.join("mods")
        );

        let _ = std::fs::remove_dir_all(&scratch);
    }
}
