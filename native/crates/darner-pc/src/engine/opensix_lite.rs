//! Clean-room runtime **OpenSix-Lite (`opensix-lite.txt`)** RPF9 TOC `redirect` & `add` patcher
//! for retail GTA VI `1.0.2.1` (`game_scarlett_master.exe`).
//!
//! Works seamlessly alongside [`crate::system::files`] (`opensix_vfs.rs` zero-copy `O6LITE1`
//! `.o6meta` + `.o6tail` tail stitching): `opensix_vfs` exposes appended mod payloads past the end
//! of read-only retail `.rpf` files, while this module patches the in-memory decrypted RPF9 TOC
//! entries (`redirect` + `add`) so RAGE streams those payloads cleanly — **without** bypassing
//! retail signature or hash verification and **without** modifying `W:\`.
//!
//! ## Proven Retail `1.0.2.1` Hook Architecture (Post-Decrypt, Post-Verify)
//! Retail mounts RPF9 archives through exactly two `Rpf9_Verify` (`+0x008EC200`) paths:
//! 1. **Disk mount (`+0x00FC2540`):** `Rpf9_LoadToc` (`+0x01FB2600`) -> `Rpf9_InitVerifyCtx`
//!    (`+0x01FB2780`) -> `Rpf9_Verify` (`+0x008EC200`, decrypts in place + checks RSA/SHA) ->
//!    **`+0x00FC267B`: `call Rpf9_ParseToc (+0x0087AEC0)`** -> `PostParse` (`+0x028CE230`).
//! 2. **Nested/memory mount (`+0x00FA87E0`):** `Rpf9_ParseToc` (`+0x00FA87F9`) ->
//!    **`+0x00FA8805`: `call Rpf9_Verify (+0x008EC200)`** -> `PostParse` (`+0x028CE230`).
//!
//! Hooking the `+0x00FC267B` and `+0x00FA8805` call sites runs unmodified retail decryption and
//! signature/hash verification FIRST. Only after `Rpf9_Verify` returns `true` do we look up
//! `archive_id = *(u64*)(toc + 0x10)` in our parsed `<mods>\opensix-lite.txt` manifest, apply
//! `redirect` and `add` mutations into a fresh `0x04F97130` (16-byte aligned) TOC buffer, swap
//! `[archive + 0x18]` (freeing the replaced buffer via `0x04D9C130` to match `Unmount` at
//! `+0x0087AE40`), and run `Rpf9_ParseToc` so `TocView` points at the updated tables.
//!
//! Opt-out: `DARNER_OPENSIX_LITE=0`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const SWITCH: &str = "DARNER_OPENSIX_LITE";
const MANIFEST_FILENAME: &str = "opensix-lite.txt";

/// RPF9 magic (`"9FPR"` little-endian `0x52504639`).
pub const RPF9_MAGIC: u32 = 0x5250_4639;
/// Fixed RPF9 TOC binary header size in bytes.
pub const RPF9_HEADER_SIZE: usize = 0x40;
/// Size of one RPF9 section table entry (`u16 kind, u16 flags, u32 offset`).
const RPF9_SECTION_DESC_SIZE: usize = 8;
/// Size of one RPF9 column descriptor (`u64 id, u32 count, u32 offset, u16 stride, u16, u32`).
const RPF9_COLUMN_DESC_SIZE: usize = 24;
/// Size of one `Rpf9ChunkRow` cell in column `0xE0C12D7A5D4884C5`.
const RPF9_CHUNK_ROW_SIZE: usize = 8;

/// Proven retail `1.0.2.1` RPF9 column IDs.
pub const COL_CHUNK_ROW: u64 = 0xE0C1_2D7A_5D48_84C5; // 8 B: [rel_off: u32, count: u16, flags: u8, row_kind: u8]
#[cfg(test)]
const COL_RECORD_RESOURCE: u64 = 0xBA18_0AFB_232D_1B4B; // 20 B resource record (row_kind = 0x02)
#[cfg(test)]
const COL_NAME_HASH: u64 = 0x73BC_B72D_CE74_F11F; // 8 B entry name hash
pub const COL_FLAGS_SELF_REL: u64 = 0x97C2_7D97_4803_FFEC; // 8 B self-relative payload descriptor (2-byte elements)
pub const COL_D07A_SELF_REL: u64 = 0xD07A_10F0_4686_160D; // 8 B self-relative payload descriptor (4-byte elements)
pub const COL_NESTED_TOC_SELF_REL: u64 = 0xC267_22D2_3364_8AE7; // self-relative embedded RPF9 TOC

/// Proven retail `1.0.2.1` `fiPackfile9` struct offsets (`toc_view` sits at `archive + 0x28`).
const ARCHIVE_TOC_BUF_OFF: usize = 0x18;
const ARCHIVE_EXTRA_BUF_OFF: usize = 0x20;
const ARCHIVE_TOC_VIEW_OFF: usize = 0x28;
const ARCHIVE_FLAGS_OFF: usize = 0x7C;
const ARCHIVE_BORROWED_TOC_BIT: u8 = 0x01;
const TOC_VIEW_BASE_OFF: usize = 0x08;

/// Proven retail `1.0.2.1` RVAs & expected bytes.
const MOUNT1_PARSE_CALL_RVA: usize = 0x00FC_267B;
const MOUNT1_PARSE_CALL_BYTES: [u8; 5] = [0xE8, 0x40, 0x88, 0x8B, 0xFF]; // call 0x0087AEC0
const MOUNT2_VERIFY_CALL_RVA: usize = 0x00FA_8805;
const MOUNT2_VERIFY_CALL_BYTES: [u8; 5] = [0xE8, 0xF6, 0x39, 0x94, 0xFF]; // call 0x008EC200

const RPF9_PARSE_TOC_RVA: usize = 0x0087_AEC0;
const RPF9_PARSE_TOC_PREFIX: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x4D, 0x85];
const RPF9_VERIFY_RVA: usize = 0x008E_C200;
const RPF9_VERIFY_PREFIX: [u8; 8] = [0x8A, 0x42, 0x08, 0xA8, 0x01, 0x0F, 0x94, 0xC2];
const TOC_ALLOC_RVA: usize = 0x04F9_7130;
const TOC_ALLOC_BYTES: [u8; 10] = [0xBA, 0x10, 0x00, 0x00, 0x00, 0xE9, 0x36, 0x50, 0xE0, 0xFF];
const GAME_FREE_RVA: usize = 0x04D9_C130;
const GAME_FREE_BYTES: [u8; 5] = [0xE9, 0x1B, 0x00, 0x00, 0x00];

static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
static MANIFEST: OnceLock<Manifest> = OnceLock::new();
static PATCHED_ARCHIVES: AtomicU64 = AtomicU64::new(0);
static APPLIED_REDIRECTS: AtomicU64 = AtomicU64::new(0);
static APPLIED_ADDS: AtomicU64 = AtomicU64::new(0);
static FAILED_PATCHES: AtomicU64 = AtomicU64::new(0);

/// One `redirect` directive from `opensix-lite.txt`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedirectRule {
    pub archive_id: u64,
    pub record_at: u32,
    pub chunk_row_at: u32,
    pub record: Vec<u8>,
    pub row_kind: u8,
    pub chunk_items: Vec<u8>,
}

/// One `add` directive from `opensix-lite.txt`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddRule {
    pub archive_id: u64,
    pub row_kind: u8,
    pub chunk_items: Vec<u8>,
    pub columns: Vec<(u64, Vec<u8>)>,
}

/// All `opensix-lite.txt` directives targeting one RPF9 archive (`*(u64*)(toc + 0x10)`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchivePatch {
    pub redirects: Vec<RedirectRule>,
    pub adds: Vec<AddRule>,
}

/// Parsed and validated `opensix-lite.txt` manifest grouped by RPF9 `archive_id`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Manifest {
    pub archives: HashMap<u64, ArchivePatch>,
    pub redirect_count: usize,
    pub add_count: usize,
}

impl Manifest {
    pub fn is_empty(&self) -> bool {
        self.redirect_count == 0 && self.add_count == 0
    }

    pub fn archive_count(&self) -> usize {
        self.archives.len()
    }
}

/// Structured manifest parse error with 1-based line number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "opensix-lite.txt line {}: {}", self.line, self.message)
    }
}

fn parse_hex_u64(s: &str, what: &str, line: usize) -> Result<u64, ParseError> {
    if s.is_empty() || s.len() > 16 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ParseError { line, message: format!("invalid {what} hex u64 '{s}'") });
    }
    u64::from_str_radix(s, 16).map_err(|_| ParseError { line, message: format!("overflow in {what} '{s}'") })
}

fn parse_hex_u32(s: &str, what: &str, line: usize) -> Result<u32, ParseError> {
    if s.is_empty() || s.len() > 8 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ParseError { line, message: format!("invalid {what} hex u32 '{s}'") });
    }
    u32::from_str_radix(s, 16).map_err(|_| ParseError { line, message: format!("overflow in {what} '{s}'") })
}

