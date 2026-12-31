//! What the card's compiler made of pipelines, on disk (`docs/PC_RENDER.md`, "Pipelines before play").
//!
//! The compiler takes a fifth of a second for programs it has not seen, for some several seconds; given what came of them the last time it
//! takes some thousandths. The driver keeps such things of its own accord, but no more of them than it likes and no longer. The game has
//! more than 80,000 pipelines, so they are kept here: [`CODE`] has what was made ("blobs"), one behind the other; [`LIST`] has an entry for
//! each, with its name, its place and sums over both. Both files begin with the same [`HEAD`] bytes, which name the card, its driver and
//! the build of Direct3D: nothing of another one's is of use, and with another they begin anew.
//!
//! Both are written at their ends only, a blob before its entry. So what a run leaves that is killed is whole up to some entry, and what
//! stands behind that one is cut off when the files are opened next. Of two entries with a name the later counts.
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::hash::Hasher;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory4};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READONLY, PrefetchVirtualMemory, UnmapViewOfFile,
    WIN32_MEMORY_RANGE_ENTRY,
};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::core::{Interface, w};

use super::fast::Sum;
use crate::system::{Patience, roomy};

pub(super) const CODE: &str = "pipelines.bin";
pub(super) const LIST: &str = "pipelines.list";
const TAG: &[u8; 8] = b"HPCPIPE1";
/// The bytes in front, in both files.
pub(super) const HEAD: usize = 64;
/// An entry: the blob's name (16), its place in the file and its length (8 each), its sum, and the sum of all that (8 each).
const ENTRY: usize = 48;
/// Blobs that wait to be written, at the most. Whoever has one more waits.
const WAITING: usize = 256;
/// Others may read the files, not write them.
const SHARE_READ: u32 = 1;
/// Minimum total entries before automatic duplicate compaction triggers (`> 2x` unique entries, e.g. 835K -> 106K).
const COMPACT_MIN_ENTRIES: usize = 4096;
/// Chunk size (`64 MiB`) for asynchronous `PrefetchVirtualMemory` sequential warm-up of `pipelines.bin`.
const PREFETCH_CHUNK: usize = 64 << 20;

pub(super) type Name = u128;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    at: u64,
    len: u64,
    sum: u64,
}

/// Zero-copy read-only view of the initial `[0..len)` committed prefix of `pipelines.bin`.
/// Appends written during the current session beyond `len` fall back cleanly to `seek_read`, and the view is
/// unmapped in [`Compiled::drop`] after joining the writer thread so subsequent driver-change truncations succeed.
#[derive(Debug)]
pub(super) struct CodeMap {
    at: *const u8,
    len: usize,
}

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug)]
pub(super) struct Aligned16([u8; 16]);

/// A cached PSO blob guaranteed to start at a 16-byte-aligned address (`ptr % 16 == 0`) for
/// `D3D12_CACHED_PIPELINE_STATE::pCachedBlob` (`amdxc64.dll` aligned header/XMM loads).
/// Borrows zero-copy from `CodeMap` whenever `place.at % 16 == 0`, falling back to an `align(16)` heap buffer
/// for legacy unaligned offsets in existing `pipelines.bin` files or post-open `seek_read` blobs.
#[derive(Debug)]
pub(super) enum CachedBlob {
    Mapped { map: Arc<CodeMap>, start: usize, len: usize },
    Aligned { chunks: Vec<Aligned16>, len: usize },
}

impl CachedBlob {
    pub(super) fn from_unaligned(bytes: &[u8]) -> Self {
        let mut chunks = vec![Aligned16([0u8; 16]); bytes.len().div_ceil(16).max(1)];
        if !bytes.is_empty() {
            // SAFETY: `chunks` holds at least `bytes.len()` contiguous initialized bytes at 16-byte alignment.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), chunks.as_mut_ptr().cast::<u8>(), bytes.len());
            }
        }
        CachedBlob::Aligned { chunks, len: bytes.len() }
    }

    #[inline]
    pub(super) fn as_slice(&self) -> &[u8] {
        match self {
            CachedBlob::Mapped { map, start, len } => {
                // SAFETY: `[start..start + len)` was bounds-checked against `map.len`, and `Arc<CodeMap>` keeps the view alive.
                unsafe { std::slice::from_raw_parts(map.at.add(*start), *len) }
            }
            CachedBlob::Aligned { chunks, len } => {
                // SAFETY: `chunks` holds at least `len` initialized bytes at a 16-byte-aligned pointer.
                unsafe { std::slice::from_raw_parts(chunks.as_ptr().cast::<u8>(), *len) }
            }
        }
    }
}

