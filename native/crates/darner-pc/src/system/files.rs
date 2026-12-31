//! The game's files (docs/PC_SYSTEM.md, "Files"): where its drives are on this machine, how a file is opened and read, and what lies where in a
//! packed one.
//!
//! The engine keeps every file open it has once opened, and knows it by an object ([`GameFile`]) that is made here. A packed file is cut into
//! blocks, each packed for itself; a table at its beginning says where they are.

use std::collections::HashSet;
use std::ffi::{CStr, c_char};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::{AcqRel, Acquire, Relaxed, Release}};
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_HANDLE_EOF, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetFileAttributesW, GetFileInformationByHandle, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING, ReadFile,
};
use windows_sys::Win32::System::IO::OVERLAPPED;
#[cfg(test)]
use windows_sys::Win32::System::Threading::CreateEventW;
use windows_sys::Win32::System::Threading::SetEvent;

use super::imports::Ours;
use super::reads::{self, Packing, Read, Source};

#[path = "opensix_vfs.rs"]
pub(super) mod opensix_vfs;

/// What the engine calls a drive, and the folder in its place.
pub(super) struct Drive {
    letter: u8,
    folder: Vec<u16>,
}

impl Drive {
    pub(super) fn new(letter: u8, folder: &Path) -> Drive {
        let mut folder: Vec<u16> = folder.as_os_str().encode_wide().collect();
        while folder.last().is_some_and(|&end| end == u16::from(b'\\') || end == u16::from(b'/')) {
            folder.pop();
        }
        Drive { letter, folder }
    }
}

/// The game's own (`g`), and the one for what it needs only for a while (`t`).
static DRIVES: OnceLock<[Drive; 2]> = OnceLock::new();

/// How many words the engine has room for in a path, with its end.
const ROOM: usize = 256;

/// A path of the engine's in the way the console spells it.
fn spelled(path: &str) -> String {
    // (`xg:` and `xd:` are `g:` and `d:`.)
    let path = if path.starts_with("xg:") || path.starts_with("xd:") { &path[1..] } else { path };
    path.replace('/', "\\")
}

/// Checks whether `DARNER_MODS_OVERRIDE` is enabled (ON by default unless `"0"`, `"false"`, or `"off"`).
fn mods_override_enabled_for(val: Option<&str>) -> bool {
    !val.is_some_and(|v| {
        let t = v.trim();
        t == "0" || t.eq_ignore_ascii_case("false") || t.eq_ignore_ascii_case("off")
    })
}

fn mods_override_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| mods_override_enabled_for(std::env::var("DARNER_MODS_OVERRIDE").ok().as_deref()))
}

/// Resolves the active `mods\` directory once at process startup (0 ns per read!).
fn mods_base_root() -> Option<&'static Path> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    ROOT.get_or_init(|| {
        if let Some(dir) = std::env::var_os("DARNER_MODS_DIR").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(dir));
        }
        if let Some(data) = std::env::var_os("DARNER_DATA_DIR").filter(|v| !v.is_empty()) {
            let p = PathBuf::from(data);
            if let Some(parent) = p.parent() {
                return Some(parent.join("mods"));
            }
        }
        let exe = std::env::current_exe().ok()?;
        let exe_dir = exe.parent()?;
        // `darner-native.exe` lives under `<runtime>\native\`; prefer `<runtime>\mods` if present.
        if exe_dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("native"))
            && let Some(parent) = exe_dir.parent()
        {
            return Some(parent.join("mods"));
        }
        Some(exe_dir.join("mods"))
    })
    .as_deref()
}

/// Resolves the virtual `mods\override\` directory once at process startup (0 ns per read!).
fn mods_override_root() -> Option<&'static Path> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    ROOT.get_or_init(|| mods_base_root().map(|b| b.join("override"))).as_deref()
}

/// Resolves the `vicerpf` rebuilt-archive directory (`mods\rpf\`) once at process startup.
fn mods_rpf_root() -> Option<&'static Path> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    ROOT.get_or_init(|| mods_base_root().map(|b| b.join("rpf"))).as_deref()
}

/// Sanitizes a relative game-drive (`g:\...`) path for `mods\override\` lookup.
/// Strictly rejects `..`, `.`, drive colons, NUL bytes, and empty paths so no lookup can ever
/// escape `mods\override\`.
fn safe_override_rel(rest: &str) -> Option<PathBuf> {
    let clean = rest.replace('/', "\\");
    let trimmed = clean.trim_start_matches('\\');
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.contains(':') {
        return None;
    }
    let mut out = PathBuf::new();
    for seg in trimmed.split('\\') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return None;
        }
        out.push(seg);
    }
    if out.components().any(|c| !matches!(c, Component::Normal(_))) {
        return None;
    }
    Some(out)
}

fn log_override_once(rel: &str) {
    static LOGGED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let set = LOGGED.get_or_init(|| Mutex::new(HashSet::new()));
    let key = rel.to_ascii_lowercase();
    if set.lock().unwrap_or_else(|e| e.into_inner()).insert(key) {
        tracing::info!("[solstice] RPF9 virtual override active: {rel}");
    }
}

