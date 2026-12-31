use super::*;
use std::path::PathBuf;

/// A folder of a test's own, which goes with it.
pub(in crate::system) struct Folder(pub(in crate::system) PathBuf);
impl Folder {
    pub(in crate::system) fn new(name: &str) -> Folder {
        let folder = std::env::temp_dir().join(format!("hustler-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        Folder(folder)
    }

    /// Makes a file of these bytes and opens it as the engine does.
    pub(in crate::system) fn file(&self, name: &str, bytes: &[u8]) -> &'static GameFile {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        open_at(&path)
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(in crate::system) fn open_at(path: &Path) -> &'static GameFile {
    let there: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let name = format!("g:\\{}", path.file_name().unwrap().to_string_lossy());
    Box::leak(Box::new(GameFile::new(File::open(&there, &name).unwrap()).unwrap()))
}

/// The threads that read, for all tests.
pub(in crate::system) fn threads() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| reads::install(3, None).unwrap());
}

/// Bytes that are not alike.
pub(in crate::system) fn bytes(n: usize, seed: u32) -> Vec<u8> {
    let mut x = seed | 1;
    let next = || {
        x = x.wrapping_mul(0x9E37_79B1).rotate_left(13) ^ 0x5bd1_e995;
        (x >> 7) as u8
    };
    std::iter::repeat_with(next).take(n).collect()
}

/// A zlib stream that says these bytes as they are.
pub(in crate::system) fn stream(bytes: &[u8]) -> Vec<u8> {
    let mut all = vec![0x78, 0x01];
    let mut parts = bytes.chunks(0xFFFF).peekable();
    while let Some(part) = parts.next() {
        all.push(u8::from(parts.peek().is_none()));
        all.extend_from_slice(&(part.len() as u16).to_le_bytes());
        all.extend_from_slice(&(!(part.len() as u16)).to_le_bytes());
        all.extend_from_slice(part);
    }
    let (a, b) = bytes.iter().fold((1u32, 0u32), |(a, b), &byte| {
        let a = (a + u32::from(byte)) % 65521;
        (a, (b + a) % 65521)
    });
    all.extend_from_slice(&(b << 16 | a).to_be_bytes());
    all
}

/// A packed file of these blocks: each one's kind, and what it says.
pub(in crate::system) fn packed(blocks: &[(u64, Vec<u8>)]) -> Vec<u8> {
    let head = BEFORE + (blocks.len() + 1) * 8 + 16;
    let (mut place, mut first) = (head.next_multiple_of(STEP as usize), 0usize);
    let (mut words, mut data) = (Vec::new(), Vec::new());
    for (kind, says) in blocks {
        assert!(says.len().is_multiple_of(PART as usize));
        let stored = if *kind == 0 { says.clone() } else { stream(says) };
        let room = stored.len().next_multiple_of(STEP as usize);
        let unused = if *kind == 0 { 0 } else { (room - stored.len()) as u64 };
        words.push(place as u64 / STEP | kind << 26 | (first as u64 / PART) << 30 | unused << 52);
        data.resize(place, 0);
        data.extend_from_slice(&stored);
        place += room;
        first += says.len();
    }
    words.push(place as u64 / STEP | (first as u64 / PART) << 30);
    data.resize(place, 0);
    data[..4].copy_from_slice(PACKED);
    data[4..8].copy_from_slice(&(words.len() as u32).to_le_bytes());
    data[8..16].copy_from_slice(&(first as u64).to_le_bytes());
    for (i, word) in words.iter().enumerate() {
        data[BEFORE + i * 8..BEFORE + i * 8 + 8].copy_from_slice(&word.to_le_bytes());
    }
    let first_bytes = BEFORE + words.len() * 8;
    data[first_bytes..first_bytes + 16].copy_from_slice(b"behind its table");
    data
}

