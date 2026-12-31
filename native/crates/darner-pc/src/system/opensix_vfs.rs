//! Clean-room native zero-copy **OpenSix `O6LITE1`** virtual tail stitching (`.o6meta` + `.o6tail`).
//!
//! When an OpenSix Lite pack ships `<stem>.o6meta` + `<stem>.o6tail` in `<mods>/` or
//! `<mods>/opensix/`, retail reads below `tail_start_offset` come straight from the read-only
//! game archive (`W:\...\<stem>.rpf`), reads at or past `tail_start_offset` come from
//! `<stem>.o6tail`, and straddling reads are transparently stitched across both handles.
//! Zero 77 GB archive copies, zero writes to the retail folder, and fail-closed on any mismatch.
//!
//! Opt-out: `DARNER_OPENSIX_VFS=0`.

use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

/// Fixed `O6LITE1` header magic (`8` bytes).
pub const MAGIC: &[u8; 8] = b"O6LITE1\0";
/// Fixed `O6LITE1` `.o6meta` file size (`168` bytes).
pub const META_SIZE: usize = 168;
const RPF9_MAGIC: &[u8; 4] = b"9FPR";

/// Parsed 168-byte OpenSix `O6LITE1` metadata header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct O6LiteMeta {
    pub base_rpf_size: u64,
    pub base_filetime: u64,
    pub tail_start_offset: u64,
    pub tail_size: u64,
    pub tail_hash: [u8; 32],
    pub manifest_hash: [u8; 32],
    pub base_header: [u8; 64],
}

impl O6LiteMeta {
    /// Parses a 168-byte `O6LITE1` `.o6meta` buffer and validates structural invariants.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() != META_SIZE {
            return Err(format!("expected {META_SIZE} bytes, got {}", bytes.len()));
        }
        if &bytes[0..8] != MAGIC {
            return Err("invalid O6LITE1 magic".into());
        }
        let u64_at = |off: usize| u64::from_le_bytes(bytes[off..off + 8].try_into().unwrap());
        let base_rpf_size = u64_at(8);
        let base_filetime = u64_at(16);
        let tail_start_offset = u64_at(24);
        let tail_size = u64_at(32);
        if base_rpf_size == 0 || tail_size == 0 {
            return Err(format!("invalid zero size (base={base_rpf_size}, tail={tail_size})"));
        }
        if tail_start_offset > base_rpf_size {
            return Err(format!(
                "tail_start_offset ({tail_start_offset:#x}) exceeds base_rpf_size ({base_rpf_size:#x})"
            ));
        }
        if tail_start_offset.checked_add(tail_size).is_none() {
            return Err("virtual file size overflow".into());
        }
        let mut tail_hash = [0u8; 32];
        tail_hash.copy_from_slice(&bytes[40..72]);
        let mut manifest_hash = [0u8; 32];
        manifest_hash.copy_from_slice(&bytes[72..104]);
        let mut base_header = [0u8; 64];
        base_header.copy_from_slice(&bytes[104..168]);
        Ok(Self { base_rpf_size, base_filetime, tail_start_offset, tail_size, tail_hash, manifest_hash, base_header })
    }

    /// Virtual size presented to RAGE: `max(base_rpf_size, tail_start_offset + tail_size)`.
    #[inline]
    pub fn virtual_size(&self) -> u64 {
        self.base_rpf_size.max(self.tail_start_offset.saturating_add(self.tail_size))
    }

    /// Strict fail-closed validation against the live retail `.rpf` and `.o6tail` file on disk.
    pub fn validate_against(
        &self,
        retail_file_size: u64,
        retail_header: Option<&[u8]>,
        tail_file_size: u64,
    ) -> Result<(), String> {
        if retail_file_size != self.base_rpf_size {
            return Err(format!(
                "base_rpf_size mismatch: meta expects {} B, retail archive is {} B",
                self.base_rpf_size, retail_file_size
            ));
        }
        if tail_file_size < self.tail_size {
            return Err(format!(
                "tail file too short: meta expects {} B, .o6tail is {} B",
                self.tail_size, tail_file_size
            ));
        }
        if &self.base_header[0..4] == RPF9_MAGIC
            && let Some(hdr) = retail_header
            && hdr.len() >= 64
            && hdr[0..64] != self.base_header
        {
            return Err("retail RPF9 64-byte header fingerprint mismatch".into());
        }
        Ok(())
    }
}