/// Rejects truncated/half-copied `.rpf` archives (empty or starting with 4 zero bytes),
/// matching `vicerpf_mods.dll`'s safety guard so a damaged rebuild falls back cleanly to stock.
fn valid_rpf_override(candidate: &Path) -> bool {
    if !candidate.extension().is_some_and(|e| e.eq_ignore_ascii_case("rpf")) {
        return true;
    }
    use std::io::Read as _;
    let Ok(mut f) = std::fs::File::open(candidate) else {
        return false;
    };
    let mut head = [0u8; 4];
    f.read_exact(&mut head).is_ok() && head != [0u8; 4]
}

fn try_override_in_root(root: &Path, rel: &Path, check_rpf_header: bool) -> Option<Vec<u16>> {
    let candidate = root.join(rel);
    let wide_nul: Vec<u16> = candidate.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: NUL-terminated UTF-16 path query.
    let attrs = unsafe { GetFileAttributesW(wide_nul.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES || (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
        return None;
    }
    // Canonical boundary defense against symlink/junction escapes outside the override root.
    let within_root = std::fs::canonicalize(root)
        .ok()
        .zip(std::fs::canonicalize(&candidate).ok())
        .is_some_and(|(r, c)| c.starts_with(&r));
    if !within_root {
        return None;
    }
    if check_rpf_header && !valid_rpf_override(&candidate) {
        return None;
    }
    let mut wide = wide_nul;
    wide.pop();
    Some(wide)
}

/// Resolves a console path against `drives`, optionally redirecting `g:\<rest>` first to
/// `override_dir` (`mods\override\`) and then to `rpf_dir` (`mods\rpf\`, for `vicerpf` rebuilt
/// archives like `script.rpf` / `common.rpf`), leaving `W:\` 100% read-only.
/// Returns `(wide_path_without_nul, matched_override_label)`.
fn resolve_with_overrides(
    drives: &[Drive],
    spelled: &str,
    override_dir: Option<&Path>,
    rpf_dir: Option<&Path>,
    enabled: bool,
) -> (Vec<u16>, Option<String>) {
    let bare = [r"\??\", r"\\?\", r"\?\"].iter().find_map(|start| spelled.strip_prefix(start)).unwrap_or(spelled);
    let drive = match bare.as_bytes() {
        [letter, b':', ..] => {
            let low = letter.to_ascii_lowercase();
            drives.iter().find(|drive| drive.letter == low).map(|d| (low, d))
        }
        _ => None,
    };
    if let Some((letter, drive)) = drive {
        let rest = bare[2..].trim_start_matches('\\');
        if enabled
            && letter == b'g'
            && let Some(rel) = safe_override_rel(rest)
        {
            if let Some(root) = override_dir
                && let Some(wide) = try_override_in_root(root, &rel, false)
            {
                return (wide, Some(rel.to_string_lossy().into_owned()));
            }
            if let Some(root) = rpf_dir
                && let Some(wide) = try_override_in_root(root, &rel, true)
            {
                return (wide, Some(format!(r"rpf\{}", rel.to_string_lossy())));
            }
        }
        let path: Vec<u16> = drive.folder.iter().copied().chain("\\".encode_utf16()).chain(rest.encode_utf16()).collect();
        return (path, None);
    }
    (spelled.encode_utf16().collect(), None)
}

/// Backwards-compatible single-root helper for unit tests targeting `mods\override\` alone.
#[cfg(test)]
fn resolve_with_override(drives: &[Drive], spelled: &str, override_dir: Option<&Path>, enabled: bool) -> (Vec<u16>, Option<String>) {
    resolve_with_overrides(drives, spelled, override_dir, None, enabled)
}

/// Where that is on this machine (honoring Solstice `mods\override\` and `vicerpf` `mods\rpf\` for `g:\` files).
fn real(drives: &[Drive], spelled: &str) -> Vec<u16> {
    let (wide, hit) = resolve_with_overrides(drives, spelled, mods_override_root(), mods_rpf_root(), mods_override_enabled());
    if let Some(rel) = hit {
        log_override_once(&rel);
    }
    wide
}

fn drives() -> &'static [Drive] {
    DRIVES.get().map_or(&[], |drives| drives)
}

/// Lock-free per-thread handle cache backed by an overflow pool.
/// Eliminates the `2x Mutex::lock()` contention per read (~74,000 lock ops / 10s driving burst) while closing every
/// open `HANDLE` deterministically on [`Drop`] and invalidating stale handles cleanly on [`File::anew`].
const HANDLE_SLOTS: usize = 32;
static NEXT_THREAD_SLOT: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn thread_slot() -> usize {
    thread_local! {
        static SLOT: usize = NEXT_THREAD_SLOT.fetch_add(1, Relaxed);
    }
    SLOT.with(|&s| s % HANDLE_SLOTS)
}

struct HandlePool {
    slots: [AtomicUsize; HANDLE_SLOTS],
    fallback: Mutex<Vec<Handle>>,
    epoch: AtomicU64,
}

impl HandlePool {
    fn new(first: Handle) -> HandlePool {
        HandlePool {
            slots: std::array::from_fn(|_| AtomicUsize::new(0)),
            fallback: Mutex::new(vec![first]),
            epoch: AtomicU64::new(0),
        }
    }

    #[inline]
    fn take(&self) -> (Option<Handle>, u64) {
        let epoch = self.epoch.load(Acquire);
        let mine = thread_slot();
        let raw = self.slots[mine].swap(0, Acquire);
        if raw != 0 {
            return (Some(Handle(raw as HANDLE)), epoch);
        }
        if let Some(h) = self.fallback.lock().unwrap_or_else(|e| e.into_inner()).pop() {
            return (Some(h), epoch);
        }
        // Cold path (first read of a thread): steal an idle handle from another slot before calling CreateFileW,
        // bounding open OS handles strictly to peak concurrent readers.
        for offset in 1..HANDLE_SLOTS {
            let stolen = self.slots[(mine + offset) % HANDLE_SLOTS].swap(0, Acquire);
            if stolen != 0 {
                return (Some(Handle(stolen as HANDLE)), epoch);
            }
        }
        (None, epoch)
    }

    #[inline]
    fn put(&self, handle: Handle, epoch: u64) {
        if self.epoch.load(Acquire) != epoch {
            return;
        }
        let raw = handle.0 as usize;
        if raw != 0 && self.slots[thread_slot()].compare_exchange(0, raw, Release, Relaxed).is_ok() {
            std::mem::forget(handle);
            return;
        }
        self.fallback.lock().unwrap_or_else(|e| e.into_inner()).push(handle);
    }

    fn reset(&self, fresh: Handle) {
        self.epoch.fetch_add(1, AcqRel);
        for slot in &self.slots {
            let raw = slot.swap(0, AcqRel);
            if raw != 0 {
                drop(Handle(raw as HANDLE));
            }
        }
        *self.fallback.lock().unwrap_or_else(|e| e.into_inner()) = vec![fresh];
    }

    #[cfg(test)]
    fn lock(&self) -> Result<HandlePoolCount, ()> {
        let in_slots = self.slots.iter().filter(|s| s.load(Acquire) != 0).count();
        let in_fallback = self.fallback.lock().unwrap_or_else(|e| e.into_inner()).len();
        Ok(HandlePoolCount(in_slots + in_fallback))
    }
}

impl Drop for HandlePool {
    fn drop(&mut self) {
        for slot in &self.slots {
            let raw = slot.swap(0, AcqRel);
            if raw != 0 {
                drop(Handle(raw as HANDLE));
            }
        }
    }
}

#[cfg(test)]
struct HandlePoolCount(usize);

#[cfg(test)]
impl HandlePoolCount {
    fn len(&self) -> usize {
        self.0
    }
}

/// Attached OpenSix `O6LITE1` virtual tail file served zero-copy for offsets `>= start`.
struct TailMount {
    start: u64,
    file: Box<File>,
}

/// A file that is open for reading at any place, by any number of threads at once.
pub(super) struct File {
    /// Handles nobody reads with just now. They are not for overlapped reads, so that the reading thread itself waits for the drive: with an
    /// overlapped one Windows leaves that to threads of its own if it has not got the bytes in memory, and on a busy processor such a read took five
    /// times as long. A mod that changes what is read ([`crate::mods::file_reads`]) needs reads that have ended when Windows answers, too.
    /// (With one such handle Windows makes one read wait for the other, so there are as many as there were reads at once. Always `Some` since `4fa35c61`.)
    at_once: Option<HandlePool>,
    /// Optional OpenSix `O6LITE1` virtual tail stitched zero-copy past `tail.start`.
    tail: Option<TailMount>,
    /// Where it is, for Windows; it ends with a nought.
    path: Box<[u16]>,
    /// As the engine spells it, in small letters.
    pub(super) name: Box<str>,
    pub(super) bytes: u64,
    /// When it was last written.
    pub(super) time: u64,
}

/// A handle of our own.
struct Handle(HANDLE);
// SAFETY: Windows' handle, which any thread may use.
unsafe impl Send for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: its own.
        unsafe { CloseHandle(self.0) };
    }
}