#[test]
fn a_path_goes_to_its_drive() {
    let drives = [Drive::new(b'g', Path::new(r"C:\a game")), Drive::new(b't', Path::new(r"D:\while\"))];
    let real = |path: &str| String::from_utf16(&real(&drives, &spelled(path))).unwrap();
    assert_eq!(real("g:/common/data.meta"), r"C:\a game\common\data.meta");
    assert_eq!(real(r"G:\one\two"), r"C:\a game\one\two");
    assert_eq!(real("G://settings/"), r"C:\a game\settings\");
    assert_eq!(real("xg:/xbs_splash.png"), r"C:\a game\xbs_splash.png");
    assert_eq!(real("g:"), r"C:\a game\");
    assert_eq!(real("/??/T:"), r"D:\while\");
    assert_eq!(real(r"\??\t:\x.tmp"), r"D:\while\x.tmp");
    assert_eq!(real("/?/T:"), r"D:\while\");
    assert_eq!(real(r"\\?\g:\x"), r"C:\a game\x");
    // What is on none of them stays as it is.
    assert_eq!(real("D:/LocalDumps"), r"D:\LocalDumps");
    assert_eq!(real("a name.txt"), "a name.txt");
    assert_eq!(real(""), "");
}

/// A file that is not packed is read as it is, in pieces if it is long, and not beyond its end.
#[test]
fn a_plain_file_is_read_anywhere() {
    threads();
    let folder = Folder::new("plain");
    let says = bytes(70_000, 7);
    let file = folder.file("Plain.DAT", &says);
    assert_eq!((file.bytes, &*file.file.name, &file.mark[..]), (70_000, "g:\\plain.dat", &says[..16]));
    assert!(file.time > 0 && file.table().is_empty());
    let mut out = vec![0; 30_001];
    read(file, 12_345, out.as_mut_ptr(), 30_001);
    assert_eq!(out, says[12_345..42_346]);
    assert_eq!(file.reads(0, 0, 70_000).unwrap().len(), 1);
    assert!(file.reads(1, 0, 70_000).is_none());
    assert!(file.reads(70_000, 0, 0).unwrap().is_empty());
}

/// Of a packed one, the bytes asked for come out of its blocks.
#[test]
fn a_packed_file_is_read_by_its_blocks() {
    threads();
    let folder = Folder::new("packed");
    let parts = [(0, bytes(8192, 1)), (8, bytes(12_288, 2)), (10, bytes(4096, 3)), (0, bytes(4096, 4)), (0, bytes(16_384, 5)), (8, bytes(131_072, 6))];
    let says: Vec<u8> = parts.iter().flat_map(|(_, says)| says.clone()).collect();
    let file = folder.file("packed.bin", &packed(&parts));
    assert_eq!((file.bytes, file.table().len(), &file.mark), (says.len() as u64, 7, b"behind its table"));
    let get = |at: usize, n: usize| {
        let mut out = vec![0xCC; n];
        read(file, at as u64, out.as_mut_ptr(), n as u32);
        out
    };
    assert_eq!(get(0, says.len()), says);
    // How it begins is what its first block says. (What stands behind its table is something else.)
    assert_eq!(get(0, 16), says[..16]);
    // One packed block, and two that are not with what is between them.
    assert_eq!(get(8192, 12_288), says[8192..20_480]);
    assert_eq!(get(100, 8092 + 12_288 + 4096 + 50), says[100..24_626]);
    assert_eq!(get(24_600, 5000), says[24_600..29_600]);
    let count = |at: u64, n: u64| file.reads(at, 0, n).map(|reads| reads.len());
    assert_eq!((count(0, says.len() as u64), count(8192, 12_288), count(24_600, 5000)), (Some(6), Some(1), Some(2)));
    // A packed one can only be had whole, and there is nothing behind the last one.
    assert_eq!((count(8192, 100), count(9000, 11_480), count(0, says.len() as u64 + 1)), (None, None, None));
}

#[test]
fn a_file_with_a_table_beyond_its_end_is_not_opened() {
    let folder = Folder::new("broken");
    let path = folder.0.join("broken.bin");
    let mut all = PACKED.to_vec();
    all.extend_from_slice(&1000u32.to_le_bytes());
    all.resize(600, 0);
    std::fs::write(&path, all).unwrap();
    let there: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    assert!(GameFile::new(File::open(&there, "").unwrap()).is_err());
}

/// Many files at once, by several threads: each one's place gets its file, and who waits is told once.
#[test]
fn many_files_are_opened_at_once() {
    let folder = Folder::new("many");
    for i in 0..6 {
        std::fs::write(folder.0.join(format!("{i}.x")), vec![i as u8; 100 + i]).unwrap();
    }
    let names: Vec<_> = (0..8).map(|i| std::ffi::CString::new(folder.0.join(format!("{i}.x")).to_str().unwrap()).unwrap()).collect();
    let paths: Vec<*const c_char> = names.iter().map(|name| name.as_ptr()).chain([std::ptr::null()]).collect();
    // SAFETY: an event of this test's.
    let done = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    let left = Left { parts: std::sync::atomic::AtomicU32::new(3 | 0x8000_0000), _0: 0, done };
    let mut files = [std::ptr::dangling::<GameFile>(); 9];
    let there = files.as_mut_ptr() as usize;
    std::thread::scope(|scope| {
        for (i, paths) in paths.chunks(3).enumerate() {
            let many = Many { _0: [0; 4], paths: paths.as_ptr(), count: 3, left: &left, first: i * 3, files: there as *mut _ };
            let many = &raw const many as usize;
            assert_eq!(scope.spawn(move || open_many(many as *const Many)).join().unwrap(), 1);
        }
    });
    assert_eq!(left.parts.load(Relaxed), 0x8000_0000);
    // SAFETY: the event, and files that were opened for good.
    unsafe {
        assert_eq!(windows_sys::Win32::System::Threading::WaitForSingleObject(done, 0), 0);
        for (i, file) in files.iter().enumerate() {
            assert_eq!(file.as_ref().map(|file| file.bytes), (i < 6).then_some(100 + i as u64), "{i}");
        }
        CloseHandle(done);
    }
}

/// Every file of the game's can be opened, and a block of every kind in it be read.
#[test]
#[ignore = "needs the game's folder (HUSTLER_TEST_GAME)"]
fn the_games_own_files_can_be_read() {
    threads();
    let mut folders = vec![PathBuf::from(std::env::var("HUSTLER_TEST_GAME").unwrap())];
    let (mut files, mut blocks, mut bytes) = (0, [0; 16], 0);
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap()) {
            if entry.file_type().unwrap().is_dir() {
                folders.push(entry.path());
                continue;
            }
            let file = open_at(&entry.path());
            files += 1;
            let table = file.table();
            let step = (table.len() / 150).max(1);
            for i in (0..table.len().saturating_sub(1)).step_by(step) {
                let block = Block::between(table[i], table[i + 1]);
                let mut out = vec![0; block.bytes as usize];
                let reads = file.reads(block.first, out.as_mut_ptr() as usize, block.bytes).unwrap();
                assert!(block.packing.is_some() && reads.len() == usize::from(block.bytes != 0), "{} block {i}: {block:?}", file.file.name);
                assert!(reads::now(reads), "{} block {i}: {block:?}", file.file.name);
                blocks[(table[i] >> 26 & 0xF) as usize] += 1;
                bytes += out.len();
            }
        }
    }
    println!("{files} files, blocks by kind {blocks:?}, {} MiB", bytes >> 20);
    assert!(files > 100 && blocks[8] > 1000 && blocks[1] > 100 && blocks[7] > 10);
}

/// What a mod's own `NtReadFile` found: how many reads, and how many of them had not ended when Windows answered.
static SEEN: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static WINDOWS_OWN: AtomicU64 = AtomicU64::new(0);
/// Reads of this many bytes are the test's.
const ODD: u32 = 40_961;

type NtRead = unsafe extern "system" fn(HANDLE, HANDLE, usize, usize, *mut [usize; 2], *mut u8, u32, *const i64, *const u32) -> i32;

/// As mods do it: changes what was read, if it is there.
unsafe extern "system" fn mods_own(
    file: HANDLE, event: HANDLE, apc: usize, with: usize, status: *mut [usize; 2], out: *mut u8, bytes: u32, at: *const i64, key: *const u32,
) -> i32 {
    // SAFETY: Windows' function, called as it was to be; `out` has what it says was read.
    unsafe {
        let own: NtRead = std::mem::transmute(WINDOWS_OWN.load(Relaxed) as usize);
        let answer = own(file, event, apc, with, status, out, bytes, at, key);
        if bytes == ODD {
            SEEN[0].fetch_add(1, Relaxed);
            if answer == 0 {
                out.write(!out.read());
            } else {
                SEEN[1].fetch_add(1, Relaxed);
            }
        }
        answer
    }
}

#[test]
fn a_mod_that_changes_what_is_read_sees_every_read_end() {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    let folder = Folder::new("mods-reads");
    let all = bytes(ODD as usize * 64, 77);
    let path = folder.0.join("a.bin");
    std::fs::write(&path, &all).unwrap();
    let there: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let file = File::open_for(&there, "g:\\a.bin", true).unwrap();
    let slot = crate::mods::file_reads::slot().expect("kernelbase.dll reads by NtReadFile");
    let put = |to: usize| {
        let mut was = 0;
        // SAFETY: one word of a library's import table, which no thread sees half written.
        unsafe {
            assert_ne!(VirtualProtect(slot.cast(), 8, PAGE_READWRITE, &mut was), 0);
            let old = (*slot.cast::<AtomicU64>()).swap(to as u64, Relaxed);
            VirtualProtect(slot.cast(), 8, was, &mut was);
            old as usize
        }
    };
    // SAFETY: a plain read of that word.
    WINDOWS_OWN.store(unsafe { slot.read() } as u64, Relaxed);
    let own = put(mods_own as *const () as usize);
    let right = std::thread::scope(|threads| {
        let readers: Vec<_> = (0..8usize)
            .map(|lane| {
                let (file, all) = (&file, &all);
                threads.spawn(move || {
                    (lane..64).step_by(8).all(|i| {
                        let (at, mut out) = (i * ODD as usize, vec![0; ODD as usize]);
                        file.read(at as u64, &mut out).unwrap();
                        out[0] == !all[at] && out[1..] == all[at + 1..at + ODD as usize]
                    })
                })
            })
            .collect();
        readers.into_iter().all(|reader| reader.join().unwrap())
    });
    put(own);
    assert!(right, "changed, each at its own place");
    assert_eq!([SEEN[0].load(Relaxed), SEEN[1].load(Relaxed)], [64, 0]);
    // Behind the end there is nothing, and a read over the end says so.
    assert_eq!(file.some(all.len() as u64, &mut [0; 8]).unwrap(), 0);
    assert_eq!(file.read(all.len() as u64 - 4, &mut [0; 8]).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    assert!((1..=8).contains(&file.at_once.as_ref().unwrap().lock().unwrap().len()));
}

#[test]
fn rpf9_virtual_override_redirects_hits_falls_through_misses_and_blocks_traversal() {
    let game = Folder::new("rpf9-game");
    let temp = Folder::new("rpf9-temp");
    let mods = Folder::new("rpf9-mods");
    let ovr = mods.0.join("override");
    std::fs::create_dir_all(ovr.join("data")).unwrap();

    // Create a retail RPF9 stub in `game`, a matching override in `mods/override`, and a sibling secret outside `override`.
    std::fs::write(game.0.join("common.rpf"), b"9FPR_RETAIL_BYTES").unwrap();
    std::fs::write(game.0.join("script.rpf"), b"9FPR_SCRIPT_RETAIL").unwrap();
    std::fs::write(ovr.join("common.rpf"), b"9FPR_OVERRIDE_BYTES").unwrap();
    std::fs::write(ovr.join("data").join("handling.meta"), b"<handling/>").unwrap();
    std::fs::write(mods.0.join("secret.rpf"), b"SECRET_OUTSIDE_OVERRIDE").unwrap();
    std::fs::write(temp.0.join("common.rpf"), b"TEMP_FILE").unwrap();

    let drives = [Drive::new(b'g', &game.0), Drive::new(b't', &temp.0)];

    // 1. Override HIT for g:\common.rpf and nested g:\data\handling.meta
    let (hit_w, hit_rel) = resolve_with_override(&drives, r"g:\common.rpf", Some(&ovr), true);
    let hit_str = String::from_utf16_lossy(&hit_w);
    assert_eq!(hit_rel.as_deref(), Some("common.rpf"));
    assert!(hit_str.eq_ignore_ascii_case(&ovr.join("common.rpf").to_string_lossy()), "{hit_str}");

    let (nested_w, nested_rel) = resolve_with_override(&drives, r"g:\data\handling.meta", Some(&ovr), true);
    assert_eq!(nested_rel.as_deref(), Some(r"data\handling.meta"));
    assert!(String::from_utf16_lossy(&nested_w).eq_ignore_ascii_case(&ovr.join("data").join("handling.meta").to_string_lossy()));

    // 2. Override MISS falls through cleanly to read-only game directory
    let (miss_w, miss_rel) = resolve_with_override(&drives, r"g:\script.rpf", Some(&ovr), true);
    assert!(miss_rel.is_none());
    assert!(String::from_utf16_lossy(&miss_w).eq_ignore_ascii_case(&game.0.join("script.rpf").to_string_lossy()));

    // 3. DARNER_MODS_OVERRIDE=0 disables override completely
    assert!(mods_override_enabled_for(None));
    assert!(mods_override_enabled_for(Some("1")));
    assert!(!mods_override_enabled_for(Some("0")));
    assert!(!mods_override_enabled_for(Some("off")));
    assert!(!mods_override_enabled_for(Some("FALSE")));
    let (off_w, off_rel) = resolve_with_override(&drives, r"g:\common.rpf", Some(&ovr), false);
    assert!(off_rel.is_none());
    assert!(String::from_utf16_lossy(&off_w).eq_ignore_ascii_case(&game.0.join("common.rpf").to_string_lossy()));

    // 4. Path traversal (`..`, `.`, drive colon, ADS) strictly rejected — never escapes `mods/override/`
    for evil in [r"g:\..\secret.rpf", r"g:\data\..\..\secret.rpf", r"g:\.\common.rpf", r"g:\common.rpf:stream"] {
        let (w, rel) = resolve_with_override(&drives, evil, Some(&ovr), true);
        assert!(rel.is_none(), "evil path must never match override: {evil}");
        assert!(!String::from_utf16_lossy(&w).to_ascii_lowercase().contains("override"), "{evil}");
    }

    // 5. Temporary drive `t:` is never redirected even if `common.rpf` exists in `mods/override/`
    let (t_w, t_rel) = resolve_with_override(&drives, r"t:\common.rpf", Some(&ovr), true);
    assert!(t_rel.is_none());
    assert!(String::from_utf16_lossy(&t_w).eq_ignore_ascii_case(&temp.0.join("common.rpf").to_string_lossy()));
}

#[test]
fn vicerpf_rpf_fallback_redirects_valid_archives_respects_override_priority_and_rejects_zero_rpf() {
    let game = Folder::new("vicerpf-game");
    let mods = Folder::new("vicerpf-mods");
    let ovr = mods.0.join("override");
    let rpf = mods.0.join("rpf");
    std::fs::create_dir_all(&ovr).unwrap();
    std::fs::create_dir_all(&rpf).unwrap();

    std::fs::write(game.0.join("common.rpf"), b"9FPR_STOCK_COMMON").unwrap();
    std::fs::write(game.0.join("script.rpf"), b"9FPR_STOCK_SCRIPT").unwrap();
    std::fs::write(game.0.join("empty.rpf"), b"9FPR_STOCK_EMPTY").unwrap();
    std::fs::write(game.0.join("zeroed.rpf"), b"9FPR_STOCK_ZEROED").unwrap();
    std::fs::write(ovr.join("common.rpf"), b"9FPR_OVERRIDE_COMMON").unwrap();
    std::fs::write(rpf.join("common.rpf"), b"9FPR_VICERPF_COMMON").unwrap();
    std::fs::write(rpf.join("script.rpf"), b"9FPR_VICERPF_SCRIPT").unwrap();
    std::fs::write(rpf.join("empty.rpf"), b"").unwrap();
    std::fs::write(rpf.join("zeroed.rpf"), [0u8; 64]).unwrap();
    std::fs::write(mods.0.join("secret.rpf"), b"9FPR_SECRET").unwrap();

    let drives = [Drive::new(b'g', &game.0)];

    // 1. `mods/override/` takes precedence over `mods/rpf/`.
    let (w_common, rel_common) = resolve_with_overrides(&drives, r"g:\common.rpf", Some(&ovr), Some(&rpf), true);
    assert_eq!(rel_common.as_deref(), Some("common.rpf"));
    assert!(String::from_utf16_lossy(&w_common).eq_ignore_ascii_case(&ovr.join("common.rpf").to_string_lossy()));

    // 2. `mods/rpf/` transparently serves valid rebuilt archives (`script.rpf`) not in `mods/override/`.
    let (w_script, rel_script) = resolve_with_overrides(&drives, r"g:\script.rpf", Some(&ovr), Some(&rpf), true);
    assert_eq!(rel_script.as_deref(), Some(r"rpf\script.rpf"));
    assert!(String::from_utf16_lossy(&w_script).eq_ignore_ascii_case(&rpf.join("script.rpf").to_string_lossy()));

    // 3. Empty or zero-header `.rpf` inside `mods/rpf/` is rejected and falls back cleanly to stock.
    for bad in ["empty.rpf", "zeroed.rpf"] {
        let (w_bad, rel_bad) = resolve_with_overrides(&drives, &format!(r"g:\{bad}"), Some(&ovr), Some(&rpf), true);
        assert!(rel_bad.is_none(), "{bad} must be rejected by non-zero RPF header guard");
        assert!(String::from_utf16_lossy(&w_bad).eq_ignore_ascii_case(&game.0.join(bad).to_string_lossy()));
    }

    // 4. Traversal blocked against `mods/rpf/` and `enabled = false` disables both roots.
    let (w_trav, rel_trav) = resolve_with_overrides(&drives, r"g:\..\secret.rpf", Some(&ovr), Some(&rpf), true);
    assert!(rel_trav.is_none());
    assert!(!String::from_utf16_lossy(&w_trav).to_ascii_lowercase().contains(r"\rpf\"));

    let (w_off, rel_off) = resolve_with_overrides(&drives, r"g:\script.rpf", Some(&ovr), Some(&rpf), false);
    assert!(rel_off.is_none());
    assert!(String::from_utf16_lossy(&w_off).eq_ignore_ascii_case(&game.0.join("script.rpf").to_string_lossy()));
}

fn make_o6meta(base_size: u64, tail_start: u64, tail_size: u64, base_hdr64: &[u8; 64]) -> Vec<u8> {
    let mut b = vec![0u8; opensix_vfs::META_SIZE];
    b[0..8].copy_from_slice(opensix_vfs::MAGIC);
    b[8..16].copy_from_slice(&base_size.to_le_bytes());
    b[16..24].copy_from_slice(&134_396_069_460_000_000u64.to_le_bytes());
    b[24..32].copy_from_slice(&tail_start.to_le_bytes());
    b[32..40].copy_from_slice(&tail_size.to_le_bytes());
    b[104..168].copy_from_slice(base_hdr64);
    b
}

#[test]
fn opensix_o6lite1_stitches_pre_tail_straddling_and_post_tail_reads_and_fails_closed() {
    let dir = Folder::new("opensix-o6lite1");
    let game_dir = dir.0.join("game");
    let mods_dir = dir.0.join("mods");
    std::fs::create_dir_all(&game_dir).unwrap();
    std::fs::create_dir_all(&mods_dir).unwrap();

    // Base synthetic RPF9 archive (8192 bytes) + virtual tail starting at 7168 (4096 bytes) -> virtual 11264 bytes!
    let mut base_data = vec![0u8; 8192];
    base_data[0..4].copy_from_slice(b"9FPR");
    for (i, byte) in base_data[4..].iter_mut().enumerate() {
        *byte = ((i * 7 + 13) & 0xFF) as u8;
    }
    let tail_start: u64 = 7168;
    let tail_data: Vec<u8> = (0..4096usize).map(|i| ((i * 11 + 0xA5) & 0xFF) as u8).collect();
    let mut hdr64 = [0u8; 64];
    hdr64.copy_from_slice(&base_data[0..64]);

    let rpf_path = game_dir.join("packs.rpf");
    std::fs::write(&rpf_path, &base_data).unwrap();
    std::fs::write(mods_dir.join("packs.o6meta"), make_o6meta(base_data.len() as u64, tail_start, tail_data.len() as u64, &hdr64)).unwrap();
    std::fs::write(mods_dir.join("packs.o6tail"), &tail_data).unwrap();

    let rpf_wide: Vec<u16> = rpf_path.as_os_str().encode_wide().chain([0]).collect();
    let roots = vec![mods_dir.clone()];

    // 1. Valid O6LITE1 mount: virtual size = max(8192, 7168 + 4096) = 11264
    let f = File::open_with_opensix(&rpf_wide, r"g:\packs.rpf", &roots, true).unwrap();
    assert_eq!(f.bytes, 11264);

    // Pre-tail read (pure retail base)
    let mut buf_pre = vec![0u8; 256];
    f.read(128, &mut buf_pre).unwrap();
    assert_eq!(&buf_pre[..], &base_data[128..384]);

    // Straddling read across tail_start (7040..7296 = 128 B base + 128 B tail!)
    let mut buf_split = vec![0u8; 256];
    f.read(tail_start - 128, &mut buf_split).unwrap();
    assert_eq!(&buf_split[..128], &base_data[(tail_start as usize - 128)..(tail_start as usize)]);
    assert_eq!(&buf_split[128..], &tail_data[0..128]);

    // Pure post-tail read beyond original retail EOF (9000..9512 -> tail[1832..2344])
    let mut buf_post = vec![0u8; 512];
    f.read(9000, &mut buf_post).unwrap();
    assert_eq!(&buf_post[..], &tail_data[(9000 - tail_start as usize)..(9512 - tail_start as usize)]);

    // GameFile::reads sees full 11264 virtual size cleanly!
    let gf = GameFile::new(f).unwrap();
    assert_eq!(gf.bytes, 11264);
    assert!(gf.reads(9000, 0x1000, 512).is_some());

    // 2. DARNER_OPENSIX_VFS=0 disables tail mounting
    assert!(opensix_vfs::enabled_for(None));
    assert!(!opensix_vfs::enabled_for(Some("0")));
    let f_off = File::open_with_opensix(&rpf_wide, r"g:\packs.rpf", &roots, false).unwrap();
    assert_eq!(f_off.bytes, 8192);

    // 3. Mismatched base_rpf_size fails closed cleanly (never corrupts!)
    std::fs::write(mods_dir.join("packs.o6meta"), make_o6meta(9999, tail_start, tail_data.len() as u64, &hdr64)).unwrap();
    let f_bad_size = File::open_with_opensix(&rpf_wide, r"g:\packs.rpf", &roots, true).unwrap();
    assert_eq!(f_bad_size.bytes, 8192);

    // 4. Truncated .o6tail fails closed cleanly
    std::fs::write(mods_dir.join("packs.o6meta"), make_o6meta(base_data.len() as u64, tail_start, tail_data.len() as u64, &hdr64)).unwrap();
    std::fs::write(mods_dir.join("packs.o6tail"), &tail_data[..100]).unwrap();
    let f_short_tail = File::open_with_opensix(&rpf_wide, r"g:\packs.rpf", &roots, true).unwrap();
    assert_eq!(f_short_tail.bytes, 8192);

    // 5. Traversal console path never matches
    assert!(opensix_vfs::find_tail_pair(&roots, r"g:\..\packs.rpf").is_none());
}

#[test]
fn opensix_real_o6meta_samples_match_retail_rpf9_on_disk() {
    let (Some(sample_env), Some(retail_env)) = (
        std::env::var_os("SOLSTICE_TEST_OPENSIX_DIR"),
        std::env::var_os("SOLSTICE_TEST_GAME_DIR"),
    ) else {
        return;
    };
    let sample_dir = Path::new(&sample_env);
    let retail_dir = Path::new(&retail_env);
    if !sample_dir.is_dir() || !retail_dir.is_dir() {
        return;
    }
    for (stem, has_tail) in [("levels", false), ("packs", true)] {
        let meta_bytes = std::fs::read(sample_dir.join(format!("{stem}.o6meta"))).unwrap();
        let meta = opensix_vfs::O6LiteMeta::parse(&meta_bytes).unwrap();
        let rpf_path = retail_dir.join(format!("{stem}.rpf"));
        let rpf_meta = std::fs::metadata(&rpf_path).unwrap();
        let mut hdr = [0u8; 64];
        use std::io::Read as _;
        std::fs::File::open(&rpf_path).unwrap().read_exact(&mut hdr).unwrap();
        assert_eq!(meta.base_rpf_size, rpf_meta.len(), "{stem}.rpf exact base size");
        assert_eq!(&meta.base_header[..], &hdr[..], "{stem}.rpf exact 64-byte RPF9 fingerprint");
        if has_tail {
            let tail_len = std::fs::metadata(sample_dir.join(format!("{stem}.o6tail"))).unwrap().len();
            meta.validate_against(rpf_meta.len(), Some(&hdr), tail_len).unwrap();
            assert_eq!(meta.virtual_size(), meta.tail_start_offset + meta.tail_size);
        }
    }
}

#[test]
fn shaders_rpf_fast_startup_matcher_checks_exact_filename_case_insensitively() {
    assert!(is_shaders_rpf("shaders.rpf"));
    assert!(is_shaders_rpf(r"g:\shaders.rpf"));
    assert!(is_shaders_rpf(r"g:\common\SHADERS.RPF"));
    assert!(is_shaders_rpf("mods/rpf/shaders.rpf"));
    assert!(!is_shaders_rpf("other-shaders.rpf"));
    assert!(!is_shaders_rpf("shaders.rpf.bak"));
    assert!(!is_shaders_rpf("packs.rpf"));
}
