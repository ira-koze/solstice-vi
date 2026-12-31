//! Auto-managed zero-window Python Studio backend (`CREATE_NO_WINDOW` + Win32 Job Object).

use std::env;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::Value;

#[cfg(windows)]
use crate::win32::JobObject;

pub const DEFAULT_STUDIO_PORT: u16 = 17660;
pub const STUDIO_API_VERSION: u64 = 2;

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct PythonCommand {
    pub program: PathBuf,
    pub prefix_args: Vec<String>,
}

pub struct ManagedStudioBackend {
    pub port: u16,
    pub base_url: String,
    child: Option<Child>,
    #[cfg(windows)]
    job: Option<JobObject>,
}

impl ManagedStudioBackend {
    /// Connects to an already-running Solstice Studio on `preferred_port` (`17660`) if alive,
    /// otherwise spawns a background `CREATE_NO_WINDOW` Job-Object-managed Python backend.
    pub fn ensure_running(
        studio_script: &Path,
        runtime_dir: &Path,
        cache_dir: Option<&Path>,
        preferred_port: u16,
    ) -> Result<Self> {
        if preferred_port != 0 && is_studio_alive(preferred_port, Duration::from_millis(200)) {
            return Ok(Self {
                port: preferred_port,
                base_url: format!("http://127.0.0.1:{preferred_port}/"),
                child: None,
                #[cfg(windows)]
                job: None,
            });
        }

        let port = if preferred_port != 0 && port_can_bind(preferred_port) {
            preferred_port
        } else {
            allocate_ephemeral_port()?
        };

        Self::spawn_on_port(studio_script, runtime_dir, cache_dir, port)
    }

    /// Always spawns a fresh managed backend on `port` (or allocates an ephemeral port if `0`).
    pub fn spawn_on_port(
        studio_script: &Path,
        runtime_dir: &Path,
        cache_dir: Option<&Path>,
        port: u16,
    ) -> Result<Self> {
        if !studio_script.is_file() {
            bail!("Studio script not found at {}", studio_script.display());
        }
        let target_port = if port == 0 {
            allocate_ephemeral_port()?
        } else {
            port
        };

        let exe_dir = env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let py = find_python_interpreter(exe_dir.as_deref())?;

        #[cfg(windows)]
        let job = JobObject::new_kill_on_close()?;

        let mut cmd = Command::new(&py.program);
        cmd.args(&py.prefix_args)
            .arg("-B")
            .arg(studio_script)
            .arg("--no-browser")
            .arg("--port")
            .arg(target_port.to_string())
            .arg("--runtime-dir")
            .arg(runtime_dir)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("PYTHONUTF8", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        if let Some(cache) = cache_dir {
            cmd.arg("--cache-dir").arg(cache);
        }
        if runtime_dir.is_dir() {
            cmd.current_dir(runtime_dir);
        } else if let Some(studio_dir) = studio_script.parent() {
            cmd.current_dir(studio_dir);
        }

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().with_context(|| {
            format!(
                "failed to spawn Solstice Studio backend via {}",
                py.program.display()
            )
        })?;

        #[cfg(windows)]
        if let Err(err) = job.assign_child(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }

        let backend = Self {
            port: target_port,
            base_url: format!("http://127.0.0.1:{target_port}/"),
            child: Some(child),
            #[cfg(windows)]
            job: Some(job),
        };

        backend.wait_until_ready(Duration::from_secs(10))?;
        Ok(backend)
    }

    fn wait_until_ready(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if is_studio_alive(self.port, Duration::from_millis(300)) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(30));
        }
        bail!(
            "Solstice Studio backend on 127.0.0.1:{} did not become ready within {:.1}s",
            self.port,
            timeout.as_secs_f32()
        )
    }

    pub fn shutdown(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        #[cfg(windows)]
        {
            // Dropping the JobObject handle closes it and enforces JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            // across the entire child process tree (e.g. py.exe -> python.exe).
            let _ = self.job.take();
        }
    }
}

impl Drop for ManagedStudioBackend {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn port_can_bind(port: u16) -> bool {
    TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)).is_ok()
}

pub fn allocate_ephemeral_port() -> Result<u16> {
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        .context("failed to allocate ephemeral loopback port")?;
    let port = listener.local_addr()?.port();
    Ok(port)
}