impl File {
    /// `path` ends with a nought.
    pub(super) fn open(path: &[u16], name: &str) -> io::Result<File> {
        let handle = Self::opened(path)?;
        // SAFETY: a structure of numbers.
        let mut about: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the file's handle, and room for the answer.
        if unsafe { GetFileInformationByHandle(handle.0, &mut about) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let long = |high: u32, low: u32| u64::from(high) << 32 | u64::from(low);
        Ok(File {
            at_once: Some(HandlePool::new(handle)),
            tail: None,
            path: path.into(),
            name: name.to_lowercase().into(),
            bytes: long(about.nFileSizeHigh, about.nFileSizeLow),
            time: long(about.ftLastWriteTime.dwHighDateTime, about.ftLastWriteTime.dwLowDateTime),
        })
    }

    /// Opens `path` and, if `enabled` and a validated OpenSix `O6LITE1` `.o6meta` + `.o6tail` pair
    /// exists in `roots` for `name`, attaches it zero-copy and updates `bytes` to the virtual size.
    /// Fails closed cleanly to the unmodified retail archive on any size/magic/header mismatch.
    pub(super) fn open_with_opensix(path: &[u16], name: &str, roots: &[PathBuf], enabled: bool) -> io::Result<File> {
        let mut base = Self::open(path, name)?;
        if !enabled {
            return Ok(base);
        }
        let Some((meta_path, tail_path, stem)) = opensix_vfs::find_tail_pair(roots, name) else {
            return Ok(base);
        };
        let meta_bytes = match std::fs::read(&meta_path) {
            Ok(b) => b,
            Err(why) => {
                tracing::warn!("[solstice] OpenSix O6LITE1 skipped for {stem}.rpf: cannot read {}: {why}", meta_path.display());
                return Ok(base);
            }
        };
        let meta = match opensix_vfs::O6LiteMeta::parse(&meta_bytes) {
            Ok(m) => m,
            Err(why) => {
                tracing::warn!("[solstice] OpenSix O6LITE1 skipped for {stem}.rpf: {why}");
                return Ok(base);
            }
        };
        let mut hdr64 = [0u8; 64];
        let hdr_opt = if base.bytes >= 64 && base.read_raw(0, &mut hdr64).is_ok() {
            Some(&hdr64[..])
        } else {
            None
        };
        let tail_wide: Vec<u16> = tail_path.as_os_str().encode_wide().chain([0]).collect();
        let tail_name = format!("{name}.o6tail");
        let tail_file = match Self::open(&tail_wide, &tail_name) {
            Ok(f) => f,
            Err(why) => {
                tracing::warn!("[solstice] OpenSix O6LITE1 skipped for {stem}.rpf: cannot open {}: {why}", tail_path.display());
                return Ok(base);
            }
        };
        if let Err(why) = meta.validate_against(base.bytes, hdr_opt, tail_file.bytes) {
            tracing::warn!("[solstice] OpenSix O6LITE1 fail-closed for {stem}.rpf: {why}");
            return Ok(base);
        }
        let v_size = meta.virtual_size();
        tracing::info!(
            "[solstice] OpenSix O6LITE1 virtual tail active: {stem}.rpf (base={:.2} GiB, tail_at={:#x}, tail={:.2} MiB -> virtual={:.2} GiB, zero copy)",
            base.bytes as f64 / (1024.0 * 1024.0 * 1024.0),
            meta.tail_start_offset,
            meta.tail_size as f64 / (1024.0 * 1024.0),
            v_size as f64 / (1024.0 * 1024.0 * 1024.0),
        );
        base.bytes = v_size;
        base.tail = Some(TailMount { start: meta.tail_start_offset, file: Box::new(tail_file) });
        Ok(base)
    }

    #[cfg(test)]
    fn open_for(path: &[u16], name: &str, _at_once: bool) -> io::Result<File> {
        Self::open(path, name)
    }

    fn opened(path: &[u16]) -> io::Result<Handle> {
        assert_eq!(path.last(), Some(&0));
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        // SAFETY: a path with its end.
        let handle = unsafe {
            CreateFileW(path.as_ptr(), GENERIC_READ, share, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut())
        };
        if handle == INVALID_HANDLE_VALUE { Err(io::Error::last_os_error()) } else { Ok(Handle(handle)) }
    }

    /// Opens it once more. A handle for a drive that went stays dead, though the drive is back and has the same letter. (Others may be reading with the
    /// old one just now: it stays open. That is seldom.)
    fn anew(&self) {
        match File::open(&self.path, &self.name) {
            Ok(same) if (same.bytes, same.time) == (self.bytes, self.time) => {
                if let (Some(handles), Ok(fresh)) = (&self.at_once, Self::opened(&self.path)) {
                    handles.reset(fresh);
                }
                tracing::info!("files: {} is opened anew", self.name);
            }
            Ok(_) => tracing::warn!("files: {} is another file by now", self.name),
            Err(why) => tracing::info!(%why, "files: {} cannot be opened anew yet", self.name),
        }
    }

    /// All of `out`, from the file's byte `at` on. Transparently stitches OpenSix `O6LITE1` virtual
    /// tail reads when attached; zero overhead when no tail is present.
    pub(super) fn read(&self, at: u64, out: &mut [u8]) -> io::Result<()> {
        if let Some(tail) = &self.tail {
            return match opensix_vfs::plan_read(at, out.len(), tail.start) {
                opensix_vfs::ReadPlan::BaseOnly => self.read_raw(at, out),
                opensix_vfs::ReadPlan::TailOnly { tail_at } => tail.file.read_raw(tail_at, out),
                opensix_vfs::ReadPlan::Split { base_len, .. } => {
                    self.read_raw(at, &mut out[..base_len])?;
                    tail.file.read_raw(0, &mut out[base_len..])
                }
            };
        }
        self.read_raw(at, out)
    }

    fn read_raw(&self, mut at: u64, mut out: &mut [u8]) -> io::Result<()> {
        let mut pauses = PAUSES.into_iter();
        while !out.is_empty() {
            match self.some(at, out) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => {
                    out = &mut out[n..];
                    at += n as u64;
                }
                Err(why) => {
                    let Some(pause) = pauses.next().filter(|&pause| pause <= PASSES || is_gone(&why)) else { return Err(why) };
                    if AGAIN.fetch_add(1, Relaxed) == 0 {
                        tracing::warn!(%why, "files: {} at {at:#x} cannot be read just now; it is tried again (counted from here on)", self.name);
                    }
                    std::thread::sleep(Duration::from_millis(pause));
                    if pause >= ANEW {
                        self.anew();
                    }
                }
            }
        }
        Ok(())
    }