fn parse_hex_u8(s: &str, what: &str, line: usize) -> Result<u8, ParseError> {
    if s.is_empty() || s.len() > 2 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ParseError { line, message: format!("invalid {what} hex u8 '{s}'") });
    }
    u8::from_str_radix(s, 16).map_err(|_| ParseError { line, message: format!("overflow in {what} '{s}'") })
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_hex_bytes(s: &str, what: &str, line: usize) -> Result<Vec<u8>, ParseError> {
    let raw = s.as_bytes();
    if raw.is_empty() || !raw.len().is_multiple_of(2) {
        return Err(ParseError { line, message: format!("invalid {what} hex length ({})", raw.len()) });
    }
    let mut out = Vec::with_capacity(raw.len() / 2);
    for pair in raw.chunks_exact(2) {
        let hi = hex_nibble(pair[0]).ok_or_else(|| ParseError { line, message: format!("non-hex byte in {what}") })?;
        let lo = hex_nibble(pair[1]).ok_or_else(|| ParseError { line, message: format!("non-hex byte in {what}") })?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn validate_chunk_items(chunk_items: &[u8], line: usize) -> Result<(), ParseError> {
    if chunk_items.is_empty() || !chunk_items.len().is_multiple_of(8) {
        return Err(ParseError {
            line,
            message: format!("chunk_items length {} must be a positive multiple of 8", chunk_items.len()),
        });
    }
    if chunk_items.len() / 8 > usize::from(u16::MAX) {
        return Err(ParseError {
            line,
            message: format!("chunk_items count {} exceeds u16::MAX", chunk_items.len() / 8),
        });
    }
    Ok(())
}

/// Clean-room strict parser for `<mods>\opensix-lite.txt`.
pub fn parse_manifest(text: &str) -> Result<Manifest, ParseError> {
    let mut manifest = Manifest::default();
    let mut seen_cols = HashSet::new();

    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut tokens = line.split_ascii_whitespace();
        let kind = tokens.next().unwrap_or("");
        match kind {
            "redirect" => {
                let archive_s = tokens.next().ok_or_else(|| ParseError { line: line_no, message: "redirect missing archive_id".into() })?;
                let record_at_s = tokens.next().ok_or_else(|| ParseError { line: line_no, message: "redirect missing record_at".into() })?;
                let chunk_row_at_s = tokens.next().ok_or_else(|| ParseError { line: line_no, message: "redirect missing chunk_row_at".into() })?;
                let record_s = tokens.next().ok_or_else(|| ParseError { line: line_no, message: "redirect missing record bytes".into() })?;
                let row_kind_s = tokens.next().ok_or_else(|| ParseError { line: line_no, message: "redirect missing row_kind".into() })?;
                let chunk_items_s = tokens.next().ok_or_else(|| ParseError { line: line_no, message: "redirect missing chunk_items".into() })?;
                if tokens.next().is_some() {
                    return Err(ParseError { line: line_no, message: "redirect has unexpected trailing token".into() });
                }

                let archive_id = parse_hex_u64(archive_s, "archive_id", line_no)?;
                let record_at = parse_hex_u32(record_at_s, "record_at", line_no)?;
                let chunk_row_at = parse_hex_u32(chunk_row_at_s, "chunk_row_at", line_no)?;
                // `record_at` and `chunk_row_at` in `opensix-lite.txt` are body-relative offsets
                // measured from `toc_buf + RPF9_HEADER_SIZE` (`+0x40`), so any `u32` >= 0 is valid
                // syntactically and bounds-checked against the live TOC in `apply_archive_patch`.
                let record = parse_hex_bytes(record_s, "record", line_no)?;
                let row_kind = parse_hex_u8(row_kind_s, "row_kind", line_no)?;
                let chunk_items = parse_hex_bytes(chunk_items_s, "chunk_items", line_no)?;
                validate_chunk_items(&chunk_items, line_no)?;

                manifest.archives.entry(archive_id).or_default().redirects.push(RedirectRule {
                    archive_id,
                    record_at,
                    chunk_row_at,
                    record,
                    row_kind,
                    chunk_items,
                });
                manifest.redirect_count += 1;
            }
            "add" => {
                let archive_s = tokens.next().ok_or_else(|| ParseError { line: line_no, message: "add missing archive_id".into() })?;
                let row_kind_s = tokens.next().ok_or_else(|| ParseError { line: line_no, message: "add missing row_kind".into() })?;
                let chunk_items_s = tokens.next().ok_or_else(|| ParseError { line: line_no, message: "add missing chunk_items".into() })?;

                let archive_id = parse_hex_u64(archive_s, "archive_id", line_no)?;
                let row_kind = parse_hex_u8(row_kind_s, "row_kind", line_no)?;
                let chunk_items = parse_hex_bytes(chunk_items_s, "chunk_items", line_no)?;
                validate_chunk_items(&chunk_items, line_no)?;

                let mut columns = Vec::new();
                seen_cols.clear();
                for pair in tokens {
                    let (col_s, val_s) = pair.split_once('=').ok_or_else(|| ParseError {
                        line: line_no,
                        message: format!("add column token '{pair}' missing '='"),
                    })?;
                    let col_id = parse_hex_u64(col_s, "column_id", line_no)?;
                    if !seen_cols.insert(col_id) {
                        return Err(ParseError { line: line_no, message: format!("duplicate column {col_id:016X} in add") });
                    }
                    let row_bytes = parse_hex_bytes(val_s, "column row", line_no)?;
                    columns.push((col_id, row_bytes));
                }
                if columns.is_empty() {
                    return Err(ParseError { line: line_no, message: "add requires at least one <col_id>=<row> pair".into() });
                }

                manifest.archives.entry(archive_id).or_default().adds.push(AddRule {
                    archive_id,
                    row_kind,
                    chunk_items,
                    columns,
                });
                manifest.add_count += 1;
            }
            other => {
                return Err(ParseError { line: line_no, message: format!("unknown directive '{other}'") });
            }
        }
    }

    Ok(manifest)
}

#[inline]
fn align_up(val: usize, align: usize) -> Option<usize> {
    debug_assert!(align.is_power_of_two());
    let mask = align - 1;
    val.checked_add(mask).map(|v| v & !mask)
}

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> Result<u16, String> {
    let s = buf.get(off..off + 2).ok_or_else(|| format!("RPF9 read u16 out of bounds at {off:#x}"))?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, String> {
    let s = buf.get(off..off + 4).ok_or_else(|| format!("RPF9 read u32 out of bounds at {off:#x}"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
fn read_u64_le(buf: &[u8], off: usize) -> Result<u64, String> {
    let s = buf.get(off..off + 8).ok_or_else(|| format!("RPF9 read u64 out of bounds at {off:#x}"))?;
    Ok(u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}

/// Decoded 64-byte RPF9 TOC header (matches retail `0x0087AF70` / `0x0087AFF0` / `0x0087B0B0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rpf9Header {
    pub full_toc_size: u32,
    pub compact_toc_size: u32,
    pub archive_id: u64,
    pub num_sections: u16,
    pub section_data_size: u32,
    pub num_columns: u16,
    pub num_extra_columns: u16,
    pub entry_count: u32,
    pub row_index_bytes: u8,
    pub flags: u8,
}

impl Rpf9Header {
    pub fn parse(buf: &[u8]) -> Result<Self, String> {
        if buf.len() < RPF9_HEADER_SIZE {
            return Err(format!("RPF9 TOC shorter than {RPF9_HEADER_SIZE} B ({})", buf.len()));
        }
        let magic = read_u32_le(buf, 0x00)?;
        if magic != RPF9_MAGIC {
            return Err(format!("invalid RPF9 magic {magic:#010x}"));
        }
        let full_toc_size = read_u32_le(buf, 0x04)?;
        let compact_toc_size = read_u32_le(buf, 0x08)?;
        let archive_id = read_u64_le(buf, 0x10)?;
        let num_sections = read_u16_le(buf, 0x1A)?;
        let section_data_size = read_u32_le(buf, 0x1C)?;
        let num_columns = read_u16_le(buf, 0x20)?;
        let num_extra_columns = read_u16_le(buf, 0x22)?;
        let entry_count = read_u32_le(buf, 0x24)?;
        let row_index_bytes = buf[0x2C];
        let flags = buf[0x2D];
        if num_extra_columns > num_columns {
            return Err(format!("num_extra_columns ({num_extra_columns}) > num_columns ({num_columns})"));
        }
        if !matches!(row_index_bytes, 1 | 2 | 4) {
            return Err(format!("unsupported RPF9 row_index_bytes {row_index_bytes}"));
        }
        Ok(Self {
            full_toc_size,
            compact_toc_size,
            archive_id,
            num_sections,
            section_data_size,
            num_columns,
            num_extra_columns,
            entry_count,
            row_index_bytes,
            flags,
        })
    }

    #[inline]
    pub fn main_columns(&self) -> usize {
        usize::from(self.num_columns - self.num_extra_columns)
    }

    #[inline]
    pub fn extra_columns(&self) -> usize {
        usize::from(self.num_extra_columns)
    }
}

/// Decoded 24-byte RPF9 column descriptor (matches retail `0x028CD240` & `0x055B2600`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rpf9ColumnDesc {
    pub col_id: u64,
    pub row_count: u32,
    pub byte_offset: u32,
    pub stride: u16,
    pub tail_bytes: [u8; 6],
}

/// Exact byte offsets of all RPF9 TOC regions (matches retail `0x0087AFF0` & `0x0087B0F0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rpf9MainLayout {
    pub p_sections: usize,
    pub p_section_data: usize,
    pub p_columns: usize,
    pub p_main_rmat: usize,
    pub p_main_cdata: usize,
}

impl Rpf9MainLayout {
    pub fn compute(hdr: &Rpf9Header) -> Result<Self, String> {
        let wide_align = (hdr.flags & 1) != 0;
        let a4 = if wide_align { 16 } else { 4 };
        let a8 = if wide_align { 16 } else { 8 };
        let idx_b = usize::from(hdr.row_index_bytes);

        let p_sections = align_up(RPF9_HEADER_SIZE, a4).ok_or("sections offset overflow")?;
        let sec_end = p_sections
            .checked_add(usize::from(hdr.num_sections) * RPF9_SECTION_DESC_SIZE)
            .ok_or("sections end overflow")?;
        let p_section_data = align_up(sec_end, a8).ok_or("section_data offset overflow")?;
        let secd_end = p_section_data
            .checked_add(hdr.section_data_size as usize)
            .ok_or("section_data end overflow")?;
        let p_columns = align_up(secd_end, a8).ok_or("columns offset overflow")?;
        let cols_end = p_columns
            .checked_add(usize::from(hdr.num_columns) * RPF9_COLUMN_DESC_SIZE)
            .ok_or("columns end overflow")?;
        let p_main_rmat = align_up(cols_end, idx_b).ok_or("main_rmat offset overflow")?;
        let rmat_bytes = hdr
            .main_columns()
            .checked_mul(hdr.entry_count as usize)
            .and_then(|n| n.checked_mul(idx_b))
            .ok_or("main_rmat size overflow")?;
        let rmat_end = p_main_rmat.checked_add(rmat_bytes).ok_or("main_rmat end overflow")?;
        let p_main_cdata = align_up(rmat_end, 8).ok_or("main_cdata offset overflow")?;
        Ok(Self { p_sections, p_section_data, p_columns, p_main_rmat, p_main_cdata })
    }
}

/// Exact byte offsets of extra-column tables relative to the extra region base (`0x0087B0F0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rpf9ExtraLayout {
    pub p_extra_rmat: usize,
    pub p_extra_cdata: usize,
}

impl Rpf9ExtraLayout {
    pub fn compute(extra_base: usize, extra_cols: usize, entry_count: u32, row_index_bytes: u8) -> Result<Self, String> {
        let idx_b = usize::from(row_index_bytes);
        let p_extra_rmat = align_up(extra_base, idx_b).ok_or("extra_rmat offset overflow")?;
        let rmat_bytes = extra_cols
            .checked_mul(entry_count as usize)
            .and_then(|n| n.checked_mul(idx_b))
            .ok_or("extra_rmat size overflow")?;
        let rmat_end = p_extra_rmat.checked_add(rmat_bytes).ok_or("extra_rmat end overflow")?;
        let p_extra_cdata = align_up(rmat_end, 8).ok_or("extra_cdata offset overflow")?;
        Ok(Self { p_extra_rmat, p_extra_cdata })
    }
}

/// Pure output of [`apply_archive_patch`], ready to be copied into retail `0x04F97130` allocations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchedToc {
    pub main_buf: Vec<u8>,
    pub extra_buf: Option<Vec<u8>>,
    pub redirects_applied: usize,
    pub adds_applied: usize,
}

#[inline]
fn sentinel_for(idx_bytes: u8) -> u32 {
    match idx_bytes {
        1 => 0xFF,
        2 => 0xFFFF,
        _ => u32::MAX,
    }
}

#[inline]
fn read_row_idx(buf: &[u8], base: usize, idx_bytes: u8, slot: usize) -> Result<Option<u32>, String> {
    let off = base + slot * usize::from(idx_bytes);
    let raw = match idx_bytes {
        1 => u32::from(*buf.get(off).ok_or_else(|| format!("rmat u8 OOB at {off:#x}"))?),
        2 => u32::from(read_u16_le(buf, off)?),
        4 => read_u32_le(buf, off)?,
        _ => return Err(format!("invalid row_index_bytes {idx_bytes}")),
    };
    Ok((raw != sentinel_for(idx_bytes)).then_some(raw))
}

#[inline]
fn push_row_idx(out: &mut Vec<u8>, idx_bytes: u8, val: Option<u32>) -> Result<(), String> {
    let raw = val.unwrap_or_else(|| sentinel_for(idx_bytes));
    match idx_bytes {
        1 => {
            if val.is_some() && raw >= 0xFF {
                return Err(format!("row index {raw} overflows u8"));
            }
            out.push(raw as u8);
        }
        2 => {
            if val.is_some() && raw >= 0xFFFF {
                return Err(format!("row index {raw} overflows u16"));
            }
            out.extend_from_slice(&(raw as u16).to_le_bytes());
        }
        4 => {
            if val.is_some() && raw == u32::MAX {
                return Err("row index overflows u32".into());
            }
            out.extend_from_slice(&raw.to_le_bytes());
        }
        _ => return Err(format!("invalid row_index_bytes {idx_bytes}")),
    }
    Ok(())
}

fn read_column_descs(buf: &[u8], layout: &Rpf9MainLayout, num_columns: u16) -> Result<Vec<Rpf9ColumnDesc>, String> {
    let mut cols = Vec::with_capacity(usize::from(num_columns));
    for i in 0..usize::from(num_columns) {
        let off = layout.p_columns + i * RPF9_COLUMN_DESC_SIZE;
        let col_id = read_u64_le(buf, off)?;
        let row_count = read_u32_le(buf, off + 8)?;
        let byte_offset = read_u32_le(buf, off + 12)?;
        let stride = read_u16_le(buf, off + 16)?;
        let tail = buf
            .get(off + 18..off + 24)
            .ok_or_else(|| format!("col_desc[{i}] tail OOB at {off:#x}"))?;
        let mut tail_bytes = [0u8; 6];
        tail_bytes.copy_from_slice(tail);
        cols.push(Rpf9ColumnDesc { col_id, row_count, byte_offset, stride, tail_bytes });
    }
    Ok(cols)
}

fn write_column_desc(buf: &mut [u8], layout: &Rpf9MainLayout, idx: usize, desc: &Rpf9ColumnDesc) {
    let off = layout.p_columns + idx * RPF9_COLUMN_DESC_SIZE;
    buf[off..off + 8].copy_from_slice(&desc.col_id.to_le_bytes());
    buf[off + 8..off + 12].copy_from_slice(&desc.row_count.to_le_bytes());
    buf[off + 12..off + 16].copy_from_slice(&desc.byte_offset.to_le_bytes());
    buf[off + 16..off + 18].copy_from_slice(&desc.stride.to_le_bytes());
    buf[off + 18..off + 24].copy_from_slice(&desc.tail_bytes);
}

#[inline]
fn is_unrelocatable_self_rel_column(col_id: u64) -> bool {
    matches!(col_id, COL_FLAGS_SELF_REL | COL_D07A_SELF_REL | COL_NESTED_TOC_SELF_REL)
}

/// Applies all `redirect` and `add` directives for one decrypted RPF9 TOC buffer.
///
/// Strict fail-closed invariants:
/// - Validates magic, header, bounds, column IDs, strides, and every existing `ChunkRow` before
///   emitting the patched TOC.
/// - `redirect`s execute FIRST at exact original retail offsets without moving any existing byte,
///   appending redirected `chunk_items` at the 8-byte aligned tail.
/// - `add`s execute SECOND: deduplicates every column value against existing rows first (keeping
///   self-relative columns like `97C27D974803FFEC` untouched in place!), shifts the existing cdata
///   pool rigidly so all unmoved self-relative offsets remain 100% invariant, relocates ONLY grown
///   flat columns + `COL_CHUNK_ROW` (`0xE0C12D7A5D4884C5`, copying every existing row's chunk
///   items forward so all unsigned `u32` `rel_offset`s remain valid), and widens `row_index_bytes`
///   (`1 -> 2 -> 4`) automatically if any column exceeds the current index width.
pub fn apply_archive_patch(
    mode: u32,
    main_toc: &[u8],
    extra_toc: Option<&[u8]>,
    patch: &ArchivePatch,
) -> Result<PatchedToc, String> {
    if !matches!(mode, 0 | 1 | 2) {
        return Err(format!("unsupported RPF9 mount mode {mode}"));
    }
    let orig_hdr = Rpf9Header::parse(main_toc)?;
    let orig_full_size = orig_hdr.full_toc_size as usize;
    let orig_compact_size = orig_hdr.compact_toc_size as usize;

    // Step A: Apply all `redirect` directives in place + tail-appended `chunk_items`.
    let mut main_buf = main_toc.to_vec();
    let extra_buf_owned = extra_toc.map(|e| e.to_vec());

    if !patch.redirects.is_empty() {
        for (i, r) in patch.redirects.iter().enumerate() {
            if r.archive_id != orig_hdr.archive_id {
                return Err(format!("redirect[{i}] archive_id mismatch"));
            }
            // OpenSix-Lite `redirect` offsets are body-relative (past the 64-byte RPF9 header).
            let rec_at = RPF9_HEADER_SIZE
                .checked_add(r.record_at as usize)
                .ok_or_else(|| format!("redirect[{i}] record_at overflow"))?;
            let chk_at = RPF9_HEADER_SIZE
                .checked_add(r.chunk_row_at as usize)
                .ok_or_else(|| format!("redirect[{i}] chunk_row_at overflow"))?;
            if rec_at.checked_add(r.record.len()).is_none_or(|e| e > main_toc.len()) {
                return Err(format!("redirect[{i}] record_at {rec_at:#x}+{} out of bounds (len {:#x})", r.record.len(), main_toc.len()));
            }
            if chk_at.checked_add(RPF9_CHUNK_ROW_SIZE).is_none_or(|e| e > main_toc.len()) {
                return Err(format!("redirect[{i}] chunk_row_at {chk_at:#x}+8 out of bounds (len {:#x})", main_toc.len()));
            }
            if r.chunk_items.is_empty() || !r.chunk_items.len().is_multiple_of(8) || r.chunk_items.len() / 8 > usize::from(u16::MAX) {
                return Err(format!("redirect[{i}] invalid chunk_items size {}", r.chunk_items.len()));
            }
            // Fail-closed structural verification of the existing `Rpf9ChunkRow` slot before writing:
            // byte +6 MUST be element stride 8 (`RPF9_CHUNK_ROW_SIZE`), byte +7 MUST match `row_kind`.
            let cur_stride = main_toc[chk_at + 6];
            let cur_kind = main_toc[chk_at + 7];
            if cur_stride != RPF9_CHUNK_ROW_SIZE as u8 || cur_kind != r.row_kind {
                return Err(format!(
                    "redirect[{i}] chunk_row header mismatch at {chk_at:#x} (body+{:#x}): found stride={cur_stride:#x} kind={cur_kind:#x}, expected stride=0x08 kind={:#x}",
                    r.chunk_row_at, r.row_kind
                ));
            }
        }

        let extra_tail_cap: usize = patch.redirects.iter().map(|r| r.chunk_items.len() + 8).sum();
        main_buf.reserve(extra_tail_cap + 16);

        for r in &patch.redirects {
            let rec_at = RPF9_HEADER_SIZE + r.record_at as usize;
            let chk_at = RPF9_HEADER_SIZE + r.chunk_row_at as usize;
            main_buf[rec_at..rec_at + r.record.len()].copy_from_slice(&r.record);

            let aligned_pos = align_up(main_buf.len(), 8).ok_or("redirect tail alignment overflow")?;
            main_buf.resize(aligned_pos, 0);
            let item_off = main_buf.len();
            main_buf.extend_from_slice(&r.chunk_items);

            let rel = u32::try_from(item_off - chk_at).map_err(|_| "redirect chunk_row rel_offset u32 overflow")?;
            let count = (r.chunk_items.len() / 8) as u16;
            main_buf[chk_at..chk_at + 4].copy_from_slice(&rel.to_le_bytes());
            main_buf[chk_at + 4..chk_at + 6].copy_from_slice(&count.to_le_bytes());
            main_buf[chk_at + 6] = RPF9_CHUNK_ROW_SIZE as u8;
            main_buf[chk_at + 7] = r.row_kind;
        }

        // Update header sizes cleanly without relocating `compact_toc_size` in mode 0.
        let new_main_u32 = u32::try_from(main_buf.len()).map_err(|_| "redirected TOC exceeds u32::MAX")?;
        match mode {
            0 => {
                main_buf[0x04..0x08].copy_from_slice(&new_main_u32.to_le_bytes());
            }
            1 => {
                let extra_len = extra_buf_owned.as_ref().map_or(0, Vec::len);
                let new_full = main_buf.len().checked_add(extra_len).and_then(|v| u32::try_from(v).ok()).ok_or("mode 1 full_toc_size overflow")?;
                main_buf[0x04..0x08].copy_from_slice(&new_full.to_le_bytes());
                main_buf[0x08..0x0C].copy_from_slice(&new_main_u32.to_le_bytes());
            }
            _ => {
                let new_full = orig_hdr.full_toc_size.max(new_main_u32);
                main_buf[0x04..0x08].copy_from_slice(&new_full.to_le_bytes());
                main_buf[0x08..0x0C].copy_from_slice(&new_main_u32.to_le_bytes());
            }
        }
    }

    // Step B: If no `add` directives, we're completely done!
    if patch.adds.is_empty() {
        return Ok(PatchedToc {
            main_buf,
            extra_buf: extra_buf_owned,
            redirects_applied: patch.redirects.len(),
            adds_applied: 0,
        });
    }

    // Parse layout of the pre-add (possibly post-redirect) TOC strictly.
    let old_layout = Rpf9MainLayout::compute(&orig_hdr)?;
    let main_cols = orig_hdr.main_columns();
    let extra_cols = orig_hdr.extra_columns();
    let num_cols = usize::from(orig_hdr.num_columns);
    let old_entry_count = orig_hdr.entry_count;
    let add_count = u32::try_from(patch.adds.len()).map_err(|_| "add count exceeds u32::MAX")?;
    let new_entry_count = old_entry_count.checked_add(add_count).ok_or("entry_count overflow")?;

    // Slice boundaries for original main cdata vs original extra region (prior to Step A tail append).
    let has_inline_extra = mode == 0 && extra_cols > 0 && orig_compact_size < orig_full_size && orig_full_size <= main_toc.len();
    let old_main_cdata_end = if has_inline_extra {
        orig_compact_size
    } else if mode == 0 {
        orig_full_size.min(main_toc.len())
    } else {
        orig_compact_size.min(main_toc.len())
    };
    if old_layout.p_sections > old_layout.p_section_data
        || old_layout.p_section_data > old_layout.p_columns
        || old_layout.p_main_cdata > old_main_cdata_end
    {
        return Err(format!(
            "RPF9 layout out of bounds (sec={:#x} secd={:#x} cols={:#x} cdata={:#x} end={:#x})",
            old_layout.p_sections, old_layout.p_section_data, old_layout.p_columns, old_layout.p_main_cdata, old_main_cdata_end
        ));
    }

    let old_extra_slice: Option<&[u8]> = if extra_cols > 0 {
        match mode {
            0 => {
                if !has_inline_extra {
                    return Err("mode 0 archive declares extra columns but has no inline extra region".into());
                }
                Some(&main_toc[orig_compact_size..orig_full_size])
            }
            1 => {
                let Some(e) = extra_buf_owned.as_deref() else {
                    return Err("mode 1 archive declares extra columns but extra_buf is NULL".into());
                };
                Some(e)
            }
            _ => None, // mode 2 = compact-only mount (extra columns intentionally omitted)
        }
    } else {
        None
    };

    let old_extra_layout = if let Some(es) = old_extra_slice {
        let el = Rpf9ExtraLayout::compute(0, extra_cols, old_entry_count, orig_hdr.row_index_bytes)?;
        if el.p_extra_cdata > es.len() {
            return Err(format!("extra_cdata ({:#x}) exceeds extra region len ({:#x})", el.p_extra_cdata, es.len()));
        }
        Some(el)
    } else {
        None
    };

    let mut cols = read_column_descs(&main_buf, &old_layout, orig_hdr.num_columns)?;
    let col_index_by_id: HashMap<u64, usize> = cols.iter().enumerate().map(|(i, c)| (c.col_id, i)).collect();

    let chunk_col_idx = *col_index_by_id
        .get(&COL_CHUNK_ROW)
        .ok_or("RPF9 archive missing COL_CHUNK_ROW (E0C12D7A5D4884C5) for add")?;
    if chunk_col_idx >= main_cols {
        return Err("COL_CHUNK_ROW must be a main column".into());
    }
    if usize::from(cols[chunk_col_idx].stride) != RPF9_CHUNK_ROW_SIZE {
        return Err(format!("COL_CHUNK_ROW stride {} != 8", cols[chunk_col_idx].stride));
    }

    // Validate every column's existing data range and validate every `add` rule.
    for (ci, c) in cols.iter().enumerate() {
        let row_bytes_total = (c.row_count as usize)
            .checked_mul(usize::from(c.stride))
            .ok_or("column byte size overflow")?;
        if ci < main_cols {
            let start = old_layout.p_main_cdata.checked_add(c.byte_offset as usize).ok_or("main col start overflow")?;
            let end = start.checked_add(row_bytes_total).ok_or("main col end overflow")?;
            if end > old_main_cdata_end {
                return Err(format!("main col[{ci}] {:016X} range {start:#x}..{end:#x} exceeds {old_main_cdata_end:#x}", c.col_id));
            }
        } else if let (Some(es), Some(el)) = (old_extra_slice, old_extra_layout) {
            let start = el.p_extra_cdata.checked_add(c.byte_offset as usize).ok_or("extra col start overflow")?;
            let end = start.checked_add(row_bytes_total).ok_or("extra col end overflow")?;
            if end > es.len() {
                return Err(format!("extra col[{ci}] {:016X} range {start:#x}..{end:#x} exceeds {:#x}", c.col_id, es.len()));
            }
        }
    }

    for (ai, a) in patch.adds.iter().enumerate() {
        if a.archive_id != orig_hdr.archive_id {
            return Err(format!("add[{ai}] archive_id mismatch"));
        }
        if a.chunk_items.is_empty() || !a.chunk_items.len().is_multiple_of(8) || a.chunk_items.len() / 8 > usize::from(u16::MAX) {
            return Err(format!("add[{ai}] invalid chunk_items length {}", a.chunk_items.len()));
        }
        for (cid, bytes) in &a.columns {
            let &ci = col_index_by_id
                .get(cid)
                .ok_or_else(|| format!("add[{ai}] references unknown column {cid:016X}"))?;
            if ci >= main_cols && old_extra_slice.is_none() {
                return Err(format!("add[{ai}] references extra column {cid:016X} in compact-only mode {mode}"));
            }
            if usize::from(cols[ci].stride) != bytes.len() {
                return Err(format!(
                    "add[{ai}] column {cid:016X} length {} != RPF9 stride {}",
                    bytes.len(),
                    cols[ci].stride
                ));
            }
        }
    }

    // Build deduplication tables for each column & assign row indices for all `add` entries.
    // `new_col_rows[ci]` holds ONLY genuinely new rows to append to column `ci`.
    let mut new_col_rows: Vec<Vec<Vec<u8>>> = vec![Vec::new(); num_cols];
    // `new_entry_row_indices[a][ci]` = assigned `Option<u32>` row index for entry `old_entry_count + a`.
    let mut new_entry_row_indices: Vec<Vec<Option<u32>>> = vec![vec![None; num_cols]; patch.adds.len()];

    // Pre-build lookup maps for columns actually touched by `add` rules (fast O(1) dedup!).
    let mut touched_cols = HashSet::new();
    for a in &patch.adds {
        for &(cid, _) in &a.columns {
            touched_cols.insert(col_index_by_id[&cid]);
        }
    }

    let mut dedup_maps: HashMap<usize, HashMap<Vec<u8>, u32>> = HashMap::new();
    for &ci in &touched_cols {
        if ci == chunk_col_idx {
            continue;
        }
        let c = &cols[ci];
        let stride = usize::from(c.stride);
        let (src, base) = if ci < main_cols {
            (main_buf.as_slice(), old_layout.p_main_cdata + c.byte_offset as usize)
        } else {
            (old_extra_slice.unwrap(), old_extra_layout.unwrap().p_extra_cdata + c.byte_offset as usize)
        };
        let mut map = HashMap::with_capacity(c.row_count as usize);
        for r in 0..c.row_count {
            let start = base + (r as usize) * stride;
            map.entry(src[start..start + stride].to_vec()).or_insert(r);
        }
        dedup_maps.insert(ci, map);
    }

    for (ai, a) in patch.adds.iter().enumerate() {
        // Assign synthesized `COL_CHUNK_ROW` row index `old_row_count + ai`.
        let chk_idx = cols[chunk_col_idx]
            .row_count
            .checked_add(ai as u32)
            .ok_or("COL_CHUNK_ROW row_count overflow")?;
        new_entry_row_indices[ai][chunk_col_idx] = Some(chk_idx);

        for (cid, row_bytes) in &a.columns {
            let ci = col_index_by_id[cid];
            if ci == chunk_col_idx {
                return Err(format!("add[{ai}] must not manually specify COL_CHUNK_ROW ({COL_CHUNK_ROW:016X})"));
            }
            let map = dedup_maps.get_mut(&ci).unwrap();
            if let Some(&existing_idx) = map.get(row_bytes) {
                new_entry_row_indices[ai][ci] = Some(existing_idx);
            } else {
                if is_unrelocatable_self_rel_column(*cid) {
                    return Err(format!(
                        "add[{ai}] supplies non-existing row for self-relative column {cid:016X} (fail-closed)"
                    ));
                }
                let next_idx = cols[ci]
                    .row_count
                    .checked_add(new_col_rows[ci].len() as u32)
                    .ok_or("column row_count overflow")?;
                new_col_rows[ci].push(row_bytes.clone());
                map.insert(row_bytes.clone(), next_idx);
                new_entry_row_indices[ai][ci] = Some(next_idx);
            }
        }
    }

    // Determine required `row_index_bytes` (`1`, `2`, or `4`) after all additions.
    let mut max_row_idx: u32 = 0;
    for (ci, c) in cols.iter().enumerate() {
        let added = if ci == chunk_col_idx { patch.adds.len() as u32 } else { new_col_rows[ci].len() as u32 };
        let total = c.row_count.checked_add(added).ok_or("total row_count overflow")?;
        if total > 0 {
            max_row_idx = max_row_idx.max(total - 1);
        }
    }
    let min_idx_bytes: u8 = if max_row_idx < 0xFF {
        1
    } else if max_row_idx < 0xFFFF {
        2
    } else if max_row_idx < u32::MAX {
        4
    } else {
        return Err("column row index exceeds u32::MAX - 1".into());
    };
    let new_idx_bytes = orig_hdr.row_index_bytes.max(min_idx_bytes);

    // Pre-validate EVERY existing `COL_CHUNK_ROW` payload before rebuilding (reads from post-redirect `main_buf`!).
    let old_chk_desc = cols[chunk_col_idx];
    let old_chk_base = old_layout.p_main_cdata + old_chk_desc.byte_offset as usize;
    let mut old_chk_rows: Vec<(u16, u8, u8, Vec<u8>)> = Vec::with_capacity(old_chk_desc.row_count as usize);
    for r in 0..old_chk_desc.row_count as usize {
        let row_abs = old_chk_base + r * RPF9_CHUNK_ROW_SIZE;
        let rel = read_u32_le(&main_buf, row_abs)? as usize;
        let cnt = read_u16_le(&main_buf, row_abs + 4)?;
        let flags_b = main_buf[row_abs + 6];
        let rk = main_buf[row_abs + 7];
        let payload = if cnt == 0 {
            Vec::new()
        } else {
            let start = row_abs.checked_add(rel).ok_or("existing ChunkRow rel_offset overflow")?;
            let byte_len = usize::from(cnt) * 8;
            let end = start.checked_add(byte_len).ok_or("existing ChunkRow payload overflow")?;
            if end > main_buf.len() {
                return Err(format!(
                    "existing ChunkRow[{r}] payload {start:#x}..{end:#x} out of bounds (len {:#x})",
                    main_buf.len()
                ));
            }
            main_buf[start..end].to_vec()
        };
        old_chk_rows.push((cnt, flags_b, rk, payload));
    }

    // Build new header + layout.
    let mut new_hdr = orig_hdr;
    new_hdr.entry_count = new_entry_count;
    new_hdr.row_index_bytes = new_idx_bytes;
    let new_layout = Rpf9MainLayout::compute(&new_hdr)?;

    // Assemble rebuilt main TOC buffer: [header .. col_descs] + [new_main_rmat] + [old_main_cdata rigidly] + [grown cols].
    let cols_end = new_layout.p_columns + num_cols * RPF9_COLUMN_DESC_SIZE;
    let mut out_main = Vec::with_capacity(main_buf.len() * 2);
    out_main.extend_from_slice(&main_buf[..cols_end]);
    out_main.resize(new_layout.p_main_rmat, 0);

    // Copy existing main_rmat (with optional width expansion) + append K new entries.
    for e in 0..old_entry_count as usize {
        for c in 0..main_cols {
            let v = read_row_idx(&main_buf, old_layout.p_main_rmat, orig_hdr.row_index_bytes, e * main_cols + c)?;
            push_row_idx(&mut out_main, new_idx_bytes, v)?;
        }
    }
    for row_map in &new_entry_row_indices {
        for &v in &row_map[..main_cols] {
            push_row_idx(&mut out_main, new_idx_bytes, v)?;
        }
    }
    debug_assert!(out_main.len() <= new_layout.p_main_cdata);
    out_main.resize(new_layout.p_main_cdata, 0);

    // Rigidly copy the entire existing main cdata block so all unmoved self-relative offsets remain 100% invariant.
    out_main.extend_from_slice(&main_buf[old_layout.p_main_cdata..old_main_cdata_end]);

    // Append any grown flat main columns at the 8-byte aligned tail of `out_main`.
    for ci in 0..main_cols {
        if ci == chunk_col_idx || new_col_rows[ci].is_empty() {
            continue;
        }
        let aligned = align_up(out_main.len(), 8).ok_or("grown main col alignment overflow")?;
        out_main.resize(aligned, 0);
        let new_byte_offset = u32::try_from(out_main.len() - new_layout.p_main_cdata)
            .map_err(|_| "grown main col byte_offset u32 overflow")?;
        let stride = usize::from(cols[ci].stride);
        let old_start = old_layout.p_main_cdata + cols[ci].byte_offset as usize;
        let old_len = (cols[ci].row_count as usize) * stride;
        out_main.extend_from_slice(&main_buf[old_start..old_start + old_len]);
        for nr in &new_col_rows[ci] {
            out_main.extend_from_slice(nr);
        }
        cols[ci].row_count += new_col_rows[ci].len() as u32;
        cols[ci].byte_offset = new_byte_offset;
    }

    // Relocate `COL_CHUNK_ROW` (`0xE0C12D7A5D4884C5`) + its complete chunk_items pool immediately after it.
    let chk_table_abs = align_up(out_main.len(), 8).ok_or("ChunkRow table alignment overflow")?;
    out_main.resize(chk_table_abs, 0);
    let total_chk_rows = (old_chk_desc.row_count as usize) + patch.adds.len();
    let chk_col_offset = u32::try_from(chk_table_abs - new_layout.p_main_cdata)
        .map_err(|_| "ChunkRow byte_offset u32 overflow")?;
    out_main.resize(chk_table_abs + total_chk_rows * RPF9_CHUNK_ROW_SIZE, 0);

    // Emit existing ChunkRow payloads & rewrite their forward `rel_offset`s.
    for (r, (cnt, flags_b, rk, payload)) in old_chk_rows.into_iter().enumerate() {
        let row_abs = chk_table_abs + r * RPF9_CHUNK_ROW_SIZE;
        let rel = if cnt == 0 {
            0u32
        } else {
            let pool_pos = out_main.len();
            out_main.extend_from_slice(&payload);
            u32::try_from(pool_pos - row_abs).map_err(|_| "existing ChunkRow new rel_offset u32 overflow")?
        };
        out_main[row_abs..row_abs + 4].copy_from_slice(&rel.to_le_bytes());
        out_main[row_abs + 4..row_abs + 6].copy_from_slice(&cnt.to_le_bytes());
        out_main[row_abs + 6] = flags_b;
        out_main[row_abs + 7] = rk;
    }

    // Emit newly added ChunkRows & their `chunk_items` payloads.
    for (ai, a) in patch.adds.iter().enumerate() {
        let r = (old_chk_desc.row_count as usize) + ai;
        let row_abs = chk_table_abs + r * RPF9_CHUNK_ROW_SIZE;
        let pool_pos = out_main.len();
        out_main.extend_from_slice(&a.chunk_items);
        let rel = u32::try_from(pool_pos - row_abs).map_err(|_| "added ChunkRow rel_offset u32 overflow")?;
        let cnt = (a.chunk_items.len() / 8) as u16;
        out_main[row_abs..row_abs + 4].copy_from_slice(&rel.to_le_bytes());
        out_main[row_abs + 4..row_abs + 6].copy_from_slice(&cnt.to_le_bytes());
        // Byte +6 is the RPF9 chunk item element stride (8 bytes per chunk descriptor).
        out_main[row_abs + 6] = RPF9_CHUNK_ROW_SIZE as u8;
        out_main[row_abs + 7] = a.row_kind;
    }

    cols[chunk_col_idx].row_count = total_chk_rows as u32;
    cols[chunk_col_idx].byte_offset = chk_col_offset;

    // Rebuild extra section if present (`mode == 0` inline or `mode == 1` separate buffer).
    let final_extra_buf: Option<Vec<u8>> = if let (Some(es), Some(old_el)) = (old_extra_slice, old_extra_layout) {
        let new_el = Rpf9ExtraLayout::compute(0, extra_cols, new_entry_count, new_idx_bytes)?;
        let mut out_extra = Vec::with_capacity(es.len() + patch.adds.len() * extra_cols * usize::from(new_idx_bytes) + 64);
        out_extra.resize(new_el.p_extra_rmat, 0);

        for e in 0..old_entry_count as usize {
            for ec in 0..extra_cols {
                let v = read_row_idx(es, old_el.p_extra_rmat, orig_hdr.row_index_bytes, e * extra_cols + ec)?;
                push_row_idx(&mut out_extra, new_idx_bytes, v)?;
            }
        }
        for row_map in &new_entry_row_indices {
            for &v in &row_map[main_cols..num_cols] {
                push_row_idx(&mut out_extra, new_idx_bytes, v)?;
            }
        }
        out_extra.resize(new_el.p_extra_cdata, 0);
        out_extra.extend_from_slice(&es[old_el.p_extra_cdata..]);

        for ci in main_cols..num_cols {
            if new_col_rows[ci].is_empty() {
                continue;
            }
            let aligned = align_up(out_extra.len(), 8).ok_or("grown extra col alignment overflow")?;
            out_extra.resize(aligned, 0);
            let new_byte_offset = u32::try_from(out_extra.len() - new_el.p_extra_cdata)
                .map_err(|_| "grown extra col byte_offset u32 overflow")?;
            let stride = usize::from(cols[ci].stride);
            let old_start = old_el.p_extra_cdata + cols[ci].byte_offset as usize;
            let old_len = (cols[ci].row_count as usize) * stride;
            out_extra.extend_from_slice(&es[old_start..old_start + old_len]);
            for nr in &new_col_rows[ci] {
                out_extra.extend_from_slice(nr);
            }
            cols[ci].row_count += new_col_rows[ci].len() as u32;
            cols[ci].byte_offset = new_byte_offset;
        }
        Some(out_extra)
    } else {
        None
    };

    // Write updated column descriptors into `out_main`.
    for (ci, desc) in cols.iter().enumerate() {
        write_column_desc(&mut out_main, &new_layout, ci, desc);
    }

    // Finalize inline vs split extra buffer & header fields (`+0x04`, `+0x08`, `+0x24`, `+0x2C`).
    let (final_compact, final_full, returned_extra) = match mode {
        0 => {
            if let Some(extra_bytes) = final_extra_buf {
                let compact_off = align_up(out_main.len(), 16).ok_or("mode 0 compact alignment overflow")?;
                out_main.resize(compact_off, 0);
                out_main.extend_from_slice(&extra_bytes);
                let c_u32 = u32::try_from(compact_off).map_err(|_| "compact_toc_size u32 overflow")?;
                let f_u32 = u32::try_from(out_main.len()).map_err(|_| "full_toc_size u32 overflow")?;
                (c_u32, f_u32, None)
            } else {
                let f_u32 = u32::try_from(out_main.len()).map_err(|_| "full_toc_size u32 overflow")?;
                (f_u32, f_u32, None)
            }
        }
        1 => {
            let extra_len = final_extra_buf.as_ref().map_or(0, Vec::len);
            let c_u32 = u32::try_from(out_main.len()).map_err(|_| "mode 1 compact_toc_size u32 overflow")?;
            let f_u32 = out_main
                .len()
                .checked_add(extra_len)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or("mode 1 full_toc_size u32 overflow")?;
            (c_u32, f_u32, final_extra_buf)
        }
        _ => {
            let c_u32 = u32::try_from(out_main.len()).map_err(|_| "mode 2 compact_toc_size u32 overflow")?;
            let f_u32 = orig_hdr.full_toc_size.max(c_u32);
            (c_u32, f_u32, None)
        }
    };

    out_main[0x04..0x08].copy_from_slice(&final_full.to_le_bytes());
    out_main[0x08..0x0C].copy_from_slice(&final_compact.to_le_bytes());
    out_main[0x24..0x28].copy_from_slice(&new_entry_count.to_le_bytes());
    out_main[0x2C] = new_idx_bytes;

    Ok(PatchedToc {
        main_buf: out_main,
        extra_buf: returned_extra,
        redirects_applied: patch.redirects.len(),
        adds_applied: patch.adds.len(),
    })
}

/// Checks whether `DARNER_OPENSIX_LITE` is enabled (ON by default unless `0`/`false`/`off`/`no`).
pub fn enabled_for(val: Option<&str>) -> bool {
    !val.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

fn disabled() -> bool {
    !enabled_for(std::env::var(SWITCH).ok().as_deref())
}

/// Resolves `<mods>` and `<mods>\opensix` search roots (identical order to `opensix_vfs.rs`).
pub fn search_roots() -> Vec<PathBuf> {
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
}

/// Locates `<mods>\opensix-lite.txt` or `<mods>\opensix\opensix-lite.txt`.
pub fn find_manifest(roots: &[PathBuf]) -> Option<PathBuf> {
    roots.iter().map(|r| r.join(MANIFEST_FILENAME)).find(|p| p.is_file())
}

fn load_manifest_from_path(path: &Path) -> Result<Manifest, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("failed reading {}: {e}", path.display()))?;
    parse_manifest(&text).map_err(|e| format!("{}: {e}", path.display()))
}