/// How a single virtual read `[at, at + len)` maps across the base archive and `.o6tail`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadPlan {
    BaseOnly,
    TailOnly { tail_at: u64 },
    Split { base_len: usize, tail_len: usize },
}

/// Computes the exact zero-copy split plan for `[at, at + len)` against `tail_start_offset`.
#[inline]
pub fn plan_read(at: u64, len: usize, tail_start_offset: u64) -> ReadPlan {
    let end = at.saturating_add(len as u64);
    if end <= tail_start_offset {
        ReadPlan::BaseOnly
    } else if at >= tail_start_offset {
        ReadPlan::TailOnly { tail_at: at - tail_start_offset }
    } else {
        let base_len = (tail_start_offset - at) as usize;
        ReadPlan::Split { base_len, tail_len: len - base_len }
    }
}

/// Whether `DARNER_OPENSIX_VFS` is enabled (ON by default unless `"0"`, `"false"`, or `"off"`).
pub fn enabled_for(val: Option<&str>) -> bool {
    !val.is_some_and(|v| {
        let t = v.trim();
        t == "0" || t.eq_ignore_ascii_case("false") || t.eq_ignore_ascii_case("off")
    })
}

pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled_for(std::env::var("DARNER_OPENSIX_VFS").ok().as_deref()))
}

/// Resolves `<mods>` and `<mods>\opensix` search roots once at startup (0 ns per read).
pub fn search_roots() -> &'static [PathBuf] {
    static ROOTS: OnceLock<Vec<PathBuf>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        let mods_dir = std::env::var_os("DARNER_MODS_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("DARNER_DATA_DIR")
                    .filter(|v| !v.is_empty())
                    .and_then(|d| PathBuf::from(d).parent().map(|p| p.join("mods")))
            })
            .or_else(|| {
                let exe = std::env::current_exe().ok()?;
                let dir = exe.parent()?;
                if dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("native")) {
                    dir.parent().map(|p| p.join("mods"))
                } else {
                    Some(dir.join("mods"))
                }
            });
        match mods_dir {
            Some(m) => vec![m.clone(), m.join("opensix")],
            None => Vec::new(),
        }
    })
}

/// Extracts a safe RPF archive stem from a console path like `g:\levels.rpf` (rejects traversal).
pub fn rpf_stem_from_console_path(console_path: &str) -> Option<String> {
    let bare = [r"\??\", r"\\?\", r"\?\"]
        .iter()
        .find_map(|p| console_path.strip_prefix(p))
        .unwrap_or(console_path);
    let rest = match bare.as_bytes() {
        [letter, b':', ..] if letter.eq_ignore_ascii_case(&b'g') => &bare[2..],
        _ => return None,
    };
    let clean = rest.replace('/', "\\");
    let trimmed = clean.trim_start_matches('\\');
    if trimmed.is_empty() || trimmed.contains('\\') || trimmed.contains(':') || trimmed.contains('\0') {
        return None;
    }
    let p = Path::new(trimmed);
    if p.components().any(|c| !matches!(c, Component::Normal(_))) {
        return None;
    }
    let ext = p.extension()?.to_str()?;
    if !ext.eq_ignore_ascii_case("rpf") {
        return None;
    }
    let stem = p.file_stem()?.to_str()?;
    if stem.is_empty() || stem == "." || stem == ".." {
        return None;
    }
    Some(stem.to_ascii_lowercase())
}

/// Locates `<stem>.o6meta` + `<stem>.o6tail` in `roots` (logs fail-closed if `.o6meta` lacks `.o6tail`).
pub fn find_tail_pair(roots: &[PathBuf], console_path: &str) -> Option<(PathBuf, PathBuf, String)> {
    let stem = rpf_stem_from_console_path(console_path)?;
    for root in roots {
        let meta = root.join(format!("{stem}.o6meta"));
        if meta.is_file() {
            let tail = root.join(format!("{stem}.o6tail"));
            if tail.is_file() {
                return Some((meta, tail, stem));
            }
            tracing::warn!(
                "[solstice] OpenSix O6LITE1 skipped for {stem}.rpf: found {} without matching {}.o6tail (fail-closed)",
                meta.display(),
                stem
            );
            return None;
        }
    }
    None
}