impl std::ops::Deref for CachedBlob {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl PartialEq for CachedBlob {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for CachedBlob {}

impl PartialEq<Vec<u8>> for CachedBlob {
    fn eq(&self, other: &Vec<u8>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl PartialEq<[u8]> for CachedBlob {
    fn eq(&self, other: &[u8]) -> bool {
        self.as_slice() == other
    }
}

// SAFETY: immutable read-only mapped view over committed file bytes that outlive all readers.
unsafe impl Send for CodeMap {}
// SAFETY: as above.
unsafe impl Sync for CodeMap {}

impl CodeMap {
    fn open(file: &File, bytes: u64) -> Option<Arc<CodeMap>> {
        if bytes <= HEAD as u64 {
            return None;
        }
        let len = usize::try_from(bytes).ok()?;
        // SAFETY: read-only mapping of `[0..bytes)` of our open `pipelines.bin`. Closing the section handle leaves the view alive until `UnmapViewOfFile`.
        let at = unsafe {
            let mapping = CreateFileMappingW(HANDLE(file.as_raw_handle()), None, PAGE_READONLY, (bytes >> 32) as u32, bytes as u32, None).ok()?;
            let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, len);
            let _ = CloseHandle(mapping);
            if view.Value.is_null() {
                return None;
            }
            view.Value.cast::<u8>()
        };
        Some(Arc::new(CodeMap { at, len }))
    }

    #[inline]
    fn slice(&self, at: u64, len: u64) -> Option<&[u8]> {
        let start = usize::try_from(at).ok()?;
        let count = usize::try_from(len).ok()?;
        let end = start.checked_add(count)?;
        if end > self.len {
            return None;
        }
        // SAFETY: `[start..end)` lies strictly within the `self.len`-byte mapped view.
        Some(unsafe { std::slice::from_raw_parts(self.at.add(start), count) })
    }
}

impl Drop for CodeMap {
    fn drop(&mut self) {
        // SAFETY: unmaps the view created in `CodeMap::open` once when the last `Arc<CodeMap>` drops.
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at.cast_mut().cast() });
        }
    }
}

/// See the module.
pub(crate) struct Compiled {
    code: Arc<File>,
    mmap: Option<Arc<CodeMap>>,
    known: Arc<RwLock<HashMap<Name, Place>>>,
    /// Names of blobs that wait to be written, paired with a lock-free count so steady-state `has()` skips locking `coming`.
    coming: Arc<RwLock<HashSet<Name>>>,
    coming_len: Arc<AtomicUsize>,
    /// (Gone first when this goes: then the writer writes what waits and ends.)
    to_write: Option<SyncSender<(Name, Vec<u8>)>>,
    writer: Option<JoinHandle<()>>,
    counts: Arc<Counts>,
}

#[derive(Default)]
struct Counts {
    found: AtomicU64,
    refused: AtomicU64,
    damaged: AtomicU64,
    written: AtomicU64,
    bytes: AtomicU64,
    not_written: AtomicU64,
}

/// Which build of Direct3D this process runs with: when it was built and how large it is. (Windows has one, a program may bring a newer one
/// along, and neither takes what the other wrote.) Zero before there is a device.
fn runtime() -> [u8; 8] {
    // SAFETY: a loaded module begins with its headers, and this one stays loaded for as long as there is a device.
    unsafe {
        let Ok(core) = GetModuleHandleW(w!("D3D12Core.dll")) else { return [0; 8] };
        let at = |offset: usize| core.0.cast::<u8>().add(offset).cast::<u32>().read_unaligned();
        let head = at(0x3c) as usize;
        let mut of = [0; 8];
        of[..4].copy_from_slice(&at(head + 8).to_le_bytes());
        of[4..].copy_from_slice(&at(head + 0x50).to_le_bytes());
        of
    }
}