#[inline]
unsafe fn retail_parse_toc(toc_view: *mut u8, mode: u32, toc_buf: *mut u8, extra_buf: *mut u8) {
    let f: extern "win64" fn(*mut u8, u32, *mut u8, *mut u8) =
        unsafe { std::mem::transmute(TITLE_BASE.load(Ordering::Relaxed) + RPF9_PARSE_TOC_RVA) };
    f(toc_view, mode, toc_buf, extra_buf);
}

#[inline]
unsafe fn retail_verify_toc(toc_view: *mut u8, packfile_info: *mut u8) -> u8 {
    let f: extern "win64" fn(*mut u8, *mut u8) -> u8 =
        unsafe { std::mem::transmute(TITLE_BASE.load(Ordering::Relaxed) + RPF9_VERIFY_RVA) };
    f(toc_view, packfile_info)
}

#[inline]
unsafe fn retail_alloc_toc(size: usize) -> *mut u8 {
    let f: extern "win64" fn(usize) -> *mut u8 =
        unsafe { std::mem::transmute(TITLE_BASE.load(Ordering::Relaxed) + TOC_ALLOC_RVA) };
    f(size)
}

#[inline]
unsafe fn retail_free(ptr: *mut u8) {
    if !ptr.is_null() {
        let f: extern "win64" fn(*mut u8) =
            unsafe { std::mem::transmute(TITLE_BASE.load(Ordering::Relaxed) + GAME_FREE_RVA) };
        f(ptr);
    }
}