    fn some(&self, at: u64, out: &mut [u8]) -> io::Result<usize> {
        /// (Windows counts them with 32 bits.)
        const MOST: usize = 1 << 30;
        let handles = self.at_once.as_ref().expect("file always has handle pool");
        let (one, epoch) = handles.take();
        let one = one.map_or_else(|| Self::opened(&self.path), Ok)?;
        if crate::engine::fast_startup::active()
            && is_shaders_rpf(&self.name)
            && crate::engine::fast_startup::shaders::copy(one.0, at, out)
        {
            handles.put(one, epoch);
            return Ok(out.len());
        }
        // SAFETY: a structure of numbers and nothing.
        let mut place: OVERLAPPED = unsafe { std::mem::zeroed() };
        place.Anonymous.Anonymous.Offset = at as u32;
        place.Anonymous.Anonymous.OffsetHigh = (at >> 32) as u32;
        let mut n = 0;
        // SAFETY: a handle nobody else has now, of a file that was not opened for overlapped reads: the read has ended when Windows answers.
        if unsafe { ReadFile(one.0, out.as_mut_ptr(), out.len().min(MOST) as u32, &mut n, &mut place) } != 0 {
            handles.put(one, epoch);
            return Ok(n as usize);
        }
        let why = io::Error::last_os_error();
        if why.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) {
            handles.put(one, epoch);
            return Ok(0);
        }
        Err(why)
    }
}