/// The bytes both files begin with, for the card a device is of, the driver it has now and the Direct3D that made it.
pub(super) fn card(device: &ID3D12Device) -> Result<[u8; HEAD], String> {
    // SAFETY: plain queries.
    let (of, driver) = unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory1().map_err(|e| format!("the list of cards: {e}"))?;
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(device.GetAdapterLuid()).map_err(|e| format!("the device's card: {e}"))?;
        (adapter.GetDesc1().map_err(|e| format!("the card's description: {e}"))?, adapter.CheckInterfaceSupport(&IDXGIDevice::IID).unwrap_or(0))
    };
    let mut head = [0; HEAD];
    head[..8].copy_from_slice(TAG);
    for (i, word) in [of.VendorId, of.DeviceId, of.SubSysId, of.Revision].into_iter().enumerate() {
        head[8 + 4 * i..][..4].copy_from_slice(&word.to_le_bytes());
    }
    head[24..32].copy_from_slice(&driver.to_le_bytes());
    head[32..40].copy_from_slice(&runtime());
    Ok(head)
}

fn sum(bytes: &[u8]) -> u64 {
    let mut s = Sum::default();
    s.write(bytes);
    s.write_usize(bytes.len());
    s.finish()
}

/// A name for some bytes: FNV-1a in 128 bits. More can be added to one that is there.
pub(super) fn name(from: Name, bytes: &[u8]) -> Name {
    bytes.iter().fold(from, |n, &b| (n ^ Name::from(b)).wrapping_mul(0x0100_0000_0000_0000_0000_013b))
}

/// Where names begin.
pub(super) const NAMELESS: Name = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;

fn entry(name: Name, p: Place) -> [u8; ENTRY] {
    let mut e = [0; ENTRY];
    e[..16].copy_from_slice(&name.to_le_bytes());
    for (i, n) in [p.at, p.len, p.sum].into_iter().enumerate() {
        e[16 + 8 * i..][..8].copy_from_slice(&n.to_le_bytes());
    }
    let all = sum(&e[..40]);
    e[40..].copy_from_slice(&all.to_le_bytes());
    e
}

fn read_entry(e: &[u8; ENTRY]) -> Option<(Name, Place)> {
    let word = |at: usize| u64::from_le_bytes(e[at..at + 8].try_into().expect("eight bytes"));
    let name = Name::from_le_bytes(e[..16].try_into().expect("sixteen bytes"));
    (word(40) == sum(&e[..40])).then(|| (name, Place { at: word(16), len: word(24), sum: word(32) }))
}

fn write_all(file: &File, mut bytes: &[u8], mut at: u64) -> std::io::Result<()> {
    while !bytes.is_empty() {
        let n = file.seek_write(bytes, at)?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        (bytes, at) = (&bytes[n..], at + n as u64);
    }
    Ok(())
}

fn read_all(file: &File, bytes: &mut [u8], mut at: u64) -> std::io::Result<()> {
    let mut done = 0;
    while done < bytes.len() {
        let n = file.seek_read(&mut bytes[done..], at)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        (done, at) = (done + n, at + n as u64);
    }
    Ok(())
}

fn read_lock<T>(m: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    m.read().unwrap_or_else(|e| e.into_inner())
}

fn write_lock<T>(m: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    m.write().unwrap_or_else(|e| e.into_inner())
}

/// Updates `ready-*.bin` (`HPCDONE7`) markers in `folder` when duplicate-only compaction shrinks `pipelines.list`
/// from `old_list_end` to `new_list_end`, preserving warm-boot `Ready::is()` (`self.kept() >= len`) validity.
fn sync_ready_markers_after_compact(folder: &Path, old_list_end: u64, new_list_end: u64) {
    let Ok(dir) = std::fs::read_dir(folder) else { return };
    for item in dir.flatten() {
        let name = item.file_name();
        let Some(s) = name.to_str() else { continue };
        if !(s.starts_with("ready-") && s.ends_with(".bin")) {
            continue;
        }
        let path = item.path();
        let Ok(mut bytes) = std::fs::read(&path) else { continue };
        // `HPCDONE7` (8 B) + `of: u128` (16 B) + `len: u64` (8 B) = 32 B minimum header.
        if bytes.len() >= 32 && bytes.starts_with(b"HPCDONE7") {
            let stored = u64::from_le_bytes(bytes[24..32].try_into().expect("eight bytes"));
            if stored <= old_list_end && stored > new_list_end {
                bytes[24..32].copy_from_slice(&new_list_end.to_le_bytes());
                let _ = std::fs::write(&path, &bytes);
            }
        }
    }
}