/// Attempts to patch a decrypted, verified RPF9 TOC owned by `archive` (`fiPackfile9`).
/// Returns `Some((new_main_ptr, new_extra_ptr))` if patched, or `None` if untouched or failed closed.
unsafe fn try_patch_live_archive(
    archive: *mut u8,
    mode: u32,
    toc_buf: *mut u8,
    extra_buf: *mut u8,
) -> Option<(*mut u8, *mut u8)> {
    let manifest = MANIFEST.get()?;
    if archive.is_null() || toc_buf.is_null() || !matches!(mode, 0 | 1 | 2) {
        return None;
    }

    // Read the 64-byte header to check magic & `archive_id` (`+0x10`).
    // SAFETY: `toc_buf` has just passed `Rpf9_Verify` (`0x008EC200`), guaranteeing at least 0x40 valid bytes.
    let hdr_slice = unsafe { std::slice::from_raw_parts(toc_buf, RPF9_HEADER_SIZE) };
    let hdr = Rpf9Header::parse(hdr_slice).ok()?;
    let patch = manifest.archives.get(&hdr.archive_id)?;

    // Determine exact readable byte lengths of `toc_buf` and `extra_buf` (proven in `0x01FB2600`).
    let main_len = match mode {
        0 => hdr.full_toc_size as usize,
        1 | 2 => hdr.compact_toc_size as usize,
        _ => return None,
    };
    if main_len < RPF9_HEADER_SIZE {
        return None;
    }
    let extra_slice = if mode == 1 && !extra_buf.is_null() && hdr.full_toc_size > hdr.compact_toc_size {
        let extra_len = (hdr.full_toc_size - hdr.compact_toc_size) as usize;
        // SAFETY: `0x01FB2600` allocated `full_toc_size - compact_toc_size` bytes into `extra_buf`.
        Some(unsafe { std::slice::from_raw_parts(extra_buf, extra_len) })
    } else {
        None
    };
    // SAFETY: `0x01FB2600` / `0x011A89C0` allocated `main_len` bytes into `toc_buf`.
    let main_slice = unsafe { std::slice::from_raw_parts(toc_buf, main_len) };

    let patched = match apply_archive_patch(mode, main_slice, extra_slice, patch) {
        Ok(p) => p,
        Err(why) => {
            FAILED_PATCHES.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(
                archive_id = format_args!("{:016X}", hdr.archive_id),
                mode,
                why,
                "[solstice] OpenSix-Lite RPF9 TOC patch skipped (fail-closed)"
            );
            return None;
        }
    };

    // Allocate replacement buffer(s) via retail `0x04F97130` (16-byte aligned, freed via `0x04D9C130` on Unmount).
    let new_main_ptr = unsafe { retail_alloc_toc(patched.main_buf.len()) };
    if new_main_ptr.is_null() {
        FAILED_PATCHES.fetch_add(1, Ordering::Relaxed);
        tracing::warn!(
            archive_id = format_args!("{:016X}", hdr.archive_id),
            bytes = patched.main_buf.len(),
            "[solstice] OpenSix-Lite RPF9 TOC alloc returned NULL (fail-closed)"
        );
        return None;
    }

    let new_extra_ptr = if let Some(ref extra_bytes) = patched.extra_buf {
        let p = unsafe { retail_alloc_toc(extra_bytes.len()) };
        if p.is_null() {
            unsafe { retail_free(new_main_ptr) };
            FAILED_PATCHES.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(
                archive_id = format_args!("{:016X}", hdr.archive_id),
                bytes = extra_bytes.len(),
                "[solstice] OpenSix-Lite RPF9 extra TOC alloc returned NULL (fail-closed)"
            );
            return None;
        }
        // SAFETY: freshly allocated `extra_bytes.len()` bytes.
        unsafe { std::ptr::copy_nonoverlapping(extra_bytes.as_ptr(), p, extra_bytes.len()) };
        p
    } else {
        extra_buf
    };

    // SAFETY: freshly allocated `patched.main_buf.len()` bytes.
    unsafe { std::ptr::copy_nonoverlapping(patched.main_buf.as_ptr(), new_main_ptr, patched.main_buf.len()) };

    // Swap `[archive + 0x18]` (and `[archive + 0x20]` when rebuilt) and free replaced heap buffers.
    // SAFETY: `archive` is a live `fiPackfile9` owning `[+0x18]`/`[+0x20]`/`[+0x7C]` (verified by callers).
    unsafe {
        let flags_ptr = archive.add(ARCHIVE_FLAGS_OFF);
        let borrowed = (*flags_ptr & ARCHIVE_BORROWED_TOC_BIT) != 0;
        (archive.add(ARCHIVE_TOC_BUF_OFF) as *mut *mut u8).write(new_main_ptr);
        if borrowed {
            *flags_ptr &= !ARCHIVE_BORROWED_TOC_BIT;
        } else {
            retail_free(toc_buf);
        }
        if patched.extra_buf.is_some() {
            (archive.add(ARCHIVE_EXTRA_BUF_OFF) as *mut *mut u8).write(new_extra_ptr);
            retail_free(extra_buf);
        }
    }

    let count = PATCHED_ARCHIVES.fetch_add(1, Ordering::Relaxed) + 1;
    APPLIED_REDIRECTS.fetch_add(patched.redirects_applied as u64, Ordering::Relaxed);
    APPLIED_ADDS.fetch_add(patched.adds_applied as u64, Ordering::Relaxed);
    tracing::info!(
        archive_id = format_args!("{:016X}", hdr.archive_id),
        mode,
        redirects = patched.redirects_applied,
        adds = patched.adds_applied,
        old_bytes = main_len,
        new_bytes = patched.main_buf.len(),
        total_patched = count,
        "[solstice] OpenSix-Lite RPF9 TOC patched cleanly"
    );
    Some((new_main_ptr, new_extra_ptr))
}