/// Performs a loopback-only HTTP/1.1 GET against `127.0.0.1:{port}{path}` and parses the JSON body.
pub fn http_get_json(port: u16, path: &str, timeout: Duration) -> Result<(u16, Value)> {
    if !path.starts_with('/') {
        bail!("HTTP path must start with '/'");
    }
    let addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .with_context(|| format!("connect 127.0.0.1:{port} failed"))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;

    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes())?;

    let mut raw = Vec::with_capacity(8192);
    stream.read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        bail!("malformed HTTP response from 127.0.0.1:{port}{path}");
    };
    let status_line = head.lines().next().unwrap_or_default();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .context("missing HTTP status code")?;

    let parsed: Value = serde_json::from_str(body.trim())
        .with_context(|| format!("invalid JSON from 127.0.0.1:{port}{path}"))?;
    Ok((status, parsed))
}

pub fn is_studio_alive(port: u16, timeout: Duration) -> bool {
    matches!(
        http_get_json(port, "/api/status", timeout),
        Ok((200, val)) if status_is_compatible(&val)
    )
}

/// An already-running backend is reusable only when it advertises the API
/// contract this launcher's WebView expects. Older Solstice processes can
/// answer `/api/status` while missing newer routes such as `/api/controls`
/// and `/api/saves`, so checking liveness alone is not enough.
pub fn status_is_compatible(status: &Value) -> bool {
    status.get("running").is_some()
        && status
            .get("api_version")
            .and_then(Value::as_u64)
            .is_some_and(|version| version >= STUDIO_API_VERSION)
}

/// Locates a working Python 3.10+ interpreter using `CREATE_NO_WINDOW`, skipping dead
/// WindowsApps Store execution alias stubs.
pub fn find_python_interpreter(exe_dir: Option<&Path>) -> Result<PythonCommand> {
    let mut candidates: Vec<PythonCommand> = Vec::new();

    if let Some(custom) = env::var_os("SOLSTICE_PYTHON") {
        candidates.push(PythonCommand {
            program: PathBuf::from(custom),
            prefix_args: Vec::new(),
        });
    }

    if let Some(dir) = exe_dir {
        for rel in [r"python\pythonw.exe", r"python\python.exe"] {
            let bundled = dir.join(rel);
            if bundled.is_file() {
                candidates.push(PythonCommand {
                    program: bundled,
                    prefix_args: Vec::new(),
                });
            }
        }
    }

    if let Some(windir) = env::var_os("SystemRoot") {
        let py_exe = PathBuf::from(windir).join("py.exe");
        if py_exe.is_file() {
            candidates.push(PythonCommand {
                program: py_exe,
                prefix_args: vec!["-3".to_owned()],
            });
        }
    }

    candidates.push(PythonCommand {
        program: PathBuf::from("py"),
        prefix_args: vec!["-3".to_owned()],
    });
    candidates.push(PythonCommand {
        program: PathBuf::from("python"),
        prefix_args: Vec::new(),
    });
    candidates.push(PythonCommand {
        program: PathBuf::from("pythonw"),
        prefix_args: Vec::new(),
    });

    for candidate in candidates {
        if probe_python_310(&candidate) {
            return Ok(candidate);
        }
    }

    bail!("Python 3.10+ runtime was not found (checked SOLSTICE_PYTHON, py -3, python, pythonw)")
}

fn probe_python_310(candidate: &PythonCommand) -> bool {
    let mut cmd = Command::new(&candidate.program);
    cmd.args(&candidate.prefix_args)
        .args([
            "-B",
            "-c",
            "import sys; raise SystemExit(0 if sys.version_info >= (3, 10) else 1)",
        ])
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd.status().is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_legacy_status_without_api_version() {
        let legacy = json!({"running": false, "pid": null, "log_seq": 1670});
        assert!(!status_is_compatible(&legacy));
    }

    #[test]
    fn rejects_older_api_version() {
        let older = json!({"running": false, "api_version": STUDIO_API_VERSION - 1});
        assert!(!status_is_compatible(&older));
    }

    #[test]
    fn accepts_current_status_contract() {
        let current = json!({"running": false, "api_version": STUDIO_API_VERSION});
        assert!(status_is_compatible(&current));
    }
}