/// Rewrites `pipelines.list` with only the latest unique `(Name, Place)` entries ordered by `Place::at`.
fn compact_list_file(folder: &Path, list: &File, head: &[u8; HEAD], known: &HashMap<Name, Place>, old_list_end: u64) -> std::io::Result<u64> {
    let mut ordered: Vec<(Name, Place)> = known.iter().map(|(&n, &p)| (n, p)).collect();
    ordered.sort_unstable_by_key(|&(_, p)| p.at);
    let new_list_end = (HEAD + ordered.len() * ENTRY) as u64;
    let mut buf = Vec::with_capacity(new_list_end as usize);
    buf.extend_from_slice(head);
    for (name, place) in ordered {
        buf.extend_from_slice(&entry(name, place));
    }
    write_all(list, &buf, 0)?;
    list.sync_data()?;
    list.set_len(new_list_end)?;
    sync_ready_markers_after_compact(folder, old_list_end, new_list_end);
    Ok(new_list_end)
}

impl Compiled {
    /// The files of a folder, for the card and driver `head` names ([`card`]). An error: somebody else writes them, or they cannot be.
    pub(crate) fn open(folder: &Path, head: [u8; HEAD]) -> Result<Compiled, String> {
        Self::open_with_compact_min(folder, head, COMPACT_MIN_ENTRIES)
    }

    fn open_with_compact_min(folder: &Path, head: [u8; HEAD], compact_min: usize) -> Result<Compiled, String> {
        std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        let patience = Patience::of(Duration::from_secs(2));
        let file = |name: &str| {
            let path = folder.join(name);
            let open = || OpenOptions::new().read(true).write(true).create(true).truncate(false).share_mode(SHARE_READ).open(&path);
            patience.with(open).map_err(|e| format!("{}: {e}", path.display()))
        };
        let (code, list) = (file(CODE)?, file(LIST)?);
        let of = |e: std::io::Error| format!("the kept pipelines in {}: {e}", folder.display());
        let heads = [&code, &list].map(|f| {
            let mut have = [0; HEAD];
            read_all(f, &mut have, 0).is_ok() && have == head
        });
        if heads != [true; 2] {
            for f in [&code, &list] {
                f.set_len(0).and_then(|()| write_all(f, &head, 0)).map_err(of)?;
            }
        }
        let code_len = code.metadata().map_err(of)?.len();
        let mut entries = vec![0; (list.metadata().map_err(of)?.len() as usize).saturating_sub(HEAD)];
        read_all(&list, &mut entries, HEAD as u64).map_err(of)?;
        let cap = (entries.len() / ENTRY).min(262_144);
        let mut known = HashMap::with_capacity(cap);
        let (mut whole, mut end) = (0, HEAD as u64);
        for e in entries.as_chunks::<ENTRY>().0 {
            let Some((name, p)) = read_entry(e).filter(|(_, p)| p.at >= HEAD as u64 && p.at.checked_add(p.len).is_some_and(|to| to <= code_len)) else { break };
            known.insert(name, p);
            (whole, end) = (whole + 1, end.max(p.at + p.len));
        }
        let mut list_end = (HEAD + whole * ENTRY) as u64;
        code.set_len(end).and_then(|()| list.set_len(list_end)).map_err(of)?;
        if whole >= compact_min && whole > known.len().saturating_mul(2) {
            if let Ok(compacted_end) = compact_list_file(folder, &list, &head, &known, list_end) {
                tracing::info!(
                    "PC renderer: compacted {} duplicate pipeline list entries ({} -> {} unique, {:.1} -> {:.1} MiB)",
                    whole - known.len(),
                    whole,
                    known.len(),
                    list_end as f64 / (1024.0 * 1024.0),
                    compacted_end as f64 / (1024.0 * 1024.0),
                );
                list_end = compacted_end;
            }
        }

        let mmap = CodeMap::open(&code, end);
        let (code, known, counts) = (Arc::new(code), Arc::new(RwLock::new(known)), Arc::<Counts>::default());
        let coming = Arc::<RwLock<HashSet<Name>>>::default();
        let coming_len = Arc::new(AtomicUsize::new(0));
        let (to_write, waiting) = sync_channel::<(Name, Vec<u8>)>(WAITING);
        let writer = {
            let (code, known, coming, coming_len, counts) = (code.clone(), known.clone(), coming.clone(), coming_len.clone(), counts.clone());
            let folder = folder.to_owned();
            let write = move || {
                let mut room = true;
                for (n, (name, blob)) in waiting.into_iter().enumerate() {
                    if n % 16 == 0 {
                        room = roomy(&folder);
                    }
                    let aligned_at = end.next_multiple_of(16);
                    let pad = (aligned_at - end) as usize;
                    let place = Place { at: aligned_at, len: blob.len() as u64, sum: sum(&blob) };
                    let pad_ok = pad == 0 || write_all(&code, &[0u8; 16][..pad], end).is_ok();
                    if room && pad_ok && write_all(&code, &blob, aligned_at).and_then(|()| write_all(&list, &entry(name, place), list_end)).is_ok() {
                        (end, list_end) = (aligned_at + place.len, list_end + ENTRY as u64);
                        write_lock(&known).insert(name, place);
                        counts.written.fetch_add(1, Relaxed);
                        counts.bytes.fetch_add(place.len, Relaxed);
                    } else {
                        // (No room, most likely. The next one goes to the same place.)
                        counts.not_written.fetch_add(1, Relaxed);
                    }
                    if write_lock(&coming).remove(&name) {
                        coming_len.fetch_sub(1, Relaxed);
                    }
                }
            };
            std::thread::Builder::new().name("pipelines kept".into()).spawn(write).map_err(|e| format!("a thread for pipelines: {e}"))?
        };
        Ok(Compiled { code, mmap, known, coming, coming_len, to_write: Some(to_write), writer: Some(writer), counts })
    }