/// Mount #1 (`+0x00FC267B`): replaces `call Rpf9_ParseToc` immediately AFTER `Rpf9_Verify` returns `true`.
extern "win64" fn hook_mount1_post_verify_parse(
    toc_view: *mut u8,
    mode: u32,
    mut toc_buf: *mut u8,
    mut extra_buf: *mut u8,
) {
    if !toc_view.is_null() && !toc_buf.is_null() {
        // SAFETY: `+0x00FC2675` loads `rcx = rsi + 0x28`; double-check `[rsi + 0x18] == toc_buf` & `[rsi + 0x20] == extra_buf`.
        let archive = unsafe { toc_view.sub(ARCHIVE_TOC_VIEW_OFF) };
        let stored_toc = unsafe { (archive.add(ARCHIVE_TOC_BUF_OFF) as *const *mut u8).read() };
        let stored_extra = unsafe { (archive.add(ARCHIVE_EXTRA_BUF_OFF) as *const *mut u8).read() };
        if stored_toc == toc_buf
            && stored_extra == extra_buf
            && let Some((new_main, new_extra)) = unsafe { try_patch_live_archive(archive, mode, toc_buf, extra_buf) }
        {
            toc_buf = new_main;
            extra_buf = new_extra;
        }
    }
    unsafe { retail_parse_toc(toc_view, mode, toc_buf, extra_buf) };
}