fn is_shaders_rpf(name: &str) -> bool {
    name.rsplit(['\\', '/']).next().is_some_and(|base| base.eq_ignore_ascii_case("shaders.rpf"))
}

/// How long it waits before it reads again what could not be read, in milliseconds, each time: a drive wakes up, a cable was touched, or Windows had
/// no memory for the read just then (error 1450). The engine takes noughts for data, so one such moment would be a hole in the world, or its end.
const PAUSES: [u64; 7] = [0, 20, 100, 400, 1500, 3000, 5000];
/// Behind a pause as long as this, the file is opened anew as well.
const ANEW: u64 = 400;
/// A longer pause than this is only for a drive that went: it may come back. What a drive cannot read it will not read in five seconds either.
const PASSES: u64 = 1500;

fn is_gone(why: &io::Error) -> bool {
    // (Windows' names: INVALID_HANDLE, NOT_READY, DEV_NOT_EXIST, NETNAME_DELETED, NO_SUCH_DEVICE, FILE_INVALID, IO_DEVICE, DEVICE_NOT_CONNECTED.)
    [6, 21, 55, 64, 433, 1006, 1117, 1167].map(Some).contains(&why.raw_os_error())
}

/// How often that was.
pub(super) static AGAIN: AtomicU64 = AtomicU64::new(0);

/// A file of the game's, as the engine knows it.
#[repr(C)]
pub(super) struct GameFile {
    file: &'static File,
    /// How many bytes it has, unpacked.
    bytes: u64,
    time: u64,
    /// Where the engine reads next.
    next: u64,
    /// Of a packed one: a word for each block, and one for where the last one ends.
    table: *const u64,
    entries: u32,
    _0: u32,
    /// (The console's handle of one that is not packed: nobody but the engine's reading function had it.)
    handle: HANDLE,
    /// The file's first bytes, or what stands behind a packed one's table: not how it begins.
    mark: [u8; 16],
}

// SAFETY: made once and never changed but for `next`, which is the engine's; the table is there for good.
unsafe impl Send for GameFile {}
unsafe impl Sync for GameFile {}

/// How a packed file begins.
const PACKED: &[u8; 4] = b"RDS5";
/// What is before its table.
const BEFORE: usize = 16;
/// The engine counts places in files by so many bytes, and places in what is unpacked by so many.
const STEP: u64 = 256;
const PART: u64 = 4096;

/// One block of a packed file: where it lies, how many bytes that are, and what they are once unpacked: from which byte of the whole on, how many.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Block {
    place: u64,
    stored: u64,
    first: u64,
    bytes: u64,
    packing: Option<Packing>,
}

impl Block {
    /// The one between two words of the table.
    fn between(word: u64, next: u64) -> Block {
        let place = |word: u64| (word & 0x3FF_FFFF) * STEP;
        let first = |word: u64| (word >> 30 & 0x3F_FFFF) * PART;
        let packing = match word >> 26 & 0xF {
            0 => Some(Packing::None),
            blocks @ 1..=7 => Some(Packing::Blocks(blocks as u8)),
            8 | 10 | 14 | 15 => Some(Packing::Stream),
            // (With something else done to the bytes before. No file of the game's has any.)
            _ => None,
        };
        // (The last bytes a packed one has room for may be none of it.)
        let unused = if packing == Some(Packing::None) { 0 } else { word >> 52 };
        Block {
            place: place(word),
            stored: place(next).saturating_sub(place(word)).saturating_sub(unused),
            first: first(word),
            bytes: first(next).saturating_sub(first(word)),
            packing,
        }
    }
}

/// How much of a file that is not packed is read at once.
const PIECE: u64 = 128 << 20;