    /// Asynchronously warms `pipelines.bin` pages into the Windows standby cache via `PrefetchVirtualMemory`
    /// so multi-threaded `pc-ahead` `CreatePipelineState` loads hit RAM instead of faulting scattered disk pages.
    pub(crate) fn read_ahead(&self) {
        let Some(map) = self.mmap.clone() else { return };
        let _ = std::thread::Builder::new().name("pc-pso-prefetch".into()).spawn(move || {
            let mut offset = 0usize;
            while offset < map.len {
                let bytes = (map.len - offset).min(PREFETCH_CHUNK);
                // SAFETY: `[offset..offset + bytes)` lies within `map`, kept alive by `Arc<CodeMap>` for the call.
                unsafe {
                    let entry = WIN32_MEMORY_RANGE_ENTRY { VirtualAddress: map.at.add(offset).cast_mut().cast(), NumberOfBytes: bytes };
                    let _ = PrefetchVirtualMemory(GetCurrentProcess(), &[entry], 0);
                }
                offset += bytes;
            }
        });
    }

    /// Something is kept under a name, or will be soon.
    pub(crate) fn has(&self, name: Name) -> bool {
        (self.coming_len.load(Relaxed) != 0 && read_lock(&self.coming).contains(&name)) || read_lock(&self.known).contains_key(&name)
    }

    /// What was made under a name, guaranteed 16-byte-aligned (`ptr % 16 == 0`) for `pCachedBlob`.
    /// Borrows zero-copy from the `MapViewOfFile` view whenever `place.at` is 16-byte-aligned, falling back
    /// to an `align(16)` heap buffer for legacy unaligned entries or post-open `seek_read` blobs.
    pub(super) fn get(&self, name: Name) -> Option<CachedBlob> {
        let place = *read_lock(&self.known).get(&name)?;
        if let Some(map) = &self.mmap
            && let Some(slice) = map.slice(place.at, place.len)
        {
            if sum(slice) != place.sum {
                self.counts.damaged.fetch_add(1, Relaxed);
                return None;
            }
            self.counts.found.fetch_add(1, Relaxed);
            if (slice.as_ptr() as usize).is_multiple_of(16) {
                return Some(CachedBlob::Mapped { map: map.clone(), start: place.at as usize, len: place.len as usize });
            }
            return Some(CachedBlob::from_unaligned(slice));
        }
        let Ok(len) = usize::try_from(place.len) else {
            self.counts.damaged.fetch_add(1, Relaxed);
            return None;
        };
        let mut chunks = vec![Aligned16([0u8; 16]); len.div_ceil(16).max(1)];
        // SAFETY: `chunks` holds at least `len` initialized contiguous bytes.
        let buf = unsafe { std::slice::from_raw_parts_mut(chunks.as_mut_ptr().cast::<u8>(), len) };
        if read_all(&self.code, buf, place.at).is_err() || sum(buf) != place.sum {
            self.counts.damaged.fetch_add(1, Relaxed);
            return None;
        }
        self.counts.found.fetch_add(1, Relaxed);
        Some(CachedBlob::Aligned { chunks, len })
    }