/// Mount #2 (`+0x00FA8805`): wraps `call Rpf9_Verify` on nested/memory RPF9 mounts.
extern "win64" fn hook_mount2_verify(toc_view: *mut u8, packfile_info: *mut u8) -> u8 {
    let ok = unsafe { retail_verify_toc(toc_view, packfile_info) };
    if ok == 0 {
        return 0;
    }
    if !toc_view.is_null() {
        // SAFETY: `+0x00FA87EA` loads `rdi = rcx + 0x28`; double-check `[rsi + 0x18] == [toc_view + 0x08]`.
        let archive = unsafe { toc_view.sub(ARCHIVE_TOC_VIEW_OFF) };
        let stored_toc = unsafe { (archive.add(ARCHIVE_TOC_BUF_OFF) as *const *mut u8).read() };
        let view_base = unsafe { (toc_view.add(TOC_VIEW_BASE_OFF) as *const *mut u8).read() };
        let stored_extra = unsafe { (archive.add(ARCHIVE_EXTRA_BUF_OFF) as *const *mut u8).read() };
        if !stored_toc.is_null()
            && stored_toc == view_base
            && stored_extra.is_null()
            && let Some((new_main, _)) = unsafe { try_patch_live_archive(archive, 0, stored_toc, std::ptr::null_mut()) }
        {
            // Re-parse `TocView` against the rebuilt TOC buffer before `+0x00FA8822` runs `PostParse`.
            unsafe { retail_parse_toc(toc_view, 0, new_main, std::ptr::null_mut()) };
        }
    }
    ok
}

fn verify_retail_bytes(base: usize, rva: usize, expected: &[u8], label: &str) -> Result<(), String> {
    // SAFETY: `base` is the mapped `1.0.2.1` title image.
    let actual = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
    if actual != expected {
        return Err(format!("OpenSix-Lite byte mismatch at {label} (+{rva:#x})"));
    }
    Ok(())
}