impl GameFile {
    /// Makes the engine's object of a file.
    fn new(file: File) -> io::Result<GameFile> {
        let mut start = vec![0; file.bytes.min(PART) as usize];
        file.read(0, &mut start)?;
        let sixteen = |bytes: &[u8]| {
            let mut first = [0; 16];
            first[..bytes.len().min(16)].copy_from_slice(&bytes[..bytes.len().min(16)]);
            first
        };
        let (bytes, time) = (file.bytes, file.time);
        let file: &'static File = Box::leak(Box::new(file));
        let mut made =
            GameFile { file, bytes, time, next: 0, table: std::ptr::null(), entries: 0, _0: 0, handle: INVALID_HANDLE_VALUE, mark: sixteen(&start) };
        if start.len() >= BEFORE && start.starts_with(PACKED) {
            let word = |at: usize| u64::from_le_bytes(start[at..at + 8].try_into().unwrap_or_default());
            let entries = (word(0) >> 32) as u32;
            let table = BEFORE + entries as usize * 8;
            if entries < 2 || (table + 16) as u64 > bytes {
                return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a table of {entries} blocks does not fit into it")));
            }
            let mut head = vec![0; table + 16];
            made.file.read(0, &mut head)?;
            let words: Box<[u64]> = head[BEFORE..table].chunks_exact(8).map(|word| u64::from_le_bytes(word.try_into().unwrap_or_default())).collect();
            made.bytes = word(8) & 0xFF_FFFF_FFFF;
            made.entries = entries;
            made.table = Box::leak(words).as_ptr();
            made.mark = sixteen(&head[table..]);
        }
        Ok(made)
    }

    fn table(&self) -> &[u64] {
        if self.table.is_null() {
            return &[];
        }
        // SAFETY: made with so many words, for good.
        unsafe { std::slice::from_raw_parts(self.table, self.entries as usize) }
    }

    /// What has to be read for the bytes of it from `at` on, to go to `to`. Nothing if the file does not have them, or not in that way: what is
    /// packed can only be had whole.
    pub(super) fn reads(&self, mut at: u64, to: usize, bytes: u64) -> Option<Vec<Read>> {
        let (from, end) = (at, at.checked_add(bytes)?);
        let mut reads = Vec::new();
        let table = self.table();
        if table.is_empty() {
            if end > self.bytes {
                return None;
            }
            while at < end {
                let n = (end - at).min(PIECE);
                reads.push(Read { from: Source::File(self.file, at), stored: n as u32, packing: Packing::None, to: to + (at - from) as usize, bytes: n as u32 });
                at += n;
            }
            return Some(reads);
        }
        // The last block that does not begin behind it.
        let mut i = table.partition_point(|word| (word >> 30 & 0x3F_FFFF) <= at / PART).checked_sub(1)?;
        while at < end {
            let block = Block::between(*table.get(i)?, *table.get(i + 1)?);
            let within = at.checked_sub(block.first)?;
            let n = (end - at).min(block.bytes.checked_sub(within)?);
            let packing = block.packing?;
            let whole = within == 0 && n == block.bytes;
            if n == 0 || packing != Packing::None && !whole {
                return None;
            }
            let (place, stored) = if packing == Packing::None { (block.place + within, n) } else { (block.place, block.stored) };
            reads.push(Read {
                from: Source::File(self.file, place),
                stored: u32::try_from(stored).ok()?,
                packing,
                to: to + (at - from) as usize,
                bytes: u32::try_from(n).ok()?,
            });
            at += n;
            i += 1;
        }
        Some(reads)
    }

    pub(super) fn file(&self) -> &'static File {
        self.file
    }
}

/// Said about a file, but not without end.
fn said(what: std::fmt::Arguments) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Relaxed) < 32 {
        tracing::error!("files: {what}");
    }
}

/// With `DARNER_PC_FILES=1` the log says which files are opened, and which would be.
fn listed(what: std::fmt::Arguments) {
    static WANTED: OnceLock<bool> = OnceLock::new();
    if *WANTED.get_or_init(|| std::env::var("DARNER_PC_FILES").is_ok_and(|value| value == "1")) {
        tracing::info!("files: {what}");
    }
}

/// A path of the engine's.
///
/// # Safety
/// `path` is nothing or a text with an end.
unsafe fn path_of(path: *const c_char) -> Option<String> {
    // SAFETY: by the contract.
    (!path.is_null()).then(|| spelled(&unsafe { CStr::from_ptr(path) }.to_string_lossy()))
}

/// The engine wants a path as Windows has it, into its room of [`ROOM`] words.
extern "system" fn path(out: *mut u16, path: *const c_char) -> *mut u16 {
    // SAFETY: the engine's text.
    let mut there = unsafe { path_of(path) }.map(|path| real(drives(), &path)).unwrap_or_default();
    if there.len() >= ROOM {
        said(format_args!("a path is too long for the engine: {}", String::from_utf16_lossy(&there)));
        there.clear();
    }
    there.push(0);
    // SAFETY: the engine's room.
    unsafe { out.copy_from_nonoverlapping(there.as_ptr(), there.len()) };
    out
}

/// What the program asks others for.
pub(super) fn imports() -> Vec<Ours> {
    const NAMES: &str = "api-ms-win-crt-filesystem-l1-1-0.dll";
    const STREAMS: &str = "api-ms-win-crt-stdio-l1-1-0.dll";
    vec![
        ("api-ms-win-core-file-l1-1-0.dll", "GetFileAttributesA", attributes as *const () as usize),
        (NAMES, "_wstat64", about as *const () as usize),
        (NAMES, "remove", remove as *const () as usize),
        (STREAMS, "fopen", open_stream as *const () as usize),
        (STREAMS, "_wfopen", open_wide as *const () as usize),
    ]
}

// (A few parts of the game use files past the engine, as any program in C does, by the engine's names for them. The functions are those of
// Windows' own library for C, for what they give goes to others of it.)