    /// The driver did not take what was kept: it is made anew, and that is kept in its place.
    pub(super) fn refused(&self) {
        self.counts.refused.fetch_add(1, Relaxed);
    }

    /// Keeps what was made. It is written soon.
    pub(super) fn put(&self, name: Name, blob: Vec<u8>) {
        if blob.is_empty() {
            self.counts.not_written.fetch_add(1, Relaxed);
            return;
        }
        if write_lock(&self.coming).insert(name) {
            self.coming_len.fetch_add(1, Relaxed);
        }
        if self.to_write.as_ref().is_none_or(|w| w.send((name, blob)).is_err()) {
            if write_lock(&self.coming).remove(&name) {
                self.coming_len.fetch_sub(1, Relaxed);
            }
            self.counts.not_written.fetch_add(1, Relaxed);
        }
    }

    pub(crate) fn len(&self) -> usize {
        read_lock(&self.known).len()
    }

    pub(super) fn not_written(&self) -> u64 {
        self.counts.not_written.load(Relaxed)
    }

    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        format!(
            "{} kept on disk; {} found there ({} refused by the driver, {} damaged), {} written ({} MiB), {} not",
            self.len(),
            n(&c.found),
            n(&c.refused),
            n(&c.damaged),
            n(&c.written),
            n(&c.bytes) >> 20,
            n(&c.not_written)
        )
    }
}