/// Loads `<mods>\opensix-lite.txt` (if present) and installs the post-verify RPF9 TOC hooks.
///
/// # Safety
/// The `1.0.2.1` title image is mapped at `base` and no title threads are executing yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if disabled() {
        tracing::info!("the engine: OpenSix-Lite RPF9 TOC patcher disabled ({SWITCH}=0)");
        return Ok(());
    }
    let roots = search_roots();
    let Some(manifest_path) = find_manifest(&roots) else {
        return Ok(());
    };
    let manifest = match load_manifest_from_path(&manifest_path) {
        Ok(m) => m,
        Err(why) => {
            tracing::warn!(why, "[solstice] OpenSix-Lite manifest invalid — leaving retail RPF9 TOCs unmodified (fail-closed)");
            return Ok(());
        }
    };
    if manifest.is_empty() {
        tracing::info!(path = %manifest_path.display(), "[solstice] OpenSix-Lite manifest is empty — no RPF9 hooks installed");
        return Ok(());
    }

    // Verify every retail target byte sequence BEFORE patching anything (all-or-nothing fail-closed).
    verify_retail_bytes(base, RPF9_PARSE_TOC_RVA, &RPF9_PARSE_TOC_PREFIX, "Rpf9_ParseToc")?;
    verify_retail_bytes(base, RPF9_VERIFY_RVA, &RPF9_VERIFY_PREFIX, "Rpf9_Verify")?;
    verify_retail_bytes(base, TOC_ALLOC_RVA, &TOC_ALLOC_BYTES, "TocAlloc")?;
    verify_retail_bytes(base, GAME_FREE_RVA, &GAME_FREE_BYTES, "GameFree")?;
    verify_retail_bytes(base, MOUNT1_PARSE_CALL_RVA, &MOUNT1_PARSE_CALL_BYTES, "Mount1_ParseCall")?;
    verify_retail_bytes(base, MOUNT2_VERIFY_CALL_RVA, &MOUNT2_VERIFY_CALL_BYTES, "Mount2_VerifyCall")?;

    let redirects = manifest.redirect_count;
    let adds = manifest.add_count;
    let archives = manifest.archive_count();
    let _ = MANIFEST.set(manifest);
    TITLE_BASE.store(base, Ordering::Relaxed);

    // SAFETY: byte-verified call sites in stopped `1.0.2.1` title image.
    unsafe {
        darner_loader::call_site(
            base + MOUNT1_PARSE_CALL_RVA,
            &MOUNT1_PARSE_CALL_BYTES,
            hook_mount1_post_verify_parse as *const () as usize,
        )
        .map_err(|why| format!("OpenSix-Lite Mount1 call_site +{MOUNT1_PARSE_CALL_RVA:#x}: {why}"))?;
        darner_loader::call_site(
            base + MOUNT2_VERIFY_CALL_RVA,
            &MOUNT2_VERIFY_CALL_BYTES,
            hook_mount2_verify as *const () as usize,
        )
        .map_err(|why| format!("OpenSix-Lite Mount2 call_site +{MOUNT2_VERIFY_CALL_RVA:#x}: {why}"))?;
    }

    tracing::info!(
        path = %manifest_path.display(),
        archives,
        redirects,
        adds,
        "[solstice] OpenSix-Lite RPF9 TOC patcher active (post-verify Mount1 +0xfc267b & Mount2 +0xfa8805; {SWITCH}=0 disables)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pure-Rust reimplementation of retail `0x00038300` (`CellGetter` + `0x04DB65B0` + `0x055B2600`)
    /// so tests verify rebuilt TOCs against the exact retail reader formulas!
    fn retail_get_cell<'a>(
        mode: u32,
        main_buf: &'a [u8],
        extra_buf: Option<&'a [u8]>,
        col_id: u64,
        entry_idx: u32,
    ) -> Option<&'a [u8]> {
        let hdr = Rpf9Header::parse(main_buf).ok()?;
        let layout = Rpf9MainLayout::compute(&hdr).ok()?;
        let cols = read_column_descs(main_buf, &layout, hdr.num_columns).ok()?;
        let ci = cols.iter().position(|c| c.col_id == col_id)?;
        let main_cols = hdr.main_columns();
        if entry_idx >= hdr.entry_count {
            return None;
        }
        let desc = cols[ci];
        let stride = usize::from(desc.stride);
        if ci < main_cols {
            let row_idx = read_row_idx(
                main_buf,
                layout.p_main_rmat,
                hdr.row_index_bytes,
                (entry_idx as usize) * main_cols + ci,
            )
            .ok()??;
            assert!(row_idx < desc.row_count);
            let start = layout.p_main_cdata + desc.byte_offset as usize + (row_idx as usize) * stride;
            main_buf.get(start..start + stride)
        } else {
            let extra_cols = hdr.extra_columns();
            let ec = ci - main_cols;
            let (eb, base) = match mode {
                0 => (main_buf, hdr.compact_toc_size as usize),
                1 => (extra_buf?, 0usize),
                _ => return None,
            };
            let el = Rpf9ExtraLayout::compute(base, extra_cols, hdr.entry_count, hdr.row_index_bytes).ok()?;
            let row_idx = read_row_idx(
                eb,
                el.p_extra_rmat,
                hdr.row_index_bytes,
                (entry_idx as usize) * extra_cols + ec,
            )
            .ok()??;
            assert!(row_idx < desc.row_count);
            let start = el.p_extra_cdata + desc.byte_offset as usize + (row_idx as usize) * stride;
            eb.get(start..start + stride)
        }
    }

    /// Reads chunk items through retail `0x01330580` self-relative `Rpf9ChunkRow` addressing!
    fn retail_get_chunks<'a>(main_buf: &'a [u8], entry_idx: u32) -> Option<(u8, u8, &'a [u8])> {
        let hdr = Rpf9Header::parse(main_buf).ok()?;
        let layout = Rpf9MainLayout::compute(&hdr).ok()?;
        let cols = read_column_descs(main_buf, &layout, hdr.num_columns).ok()?;
        let ci = cols.iter().position(|c| c.col_id == COL_CHUNK_ROW)?;
        let main_cols = hdr.main_columns();
        let row_idx = read_row_idx(
            main_buf,
            layout.p_main_rmat,
            hdr.row_index_bytes,
            (entry_idx as usize) * main_cols + ci,
        )
        .ok()??;
        let row_abs = layout.p_main_cdata + cols[ci].byte_offset as usize + (row_idx as usize) * RPF9_CHUNK_ROW_SIZE;
        let rel = read_u32_le(main_buf, row_abs).ok()? as usize;
        let count = read_u16_le(main_buf, row_abs + 4).ok()? as usize;
        let flags_b = main_buf[row_abs + 6];
        let rk = main_buf[row_abs + 7];
        let start = row_abs + rel;
        Some((flags_b, rk, main_buf.get(start..start + count * 8)?))
    }

    /// Builds a valid synthetic RPF9 TOC matching retail `0x0087AFF0` & `0x0087B0F0` layout.
    struct SyntheticToc {
        main_buf: Vec<u8>,
        extra_buf: Option<Vec<u8>>,
        rec_offsets: Vec<u32>,
        chk_offsets: Vec<u32>,
        flags_payload_abs: usize,
    }

    fn build_synthetic_rpf9(
        archive_id: u64,
        mode: u32,
        row_index_bytes: u8,
        entry_count: usize,
        with_extra_col: bool,
    ) -> SyntheticToc {
        let num_extra_columns: u16 = if with_extra_col { 1 } else { 0 };
        let main_cols = 5usize; // NAME_HASH, RECORD_RES (20B), CHUNK_ROW (8B), FLAGS_SELF_REL (8B), D07A (8B)
        let num_columns = (main_cols + usize::from(num_extra_columns)) as u16;
        let hdr = Rpf9Header {
            full_toc_size: 0,
            compact_toc_size: 0,
            archive_id,
            num_sections: 1,
            section_data_size: 0x20,
            num_columns,
            num_extra_columns,
            entry_count: entry_count as u32,
            row_index_bytes,
            flags: 0x0F, // bit 0 = 16-byte alignment
        };
        let layout = Rpf9MainLayout::compute(&hdr).unwrap();

        let mut buf = vec![0u8; layout.p_main_cdata];
        buf[0x00..0x04].copy_from_slice(&RPF9_MAGIC.to_le_bytes());
        buf[0x10..0x18].copy_from_slice(&archive_id.to_le_bytes());
        buf[0x1A..0x1C].copy_from_slice(&hdr.num_sections.to_le_bytes());
        buf[0x1C..0x20].copy_from_slice(&hdr.section_data_size.to_le_bytes());
        buf[0x20..0x22].copy_from_slice(&hdr.num_columns.to_le_bytes());
        buf[0x22..0x24].copy_from_slice(&hdr.num_extra_columns.to_le_bytes());
        buf[0x24..0x28].copy_from_slice(&hdr.entry_count.to_le_bytes());
        buf[0x2C] = row_index_bytes;
        buf[0x2D] = hdr.flags;

        // Populate main_rmat: col 0,1,2 -> 1:1 row index `e`; col 3 (FLAGS_SELF_REL) -> row 0 (deduped); col 4 (D07A) -> row 0.
        let mut rmat = Vec::new();
        for e in 0..entry_count {
            push_row_idx(&mut rmat, row_index_bytes, Some(e as u32)).unwrap();
            push_row_idx(&mut rmat, row_index_bytes, Some(e as u32)).unwrap();
            push_row_idx(&mut rmat, row_index_bytes, Some(e as u32)).unwrap();
            push_row_idx(&mut rmat, row_index_bytes, Some(0)).unwrap();
            push_row_idx(&mut rmat, row_index_bytes, Some(0)).unwrap();
        }
        buf[layout.p_main_rmat..layout.p_main_rmat + rmat.len()].copy_from_slice(&rmat);

        // Col 0: NAME_HASH (8 B)
        let off_name = (buf.len() - layout.p_main_cdata) as u32;
        for e in 0..entry_count {
            buf.extend_from_slice(&(0x1000_0000_0000_0000u64 + e as u64).to_le_bytes());
        }

        // Col 1: RECORD_RESOURCE (20 B)
        let aligned = align_up(buf.len(), 8).unwrap();
        buf.resize(aligned, 0);
        let off_rec = (buf.len() - layout.p_main_cdata) as u32;
        let mut rec_offsets = Vec::new();
        for e in 0..entry_count {
            rec_offsets.push(buf.len() as u32);
            let mut rec = [0u8; 20];
            rec[0..4].copy_from_slice(&(0xAA00u32 + e as u32).to_le_bytes());
            rec[16..20].copy_from_slice(&1u32.to_le_bytes());
            buf.extend_from_slice(&rec);
        }

        // Col 2: COL_CHUNK_ROW (8 B) — placeholders patched after chunk pool written
        let aligned = align_up(buf.len(), 8).unwrap();
        buf.resize(aligned, 0);
        let off_chk = (buf.len() - layout.p_main_cdata) as u32;
        let mut chk_offsets = Vec::new();
        for _ in 0..entry_count {
            chk_offsets.push(buf.len() as u32);
            buf.extend_from_slice(&[0u8; 8]);
        }

        // Col 3: COL_FLAGS_SELF_REL (8 B, 1 shared row pointing to a 13-byte payload at tail!)
        let aligned = align_up(buf.len(), 8).unwrap();
        buf.resize(aligned, 0);
        let off_flags = (buf.len() - layout.p_main_cdata) as u32;
        let flags_row_abs = buf.len();
        buf.extend_from_slice(&[0u8; 8]);

        // Col 4: D07A10F04686160D (8 B, 1 shared row)
        let off_d07a = (buf.len() - layout.p_main_cdata) as u32;
        buf.extend_from_slice(&[0x80, 0x8A, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00]);

        // Write chunk_items pool for existing entries
        for e in 0..entry_count {
            let pool_pos = buf.len();
            let item = 0xC000_0000_0000_1000u64 + e as u64;
            buf.extend_from_slice(&item.to_le_bytes());
            let row_abs = chk_offsets[e] as usize;
            let rel = (pool_pos - row_abs) as u32;
            buf[row_abs..row_abs + 4].copy_from_slice(&rel.to_le_bytes());
            buf[row_abs + 4..row_abs + 6].copy_from_slice(&1u16.to_le_bytes());
            buf[row_abs + 6] = RPF9_CHUNK_ROW_SIZE as u8; // real RPF9 chunk item stride = 8
            buf[row_abs + 7] = 0x02;
        }

        // Write 13-byte self-relative flags payload & backpatch `flags_row_abs`
        let flags_payload_abs = buf.len();
        buf.extend_from_slice(b"SOLSTICE_FLAG");
        let flags_rel = (flags_payload_abs - flags_row_abs) as u32;
        buf[flags_row_abs..flags_row_abs + 4].copy_from_slice(&flags_rel.to_le_bytes());
        buf[flags_row_abs + 4..flags_row_abs + 8].copy_from_slice(&0x4000_000Du32.to_le_bytes());

        // Write column descriptors
        let mut descs = vec![
            Rpf9ColumnDesc { col_id: COL_NAME_HASH, row_count: entry_count as u32, byte_offset: off_name, stride: 8, tail_bytes: [0; 6] },
            Rpf9ColumnDesc { col_id: COL_RECORD_RESOURCE, row_count: entry_count as u32, byte_offset: off_rec, stride: 20, tail_bytes: [0; 6] },
            Rpf9ColumnDesc { col_id: COL_CHUNK_ROW, row_count: entry_count as u32, byte_offset: off_chk, stride: 8, tail_bytes: [0; 6] },
            Rpf9ColumnDesc { col_id: COL_FLAGS_SELF_REL, row_count: 1, byte_offset: off_flags, stride: 8, tail_bytes: [0; 6] },
            Rpf9ColumnDesc { col_id: 0xD07A_10F0_4686_160D, row_count: 1, byte_offset: off_d07a, stride: 8, tail_bytes: [0; 6] },
        ];

        // Optional extra column (stride 4)
        let extra_raw = if with_extra_col {
            let el = Rpf9ExtraLayout::compute(0, 1, entry_count as u32, row_index_bytes).unwrap();
            let mut eb = vec![0u8; el.p_extra_cdata];
            let mut erm = Vec::new();
            for e in 0..entry_count {
                push_row_idx(&mut erm, row_index_bytes, Some(e as u32)).unwrap();
            }
            eb[el.p_extra_rmat..el.p_extra_rmat + erm.len()].copy_from_slice(&erm);
            for e in 0..entry_count {
                eb.extend_from_slice(&(0xEE00u32 + e as u32).to_le_bytes());
            }
            descs.push(Rpf9ColumnDesc {
                col_id: 0x1111_2222_3333_4444,
                row_count: entry_count as u32,
                byte_offset: 0,
                stride: 4,
                tail_bytes: [0; 6],
            });
            Some(eb)
        } else {
            None
        };

        for (i, d) in descs.iter().enumerate() {
            write_column_desc(&mut buf, &layout, i, d);
        }

        let extra_buf = match (mode, extra_raw) {
            (0, Some(eb)) => {
                let compact = align_up(buf.len(), 16).unwrap();
                buf.resize(compact, 0);
                buf.extend_from_slice(&eb);
                let full_len = buf.len() as u32;
                buf[0x08..0x0C].copy_from_slice(&(compact as u32).to_le_bytes());
                buf[0x04..0x08].copy_from_slice(&full_len.to_le_bytes());
                None
            }
            (1, Some(eb)) => {
                let compact = buf.len() as u32;
                let full = (buf.len() + eb.len()) as u32;
                buf[0x08..0x0C].copy_from_slice(&compact.to_le_bytes());
                buf[0x04..0x08].copy_from_slice(&full.to_le_bytes());
                Some(eb)
            }
            _ => {
                let sz = buf.len() as u32;
                buf[0x08..0x0C].copy_from_slice(&sz.to_le_bytes());
                buf[0x04..0x08].copy_from_slice(&sz.to_le_bytes());
                None
            }
        };

        SyntheticToc { main_buf: buf, extra_buf, rec_offsets, chk_offsets, flags_payload_abs }
    }

    #[test]
    fn parser_rejects_malformed_lines_cleanly() {
        assert!(parse_manifest("bogus 1234").is_err());
        assert!(parse_manifest("redirect 1234 40 48").is_err()); // missing tokens
        // Body-relative offsets < 0x40 (measured from `toc + 0x40`) ARE valid in `opensix-lite.txt`!
        assert!(parse_manifest("redirect 1234 20 48 AABBCCDD 02 0102030405060708").is_ok());
        assert!(parse_manifest("redirect 1234 40 48 AABBCCDD 02 010203").is_err()); // chunk_items not multiple of 8
        assert!(parse_manifest("add 1234 02 0102030405060708").is_err()); // no column pairs
        assert!(parse_manifest("add 1234 02 0102030405060708 1111=AA 1111=BB").is_err()); // duplicate column
        assert!(parse_manifest("add 1234 02 0102030405060708 1111=ZZ").is_err()); // invalid hex
        assert!(enabled_for(None));
        assert!(enabled_for(Some("1")));
        assert!(!enabled_for(Some("0")));
        assert!(!enabled_for(Some("false")));
        assert!(!enabled_for(Some("OFF")));
    }

    #[test]
    fn parser_parses_100_percent_of_real_opensix_lite_manifest_when_present() {
        let Some(sample_env) = std::env::var_os("SOLSTICE_TEST_OPENSIX_MANIFEST") else {
            return;
        };
        let sample = Path::new(&sample_env);
        if !sample.is_file() {
            return;
        }
        let text = std::fs::read_to_string(sample).expect("read real opensix-lite.txt");
        let manifest = parse_manifest(&text).expect("parse 100% of real opensix-lite.txt with 0 errors");
        assert_eq!(manifest.redirect_count, 689);
        assert_eq!(manifest.add_count, 402);
        assert_eq!(manifest.archive_count(), 20);
        let add_archive = manifest.archives.get(&0x1219_834F_8708_6CD0).expect("1219834F87086CD0 present");
        assert_eq!(add_archive.redirects.len(), 1);
        assert_eq!(add_archive.adds.len(), 402);
        for a in &add_archive.adds {
            assert_eq!(a.row_kind, 0x02);
            assert_eq!(a.columns.len(), 4);
            assert!(a.chunk_items.len().is_multiple_of(8));
        }
    }

    #[test]
    fn redirect_patches_record_and_chunk_row_in_place_with_body_relative_offsets() {
        let aid = 0xBABF_C98E_E48D_C6E1;
        let syn = build_synthetic_rpf9(aid, 0, 1, 3, true);
        let new_rec = vec![0x96, 0x19, 0x0B, 0x00, 0x02, 0x00, 0x12, 0x00, 0xE1, 0x9F, 0x00, 0x00, 0x00, 0x5E, 0xB0, 0x09, 0x03, 0x00, 0x00, 0x00];
        let new_chunks: Vec<u8> = [0x1111_2222_3333_4444u64, 0x5555_6666_7777_8888u64, 0x9999_AAAA_BBBB_CCCCu64]
            .into_iter()
            .flat_map(u64::to_le_bytes)
            .collect();
        // Regression test: passing TOC-relative offsets (missing `-0x40` body-relative convention)
        // MUST fail closed on the ChunkRow `[stride=8, row_kind]` invariant!
        let bad_off_by_64 = ArchivePatch {
            redirects: vec![RedirectRule {
                archive_id: aid,
                record_at: syn.rec_offsets[1],
                chunk_row_at: syn.chk_offsets[1],
                record: new_rec.clone(),
                row_kind: 0x02,
                chunk_items: new_chunks.clone(),
            }],
            adds: Vec::new(),
        };
        assert!(
            apply_archive_patch(0, &syn.main_buf, None, &bad_off_by_64).is_err(),
            "off-by-0x40 redirect offset must fail closed on ChunkRow validation"
        );

        let patch = ArchivePatch {
            redirects: vec![RedirectRule {
                archive_id: aid,
                record_at: syn.rec_offsets[1] - RPF9_HEADER_SIZE as u32,
                chunk_row_at: syn.chk_offsets[1] - RPF9_HEADER_SIZE as u32,
                record: new_rec.clone(),
                row_kind: 0x02,
                chunk_items: new_chunks.clone(),
            }],
            adds: Vec::new(),
        };

        let out = apply_archive_patch(0, &syn.main_buf, None, &patch).expect("redirect patch succeeds");
        assert_eq!(out.redirects_applied, 1);
        assert_eq!(out.adds_applied, 0);

        // Verify entry 1 record + chunks updated, stride (8) intact, entry 0 & 2 & extra col untouched!
        assert_eq!(retail_get_cell(0, &out.main_buf, None, COL_RECORD_RESOURCE, 1).unwrap(), new_rec.as_slice());
        assert_eq!(retail_get_chunks(&out.main_buf, 1).unwrap(), (8, 0x02, new_chunks.as_slice()));
        assert_eq!(retail_get_chunks(&out.main_buf, 0).unwrap(), (8, 0x02, &0xC000_0000_0000_1000u64.to_le_bytes()[..]));
        assert_eq!(retail_get_cell(0, &out.main_buf, None, 0x1111_2222_3333_4444, 2).unwrap(), &0xEE02u32.to_le_bytes()[..]);
        // Verify self-relative FLAGS column payload is still untouched at exact original offset!
        let flags_cell = retail_get_cell(0, &out.main_buf, None, COL_FLAGS_SELF_REL, 1).unwrap();
        let flags_cell_off = flags_cell.as_ptr() as usize - out.main_buf.as_ptr() as usize;
        let rel = u32::from_le_bytes(flags_cell[0..4].try_into().unwrap()) as usize;
        assert_eq!(&out.main_buf[flags_cell_off + rel..flags_cell_off + rel + 13], b"SOLSTICE_FLAG");
        let _ = syn.flags_payload_abs;
    }

    #[test]
    fn combined_redirect_and_add_dedups_self_rel_widens_u8_to_u16_and_preserves_extra() {
        // Start with 253 entries (`row_index_bytes = 1`) and add 4 entries -> 257 entries, forcing u8 -> u16 widening!
        let aid = 0x1219_834F_8708_6CD0;
        let syn = build_synthetic_rpf9(aid, 0, 1, 253, true);
        let existing_flags_cell = retail_get_cell(0, &syn.main_buf, None, COL_FLAGS_SELF_REL, 0).unwrap().to_vec();
        let existing_d07a_cell = vec![0x80, 0x8A, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00];

        let redir_rec = vec![0x77u8; 20];
        let redir_chunks = 0xDEAD_BEEF_CAFE_0001u64.to_le_bytes().to_vec();
        let mut adds = Vec::new();
        for k in 0..4u64 {
            let mut rec = vec![0u8; 20];
            rec[0..8].copy_from_slice(&(0x9000_0000_0000_0000u64 + k).to_le_bytes());
            let chunks: Vec<u8> = [0xF000_0000_0000_0000u64 + k, 0xF000_0000_0000_0100u64 + k]
                .into_iter()
                .flat_map(u64::to_le_bytes)
                .collect();
            adds.push(AddRule {
                archive_id: aid,
                row_kind: 0x02,
                chunk_items: chunks,
                columns: vec![
                    (COL_NAME_HASH, (0xABCD_0000_0000_0000u64 + k).to_le_bytes().to_vec()),
                    (COL_FLAGS_SELF_REL, existing_flags_cell.clone()),
                    (COL_RECORD_RESOURCE, rec),
                    (0xD07A_10F0_4686_160D, existing_d07a_cell.clone()),
                ],
            });
        }

        let patch = ArchivePatch {
            redirects: vec![RedirectRule {
                archive_id: aid,
                record_at: syn.rec_offsets[10] - RPF9_HEADER_SIZE as u32,
                chunk_row_at: syn.chk_offsets[10] - RPF9_HEADER_SIZE as u32,
                record: redir_rec.clone(),
                row_kind: 0x02,
                chunk_items: redir_chunks.clone(),
            }],
            adds,
        };

        let out = apply_archive_patch(0, &syn.main_buf, None, &patch).expect("combined redirect + add + widen succeeds");
        let hdr = Rpf9Header::parse(&out.main_buf).unwrap();
        assert_eq!(hdr.entry_count, 257);
        assert_eq!(hdr.row_index_bytes, 2); // widened u8 -> u16!
        assert_eq!(hdr.full_toc_size as usize, out.main_buf.len());

        // Redirected entry 10 survived the add rebuild intact!
        assert_eq!(retail_get_cell(0, &out.main_buf, None, COL_RECORD_RESOURCE, 10).unwrap(), redir_rec.as_slice());
        assert_eq!(retail_get_chunks(&out.main_buf, 10).unwrap(), (8, 0x02, redir_chunks.as_slice()));

        // Existing entry 0 & extra col survived intact!
        assert_eq!(retail_get_chunks(&out.main_buf, 0).unwrap(), (8, 0x02, &0xC000_0000_0000_1000u64.to_le_bytes()[..]));
        assert_eq!(retail_get_cell(0, &out.main_buf, None, 0x1111_2222_3333_4444, 252).unwrap(), &(0xEE00u32 + 252).to_le_bytes()[..]);

        // Newly added entry 256 has exact name hash, record, chunks (stride=8!), deduped self-relative flags payload, and None extra col!
        assert_eq!(
            retail_get_cell(0, &out.main_buf, None, COL_NAME_HASH, 256).unwrap(),
            &(0xABCD_0000_0000_0003u64).to_le_bytes()[..]
        );
        let added_chunks_expected: Vec<u8> = [0xF000_0000_0000_0003u64, 0xF000_0000_0000_0103u64]
            .into_iter()
            .flat_map(u64::to_le_bytes)
            .collect();
        assert_eq!(retail_get_chunks(&out.main_buf, 256).unwrap(), (8, 0x02, added_chunks_expected.as_slice()));
        assert!(retail_get_cell(0, &out.main_buf, None, 0x1111_2222_3333_4444, 256).is_none());

        // Self-relative FLAGS column payload STILL resolves cleanly after rigid cdata shift!
        let flags_cell = retail_get_cell(0, &out.main_buf, None, COL_FLAGS_SELF_REL, 256).unwrap();
        let flags_cell_off = flags_cell.as_ptr() as usize - out.main_buf.as_ptr() as usize;
        let rel = u32::from_le_bytes(flags_cell[0..4].try_into().unwrap()) as usize;
        assert_eq!(&out.main_buf[flags_cell_off + rel..flags_cell_off + rel + 13], b"SOLSTICE_FLAG");
    }

    #[test]
    fn mode1_split_extra_buffer_rebuild_and_fail_closed_guards() {
        let aid = 0x1219_834F_8708_6CD0;
        let syn = build_synthetic_rpf9(aid, 1, 2, 4, true);
        let existing_flags_cell = retail_get_cell(1, &syn.main_buf, syn.extra_buf.as_deref(), COL_FLAGS_SELF_REL, 0)
            .unwrap()
            .to_vec();

        // Fail closed when an `add` tries to inject an unknown row into a self-relative column (`97C27D974803FFEC` or `D07A10F04686160D`).
        let bad_self_rel = ArchivePatch {
            redirects: Vec::new(),
            adds: vec![AddRule {
                archive_id: aid,
                row_kind: 0x02,
                chunk_items: 1u64.to_le_bytes().to_vec(),
                columns: vec![(COL_FLAGS_SELF_REL, vec![0xDE, 0xAD, 0x00, 0x00, 0x04, 0x00, 0x00, 0x40])],
            }],
        };
        assert!(apply_archive_patch(1, &syn.main_buf, syn.extra_buf.as_deref(), &bad_self_rel).is_err());

        let bad_d07a_self_rel = ArchivePatch {
            redirects: Vec::new(),
            adds: vec![AddRule {
                archive_id: aid,
                row_kind: 0x02,
                chunk_items: 1u64.to_le_bytes().to_vec(),
                columns: vec![(COL_D07A_SELF_REL, vec![0xDE, 0xAD, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00])],
            }],
        };
        assert!(apply_archive_patch(1, &syn.main_buf, syn.extra_buf.as_deref(), &bad_d07a_self_rel).is_err());

        // Fail closed when `redirect` is out of bounds.
        let bad_oob = ArchivePatch {
            redirects: vec![RedirectRule {
                archive_id: aid,
                record_at: 0x00FF_0000,
                chunk_row_at: syn.chk_offsets[0] - RPF9_HEADER_SIZE as u32,
                record: vec![0u8; 20],
                row_kind: 0x02,
                chunk_items: 1u64.to_le_bytes().to_vec(),
            }],
            adds: Vec::new(),
        };
        assert!(apply_archive_patch(1, &syn.main_buf, syn.extra_buf.as_deref(), &bad_oob).is_err());

        // Valid mode 1 split-buffer add succeeds and preserves extra_buf cleanly!
        let good = ArchivePatch {
            redirects: Vec::new(),
            adds: vec![AddRule {
                archive_id: aid,
                row_kind: 0x02,
                chunk_items: 0x5555_6666_7777_8888u64.to_le_bytes().to_vec(),
                columns: vec![
                    (COL_NAME_HASH, 0xCAFE_BABEu64.to_le_bytes().to_vec()),
                    (COL_FLAGS_SELF_REL, existing_flags_cell),
                    (COL_RECORD_RESOURCE, vec![0x42u8; 20]),
                ],
            }],
        };
        let out = apply_archive_patch(1, &syn.main_buf, syn.extra_buf.as_deref(), &good).expect("mode 1 add succeeds");
        let eb = out.extra_buf.as_deref().expect("mode 1 returns rebuilt extra_buf");
        assert_eq!(retail_get_cell(1, &out.main_buf, Some(eb), 0x1111_2222_3333_4444, 3).unwrap(), &0xEE03u32.to_le_bytes()[..]);
        assert!(retail_get_cell(1, &out.main_buf, Some(eb), 0x1111_2222_3333_4444, 4).is_none());
        assert_eq!(
            retail_get_chunks(&out.main_buf, 4).unwrap(),
            (8, 0x02, &0x5555_6666_7777_8888u64.to_le_bytes()[..])
        );
    }

    /// Minimal self-contained PE32+ RVA -> file offset resolver for live retail `1.0.2.1` byte proofs.
    fn pe_rva_to_offset(raw: &[u8], rva: usize) -> Option<usize> {
        let pe_off = u32::from_le_bytes(raw.get(0x3C..0x40)?.try_into().ok()?) as usize;
        if raw.get(pe_off..pe_off + 4)? != b"PE\0\0" {
            return None;
        }
        let nsec = u16::from_le_bytes(raw.get(pe_off + 6..pe_off + 8)?.try_into().ok()?) as usize;
        let opt_sz = u16::from_le_bytes(raw.get(pe_off + 20..pe_off + 22)?.try_into().ok()?) as usize;
        let sec_tbl = pe_off + 24 + opt_sz;
        for i in 0..nsec {
            let s = raw.get(sec_tbl + i * 40..sec_tbl + (i + 1) * 40)?;
            let vsize = u32::from_le_bytes(s[8..12].try_into().ok()?) as usize;
            let vaddr = u32::from_le_bytes(s[12..16].try_into().ok()?) as usize;
            let raw_sz = u32::from_le_bytes(s[16..20].try_into().ok()?) as usize;
            let raw_ptr = u32::from_le_bytes(s[20..24].try_into().ok()?) as usize;
            let span = vsize.max(raw_sz);
            if rva >= vaddr && rva < vaddr + span {
                return Some(raw_ptr + (rva - vaddr));
            }
        }
        None
    }

    #[test]
    #[ignore]
    fn retail_pe_bytes_and_rpf9_headers_match_opensix_lite_proof() {
        let path = std::env::var_os("HUSTLER_TEST_PROGRAM").expect("HUSTLER_TEST_PROGRAM must be set for ignored PE proof");
        let raw = std::fs::read(&path).expect("read retail 1.0.2.1 PE");
        for (rva, expected, name) in [
            (RPF9_PARSE_TOC_RVA, &RPF9_PARSE_TOC_PREFIX[..], "Rpf9_ParseToc"),
            (RPF9_VERIFY_RVA, &RPF9_VERIFY_PREFIX[..], "Rpf9_Verify"),
            (TOC_ALLOC_RVA, &TOC_ALLOC_BYTES[..], "TocAlloc"),
            (GAME_FREE_RVA, &GAME_FREE_BYTES[..], "GameFree"),
            (MOUNT1_PARSE_CALL_RVA, &MOUNT1_PARSE_CALL_BYTES[..], "Mount1_ParseCall"),
            (MOUNT2_VERIFY_CALL_RVA, &MOUNT2_VERIFY_CALL_BYTES[..], "Mount2_VerifyCall"),
        ] {
            let off = pe_rva_to_offset(&raw, rva).unwrap_or_else(|| panic!("RVA {rva:#x} ({name}) not mapped"));
            assert_eq!(&raw[off..off + expected.len()], expected, "byte mismatch at {name} (+{rva:#x})");
        }
        // Also verify real retail `packs.rpf`, `common.rpf`, `levels.rpf` 64-byte headers & layout formulas!
        if let Some(dir) = Path::new(&path).parent() {
            for (rpf, expected_aid) in [
                ("packs.rpf", 0x7064_99BA_57FB_6798u64),
                ("common.rpf", 0x4913_EBCD_0D68_945Cu64),
                ("levels.rpf", 0x18A2_7AC6_E168_0E90u64),
            ] {
                let p = dir.join(rpf);
                if p.is_file() {
                    let mut f = std::fs::File::open(&p).expect("open retail rpf");
                    let mut hdr_bytes = [0u8; RPF9_HEADER_SIZE];
                    std::io::Read::read_exact(&mut f, &mut hdr_bytes).expect("read 64-byte RPF9 header");
                    let hdr = Rpf9Header::parse(&hdr_bytes).expect("parse retail RPF9 header");
                    assert_eq!(hdr.archive_id, expected_aid);
                    let layout = Rpf9MainLayout::compute(&hdr).expect("compute retail RPF9 layout");
                    assert!(layout.p_main_cdata < hdr.compact_toc_size as usize);
                    assert!(hdr.compact_toc_size < hdr.full_toc_size);
                }
            }
        }
    }
}