/// A function of Windows' library for C.
macro_rules! of_c {
    ($name:literal: $kind:ty) => {{
        static AT: OnceLock<usize> = OnceLock::new();
        let at = *AT.get_or_init(|| {
            let symbol = darner_pe::ImportSymbol::Name { hint: 0, name: $name.into() };
            super::program::of_windows("ucrtbase.dll", &symbol).expect(concat!("Windows' library for C has ", $name))
        });
        // SAFETY: the function of that name.
        unsafe { std::mem::transmute::<usize, $kind>(at) }
    }};
}

/// Where a file with this name is, with an end.
fn there(name: &str) -> Vec<u16> {
    let there = real(drives(), &spelled(name));
    listed(format_args!("{name}, past the engine: {}", String::from_utf16_lossy(&there)));
    there.into_iter().chain([0]).collect()
}

/// # Safety
/// Nothing, or a text with an end.
unsafe fn wide(text: *const u16) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: the caller's.
    unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(text, (0..).take_while(|&i| *text.add(i) != 0).count())) }
}

extern "C" fn about(name: *const u16, out: *mut std::ffi::c_void) -> i32 {
    // SAFETY: the game's text.
    of_c!("_wstat64": extern "C" fn(*const u16, *mut std::ffi::c_void) -> i32)(there(&unsafe { wide(name) }).as_ptr(), out)
}

extern "C" fn remove(name: *const c_char) -> i32 {
    of_c!("_wremove": extern "C" fn(*const u16) -> i32)(there(&super::text(name).unwrap_or_default()).as_ptr())
}

type Stream = *mut std::ffi::c_void;

extern "C" fn open_wide(name: *const u16, how: *const u16) -> Stream {
    // SAFETY: the game's text.
    of_c!("_wfopen": extern "C" fn(*const u16, *const u16) -> Stream)(there(&unsafe { wide(name) }).as_ptr(), how)
}

extern "C" fn open_stream(name: *const c_char, how: *const c_char) -> Stream {
    let how: Vec<u16> = super::text(how).unwrap_or_default().encode_utf16().chain([0]).collect();
    of_c!("_wfopen": extern "C" fn(*const u16, *const u16) -> Stream)(there(&super::text(name).unwrap_or_default()).as_ptr(), how.as_ptr())
}

/// Whether a file is there: what the engine's settings ask for one by its name in the engine's own way.
extern "system" fn attributes(path: *const c_char) -> u32 {
    // SAFETY: the engine's text.
    let Some(path) = (unsafe { path_of(path) }) else { return INVALID_FILE_ATTRIBUTES };
    let there: Vec<u16> = real(drives(), &path).into_iter().chain([0]).collect();
    // SAFETY: a path with its end.
    unsafe { GetFileAttributesW(there.as_ptr()) }
}

/// Resolves a game path to a NUL-terminated Windows UTF-16 path, substituting the live
/// procedural PC KBM Settings diagram for `data\ttdb\ui\platform.ttpf` or a `mods\override\` file
/// when active. Returns `(wide_path_nul, was_overridden)`.
fn open_target_checked(drives: &[Drive], path: &str) -> (Vec<u16>, bool) {
    if let Some(override_wide) =
        darner_game::prompts::controller_diagram::override_wide_for_path(path.as_bytes())
    {
        return (override_wide, true);
    }
    let (wide, hit) = resolve_with_overrides(drives, path, mods_override_root(), mods_rpf_root(), mods_override_enabled());
    if let Some(rel) = &hit {
        log_override_once(rel);
    }
    (wide.into_iter().chain([0]).collect(), hit.is_some())
}

#[cfg(test)]
fn open_target(drives: &[Drive], path: &str) -> Vec<u16> {
    open_target_checked(drives, path).0
}

/// Opens a file for good. Nothing: there is none.
fn opened(path: *const c_char) -> *const GameFile {
    // SAFETY: the engine's text.
    let Some(path) = (unsafe { path_of(path) }) else { return std::ptr::null() };
    let (there, was_overridden) = open_target_checked(drives(), &path);
    let file = match if was_overridden {
        File::open(&there, &path)
    } else {
        File::open_with_opensix(&there, &path, opensix_vfs::search_roots(), opensix_vfs::enabled())
    } {
        Ok(file) => file,
        // (It asks for many that are not there, by names a part of the game may have.)
        Err(why) => {
            listed(format_args!("{path} is not opened: {why}"));
            return std::ptr::null();
        }
    };
    listed(format_args!("{path} has {} bytes", file.bytes));
    match GameFile::new(file) {
        Ok(file) => Box::leak(Box::new(file)),
        Err(why) => {
            said(format_args!("{path} cannot be read: {why}"));
            std::ptr::null()
        }
    }
}

/// The engine has not opened a file before.
extern "system" fn open(_files: usize, path: *const c_char) -> *const GameFile {
    opened(path)
}

/// A part of many files the engine opens at once: the names, how many, the count of parts that are not done (negative: somebody waits), which of
/// all of them the first one is, and where the files go.
#[repr(C)]
struct Many {
    _0: [u64; 4],
    paths: *const *const c_char,
    count: usize,
    left: *const Left,
    first: usize,
    files: *mut *const GameFile,
}

#[repr(C)]
struct Left {
    parts: std::sync::atomic::AtomicU32,
    _0: u32,
    done: HANDLE,
}