impl Drop for Compiled {
    fn drop(&mut self) {
        drop(self.to_write.take());
        if let Some(w) = self.writer.take() {
            let _ = w.join();
        }
        // Explicitly release our read-only file mapping before dropping `code` so subsequent `set_len(0)` calls succeed immediately.
        drop(self.mmap.take());
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// An empty folder of its own for a test.
    pub(in crate::render) fn folder(name: &str) -> std::path::PathBuf {
        let at = std::env::temp_dir().join("darner_pc_render_test").join(format!("{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&at);
        at
    }

    fn blob(n: u8, len: usize) -> Vec<u8> {
        (0..len).map(|i| (i as u8).wrapping_mul(13) ^ n).collect()
    }

    #[test]
    fn what_was_made_is_there_the_next_time() {
        let at = folder("compiled");
        let head = |driver: u8| {
            let mut h = [7; HEAD];
            h[30] = driver;
            h
        };
        let open = |driver| Compiled::open(&at, head(driver)).expect("the files");
        let kept = open(1);
        assert!(kept.len() == 0 && kept.get(5).is_none());
        (1..=20u8).for_each(|n| kept.put(n.into(), blob(n, 1000 * usize::from(n))));
        kept.put(3, blob(99, 77));
        kept.put(21, Vec::new());
        // Two at once would write over each other.
        assert!(Compiled::open(&at, head(1)).is_err());
        println!("{}", kept.line());
        drop(kept);

        let all = |kept: &Compiled, count: usize| {
            assert_eq!(kept.len(), count);
            for n in 1..=count as u8 {
                let want = if n == 3 { blob(99, 77) } else { blob(n, 1000 * usize::from(n)) };
                let got = kept.get(n.into()).expect("blob present");
                assert_eq!((got.as_ptr() as usize) % 16, 0, "blob {n} pointer must be 16-byte-aligned");
                assert!(kept.has(n.into()) && got == want, "blob {n}");
            }
        };
        all(&open(1), 20);
        // A run was killed while it wrote an entry; another while it wrote a blob. What was whole before stays, what comes goes behind it.
        let size = |name: &str| std::fs::metadata(at.join(name)).unwrap().len();
        let cut = |name: &str, to: u64| OpenOptions::new().write(true).open(at.join(name)).unwrap().set_len(to).unwrap();
        cut(LIST, size(LIST) - ENTRY as u64 - 9);
        let kept = open(1);
        // (The last two entries were the third blob's second one, and half of the twentieth's.)
        assert_eq!((kept.len(), kept.get(3).as_deref(), kept.get(19).is_some()), (19, Some(blob(3, 3000).as_slice()), true));
        kept.put(3, blob(99, 77));
        kept.put(20, blob(20, 20_000));
        drop(kept);
        cut(CODE, size(CODE) - 1);
        let kept = open(1);
        assert_eq!((kept.len(), kept.get(3).as_deref()), (19, Some(blob(99, 77).as_slice())));
        kept.put(20, blob(20, 20_000));
        drop(kept);
        all(&open(1), 20);

        // A blob that is not what was written is none.
        let kept = open(1);
        let place = read_lock(&kept.known)[&7];
        write_all(&kept.code, &[1, 2, 3], place.at + 500).unwrap();
        assert!(kept.get(7).is_none() && kept.get(8).is_some() && kept.counts.damaged.load(Relaxed) == 1);
        drop(kept);
        // Another driver: nothing of it is of use.
        assert_eq!(open(2).len(), 0);
        assert_eq!((size(CODE), size(LIST)), (HEAD as u64, HEAD as u64));
        let _ = std::fs::remove_dir_all(&at);
    }

    #[test]
    fn duplicate_list_compacts_cleanly_keeps_latest_blobs_and_updates_ready_marker() {
        let at = folder("compiled-compact");
        let mut head = [9u8; HEAD];
        head[..8].copy_from_slice(TAG);
        let kept = Compiled::open_with_compact_min(&at, head, 8).unwrap();
        // Write 6 unique blobs, overwriting each 3 times -> 18 list entries (> 2 * 6 unique and >= 8 min).
        for round in 1..=3u8 {
            for id in 1..=6u8 {
                kept.put(id.into(), blob(id ^ round, 256 * usize::from(id) + usize::from(round)));
            }
        }
        drop(kept);
        let before_list_len = std::fs::metadata(at.join(LIST)).unwrap().len();
        assert_eq!(before_list_len, (HEAD + 18 * ENTRY) as u64);

        // Write a valid `ready-test.bin` (`HPCDONE7` + 16-byte `of` + 8-byte `before_list_len` + numbers + empty name).
        let ready_path = at.join("ready-0123456789abcdef.bin");
        let mut marker = Vec::new();
        marker.extend_from_slice(b"HPCDONE7");
        marker.extend_from_slice(&0x1122_3344_5566_7788_u128.to_le_bytes());
        marker.extend_from_slice(&before_list_len.to_le_bytes());
        marker.extend_from_slice(&0u64.to_le_bytes());
        marker.extend_from_slice(&0u64.to_le_bytes());
        std::fs::write(&ready_path, &marker).unwrap();

        // Re-opening compacts 18 entries -> 6 unique entries, preserves mmap reads + appends, and updates ready marker len!
        let compacted = Compiled::open_with_compact_min(&at, head, 8).unwrap();
        compacted.read_ahead();
        let after_list_len = std::fs::metadata(at.join(LIST)).unwrap().len();
        assert_eq!(after_list_len, (HEAD + 6 * ENTRY) as u64);
        assert_eq!(compacted.len(), 6);
        for id in 1..=6u8 {
            assert_eq!(compacted.get(id.into()).as_deref(), Some(blob(id ^ 3, 256 * usize::from(id) + 3).as_slice()));
        }
        // Append a 7th blob beyond the initial `mmap.len` and read it back via seek_read fallback while mmap is live.
        compacted.put(7, blob(77, 1024));
        drop(compacted);

        let updated_marker = std::fs::read(&ready_path).unwrap();
        let stored_len = u64::from_le_bytes(updated_marker[24..32].try_into().unwrap());
        assert_eq!(stored_len, after_list_len);

        let reopened = Compiled::open_with_compact_min(&at, head, 8).unwrap();
        assert_eq!(reopened.len(), 7);
        assert_eq!(reopened.get(7).as_deref(), Some(blob(77, 1024).as_slice()));
        drop(reopened);
        let _ = std::fs::remove_dir_all(&at);
    }

    #[test]
    fn a_head_names_the_card_its_driver_and_the_build_of_direct3d() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let head = card(&gpu.device).unwrap();
        println!("{head:02x?}");
        assert!(head[8..32].iter().any(|&b| b != 0));
        assert!(runtime()[..4] != [0; 4] && runtime()[4..] != [0; 4]);
        assert_eq!((&head[..8], &head[32..40], &head[40..]), (&TAG[..], &runtime()[..], &[0; HEAD - 40][..]));
    }

    #[test]
    fn names_differ_with_every_byte() {
        let of = |bytes: &[u8]| name(NAMELESS, bytes);
        let base = blob(1, 1200);
        let mut names: Vec<Name> = (0..base.len()).map(|i| { let mut b = base.clone(); b[i] ^= 1; of(&b) }).collect();
        names.extend([of(&base), of(&base[1..]), of(&base[..1199]), of(&[])]);
        let all = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), all);
        assert_eq!(name(of(&base[..100]), &base[100..]), of(&base));
        // The published numbers of FNV-1a.
        assert_eq!((of(b""), of(b"a")), (0x6c62272e07bb014262b821756295c58d, 0xd228cb696f1a8caf78912b704e4a8964));
    }

    #[test]
    fn wave27_1_blob_offsets_and_pointers_are_16_byte_aligned_including_legacy_fallback() {
        let at = folder("compiled-align16");
        let mut head = [5u8; HEAD];
        head[..8].copy_from_slice(TAG);
        let kept = Compiled::open(&at, head).unwrap();
        kept.put(1, blob(1, 77));
        kept.put(2, blob(2, 1001));
        kept.put(3, blob(3, 13));
        drop(kept);

        let reopened = Compiled::open(&at, head).unwrap();
        for (id, len) in [(1u128, 77usize), (2, 1001), (3, 13)] {
            let place = read_lock(&reopened.known)[&id];
            assert_eq!(place.at % 16, 0, "new blob {id} disk offset must be 16-byte-aligned");
            let got = reopened.get(id).expect("mapped blob");
            assert!(matches!(got, CachedBlob::Mapped { .. }), "16B-aligned disk offset must borrow zero-copy from mmap");
            assert_eq!((got.as_ptr() as usize) % 16, 0, "mapped blob {id} ptr must be 16-byte-aligned");
            assert_eq!(&*got, blob(id as u8, len).as_slice());
        }
        // Simulate a legacy unaligned `Place::at` (`HEAD + 1 == 65`) inside the live mmap and verify 16-byte-aligned fallback copy.
        let legacy = blob(42, 99);
        let legacy_place = Place { at: (HEAD + 1) as u64, len: legacy.len() as u64, sum: sum(&legacy) };
        drop(reopened);
        {
            let code_file = OpenOptions::new().read(true).write(true).open(at.join(CODE)).unwrap();
            let list_file = OpenOptions::new().read(true).write(true).open(at.join(LIST)).unwrap();
            let code_end = code_file.metadata().unwrap().len();
            let unaligned_at = code_end.next_multiple_of(16) + 3;
            write_all(&code_file, &[0u8; 3], unaligned_at - 3).unwrap();
            write_all(&code_file, &legacy, unaligned_at).unwrap();
            let list_end = list_file.metadata().unwrap().len();
            write_all(&list_file, &entry(99, Place { at: unaligned_at, ..legacy_place }), list_end).unwrap();
        }
        let with_legacy = Compiled::open(&at, head).unwrap();
        let got_legacy = with_legacy.get(99).expect("legacy unaligned blob");
        assert!(matches!(got_legacy, CachedBlob::Aligned { .. }), "legacy unaligned offset must use 16B-aligned fallback buffer");
        assert_eq!((got_legacy.as_ptr() as usize) % 16, 0, "legacy fallback pointer must be 16-byte-aligned");
        assert_eq!(&*got_legacy, legacy.as_slice());
        drop(with_legacy);
        let _ = std::fs::remove_dir_all(&at);
    }
}