extern "system" fn open_many(many: *const Many) -> u8 {
    // SAFETY: the engine's order to one of its threads, with room for as many files as there are names.
    unsafe {
        let many = &*many;
        for i in 0..many.count {
            many.files.add(many.first + i).write(opened(many.paths.add(i).read()));
        }
        // (Whoever waits goes on once the last part is done, and then this order is gone.)
        let done = (*many.left).done;
        if (*many.left).parts.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 0x8000_0001 {
            SetEvent(done);
        }
    }
    1
}

/// The engine reads a part of a file, and waits for it.
extern "system" fn read(file: *const GameFile, at: u64, out: *mut u8, bytes: u32) {
    // SAFETY: the engine's object, which is there for good.
    let Some(file) = (unsafe { file.as_ref() }) else { return };
    match file.reads(at, out as usize, u64::from(bytes)) {
        // (What did not work is said there, and noughts.)
        Some(reads) => _ = reads::now(reads),
        None => said(format_args!("{}: {bytes} bytes from {at:#x} on cannot be read", file.file.name)),
    }
}

/// The engine starts on the game's files. On the console it asked for the system's service for them here.
extern "system" fn begin() {
    let base = super::base();
    // SAFETY: the engine's object for them gets its functions, and its list of files is made ready by the engine's own function.
    unsafe {
        ((base + DEVICE) as *mut usize).write(base + DEVICE_FUNCTIONS);
        std::mem::transmute::<usize, extern "system" fn()>(base + 0x5A5_AE50)();
    }
}
const DEVICE: usize = 0x78F_5E80;
const DEVICE_FUNCTIONS: usize = 0x62F_C550;

/// (The files stay open until the program is gone.)
extern "system" fn end() {}

/// # Safety
/// `base` is where the game's program is mapped, of the build this is for, and nothing of it runs yet.
pub(super) unsafe fn install(base: usize, folder: &Path, temporary: &Path) -> Result<(), String> {
    if DRIVES.set([Drive::new(b'g', folder), Drive::new(b't', temporary)]).is_err() {
        return Err("the game's files are installed already".into());
    }
    let replace = |what: &str, rva: usize, entry: &[u8], ours: usize| {
        // SAFETY: a function of the build's, compared with how it begins, and ours takes what it takes.
        unsafe { darner_loader::replace(base + rva, entry, ours) }.map_err(|e| format!("the game's files, {what} at +{rva:x}: {e}"))
    };
    const MANY: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54];
    replace("paths", 0x113_48F0, &[0x56, 0x57, 0x48, 0x81, 0xEC, 0x38, 0x01, 0x00, 0x00], path as *const () as usize)?;
    replace("the beginning", 0x1D8_E4D0, &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x8D, 0x05, 0x75, 0xE0, 0x56, 0x04], begin as *const () as usize)?;
    replace("the end", 0x28C_B1E0, &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x8D, 0x0D, 0x35, 0xAC, 0x02, 0x05], end as *const () as usize)?;
    replace("a file", 0x28C_8BE0, &[0x56, 0x48, 0x81, 0xEC, 0x30, 0x02, 0x00, 0x00], open as *const () as usize)?;
    replace("many files", 0x28C_9CD0, &MANY, open_many as *const () as usize)?;
    replace("reading", 0x31_3FC0, &MANY, read as *const () as usize)
}

#[cfg(test)]
#[path = "files_tests.rs"]
pub(super) mod tests;

#[cfg(test)]
mod kbm_diagram_intercept_tests {
    use super::*;

    #[test]
    fn open_target_intercepts_platform_ttpf_with_valid_rds5_gamefile_and_leaves_others() {
        let fake_drives = [Drive::new(b'g', Path::new(r"C:\fake_game"))];
        let other = open_target(&fake_drives, r"g:\data\ttdb\ui\ttdb_ui.ttpf");
        assert_eq!(other.last(), Some(&0));
        let other_str = String::from_utf16_lossy(&other[..other.len() - 1]);
        assert!(other_str.eq_ignore_ascii_case(r"C:\fake_game\data\ttdb\ui\ttdb_ui.ttpf"), "{other_str}");

        let platform = open_target(&fake_drives, r"g:\data\ttdb\ui\platform.ttpf");
        assert_eq!(platform.last(), Some(&0));
        let platform_str = String::from_utf16_lossy(&platform[..platform.len() - 1]);
        assert!(platform_str.contains("darner-kbm-platform-g"), "{platform_str}");

        // End-to-end check: File::open -> GameFile::new -> GameFile::reads on both RDS5 blocks!
        let file = File::open(&platform, r"g:\data\ttdb\ui\platform.ttpf").expect("open override");
        let game_file = GameFile::new(file).expect("parse RDS5 header");
        assert_eq!(game_file.bytes, 0x81000, "logical size must match 0x1000 ETPF + 0x80000 BC7");
        assert_eq!(game_file.entries, 3);
        let head_reads = game_file.reads(0, 0x1000, 0x1000).expect("block 0 reads");
        assert_eq!(head_reads.len(), 1);
        assert_eq!(head_reads[0].packing, Packing::None);
        assert_eq!(head_reads[0].bytes, 0x1000);
        let body_reads = game_file.reads(0x1000, 0x2000, 0x80000).expect("block 1 reads");
        assert_eq!(body_reads.len(), 1);
        assert_eq!(body_reads[0].packing, Packing::Stream);
        assert_eq!(body_reads[0].bytes, 0x80000);
    }
}
