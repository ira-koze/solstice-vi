//! `make-pack <the game's folder, or a created-shaders.bin> <render.pack> [--check] [--against <a ready pack>] [--threads n] [--amd | --rdna2 | --other] [--raw]`: makes the pack from
//! the game's files or collected containers. `--raw` makes the raw forms alone, for Ray Reconstruction (`render.raw.pack`). `--check` has each program looked at by Microsoft's validator (of the Windows SDK), `--against` says what a
//! ready pack has and ours has not (it is only looked at for its list).
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use darner_shader::emit::validator::Validator;
use darner_pack::{Card, has_raw, hash, make, make_raw, of_game, of_game_raw, program, set_card};

/// The containers of Darner's file: `VICPSHD1`, then each behind its length.
fn collected(data: &[u8]) -> Result<Vec<&[u8]>, String> {
    let mut rest = data.strip_prefix(b"VICPSHD1").ok_or("no file of collected programs")?;
    let mut out = Vec::new();
    while let Some((len, behind)) = rest.split_first_chunk::<4>() {
        let Some((one, behind)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize) else { break };
        out.push(one);
        rest = behind;
    }
    Ok(out)
}

/// The programs of a pack that the renderer looks for: hash, stage, form.
fn listed(path: &str) -> Result<BTreeSet<(u64, u8, u8)>, String> {
    use std::io::Read;
    let of = |e: std::io::Error| format!("{path}: {e}");
    let mut file = std::fs::File::open(path).map_err(of)?;
    let mut head = [0; 16];
    file.read_exact(&mut head).map_err(of)?;
    let mut list = vec![0; 56 * u32::from_le_bytes(head[8..12].try_into().expect("four")) as usize];
    file.read_exact(&mut list).map_err(of)?;
    Ok(list.chunks_exact(56).map(|e| (u64::from_le_bytes(e[..8].try_into().expect("eight")), e[8], e[9])).filter(|e| matches!(e.2, 0 | 2)).collect())
}

/// The validator of the Windows SDK: `dxil.dll`, or the compiler, which has had it inside since.
fn validator() -> Option<PathBuf> {
    Validator::default_path().or_else(|| {
        let kits = std::fs::read_dir(r"C:\Program Files (x86)\Windows Kits\10\bin").ok()?;
        kits.flatten().map(|v| v.path().join(r"x64\dxcompiler.dll")).filter(|p| p.is_file()).max()
    })
}

fn patch_pack(
    base_path: &str,
    out_path: &str,
    containers: &[(u64, Vec<u8>)],
    card: Card,
    check: bool,
) -> Result<(), String> {
    const ENTRY_LEN: usize = 56;
    let of_base = |e: std::io::Error| format!("{base_path}: {e}");
    let of_out = |e: std::io::Error| format!("{out_path}: {e}");
    set_card(card);
    let mut val = if check { Some(Validator::load(validator().as_deref())?) } else { None };

    let mut base = std::fs::File::open(base_path).map_err(of_base)?;
    let mut head = [0u8; 16];
    base.read_exact(&mut head).map_err(of_base)?;
    if &head[..8] != b"HUSTLER2" {
        return Err(format!("{base_path}: not a HUSTLER2 pack"));
    }
    let count = u32::from_le_bytes(head[8..12].try_into().expect("four")) as usize;
    let mut table = vec![0u8; count * ENTRY_LEN];
    base.read_exact(&mut table).map_err(of_base)?;
    drop(base);

    std::fs::copy(base_path, out_path).map_err(of_out)?;
    let mut out = std::fs::OpenOptions::new().read(true).write(true).open(out_path).map_err(of_out)?;
    let mut tail = out.seek(SeekFrom::End(0)).map_err(of_out)?;

    let mut patched = 0usize;
    for (h, container) in containers {
        for res in program(*h, container) {
            let m = res.map_err(|e| format!("{:016x} {:?}: {}", e.hash, e.stage, e.why))?;
            if let Some(v) = val.as_mut() {
                v.validate(&mut m.code.clone()).map_err(|why| format!("DXIL validation failed for {:016x} {:?}: {why}", m.hash, m.stage))?;
            }
            let stage_u8 = m.stage as u8;
            let row_idx = (0..count).find(|&i| {
                let r = &table[i * ENTRY_LEN..(i + 1) * ENTRY_LEN];
                u64::from_le_bytes(r[..8].try_into().unwrap()) == m.hash && r[8] == stage_u8 && r[9] == m.form
            });
            let Some(i) = row_idx else {
                eprintln!("  skip {:016x} stage={} form={} (not in base pack)", m.hash, stage_u8, m.form);
                continue;
            };
            let row = &mut table[i * ENTRY_LEN..(i + 1) * ENTRY_LEN];
            let old_code = u32::from_le_bytes(row[12..16].try_into().unwrap());
            let old_bind = u32::from_le_bytes(row[48..52].try_into().unwrap());
            out.write_all(&m.bindings).map_err(of_out)?;
            out.write_all(&m.code).map_err(of_out)?;
            let mut hasher = blake3::Hasher::new();
            hasher.update(&m.bindings).update(&m.code);
            let digest = hasher.finalize();
            row[12..16].copy_from_slice(&(m.code.len() as u32).to_le_bytes());
            row[16..24].copy_from_slice(&tail.to_le_bytes());
            row[24..48].copy_from_slice(&digest.as_bytes()[..24]);
            row[48..52].copy_from_slice(&(m.bindings.len() as u32).to_le_bytes());
            tail += (m.bindings.len() + m.code.len()) as u64;
            patched += 1;
            println!(
                "  patched {:016x} stage={} ours={} bind {}->{} code {}->{} ({:+})",
                m.hash,
                stage_u8,
                m.ours,
                old_bind,
                m.bindings.len(),
                old_code,
                m.code.len(),
                m.code.len() as i64 - old_code as i64
            );
        }
    }
    out.seek(SeekFrom::Start(16)).map_err(of_out)?;
    out.write_all(&table).map_err(of_out)?;
    out.sync_all().map_err(of_out)?;
    println!("Patched {patched} shader entries into {out_path} (validated={check})");
    Ok(())
}

fn run() -> Result<(), String> {
    let (mut files, mut check, mut against, mut threads) = (Vec::new(), false, None, std::thread::available_parallelism().map_or(4, |n| n.get()));
    let mut raw = false;
    let mut patch_base: Option<String> = None;
    let mut patch_hashes: HashSet<u64> = HashSet::new();
    let mut card = Card { nvidia: true, amd: false, rdna2: false, lanes: 32 };
    let mut arguments = std::env::args().skip(1);
    while let Some(a) = arguments.next() {
        match a.as_str() {
            "--check" => check = true,
            "--raw" => raw = true,
            "--against" => against = arguments.next(),
            "--patch" => patch_base = arguments.next(),
            "--hashes" => {
                let raw_list = arguments.next().ok_or("--hashes wants comma-separated hex hashes")?;
                for item in raw_list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    let h = u64::from_str_radix(item.trim_start_matches("0x"), 16)
                        .map_err(|_| format!("invalid hex hash: {item}"))?;
                    patch_hashes.insert(h);
                }
            }
            "--threads" => threads = arguments.next().and_then(|n| n.parse().ok()).ok_or("--threads wants a number")?,
            "--amd" => card = Card { nvidia: false, amd: true, rdna2: false, lanes: 64 },
            "--rdna2" => card = Card { nvidia: false, amd: true, rdna2: true, lanes: 64 },
            "--other" => card = Card { nvidia: false, amd: false, rdna2: false, lanes: 32 },
            _ => files.push(a),
        }
    }
    let [from, to] = &files[..] else { return Err("make-pack <created-shaders.bin> <render.pack> [--check] [--against <pack>] [--patch <base.pack> --hashes <hex,...>] [--threads n] [--amd | --rdna2 | --other] [--raw]".to_owned()) };
    let of = |e: std::io::Error| format!("{from}: {e}");
    let mut containers: Vec<(u64, Vec<u8>)> = if std::path::Path::new(from).is_dir() {
        if raw { of_game_raw(from.as_ref(), threads) } else { of_game(from.as_ref(), threads) }.map_err(of)?
    } else {
        collected(&std::fs::read(from).map_err(of)?)?.into_iter().map(|c| (hash(c), c.to_vec())).filter(|c| !raw || has_raw(c.0)).collect()
    };
    if let Some(base) = patch_base {
        if patch_hashes.is_empty() {
            return Err("--patch requires --hashes <hex,...>".to_owned());
        }
        let mut seen = HashSet::new();
        containers.retain(|(h, _)| patch_hashes.contains(h) && seen.insert(*h));
        println!("Found {}/{} requested containers in {from}", containers.len(), patch_hashes.len());
        return patch_pack(&base, to, &containers, card, check);
    }
    // (One each: a validator takes one program at a time.)
    let validators: Vec<Mutex<Validator>> = if check { (0..threads).map(|_| Validator::load(validator().as_deref()).map(Mutex::new)).collect::<Result<_, _>>()? } else { Vec::new() };
    let turn = AtomicUsize::new(0);
    let refused = Mutex::new(Vec::new());
    std::panic::set_hook(Box::new(|_| {}));
    let began = Instant::now();
    let (out, work) = (std::path::Path::new(to), std::path::PathBuf::from(format!("{to}.work")));
    std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    let said = std::cell::Cell::new(0);
    let went = if raw { make_raw } else { make }(
        &containers,
        card,
        &work,
        out,
        threads,
        &|m| {
            if check {
                let v = &validators[turn.fetch_add(1, Relaxed) % validators.len()];
                // (A copy: the validator writes its own digest into what it is shown.)
                if let Err(why) = v.lock().unwrap_or_else(|e| e.into_inner()).validate(&mut m.code.clone()) {
                    refused.lock().unwrap_or_else(|e| e.into_inner()).push((m.hash, m.stage, why));
                }
            }
            Ok(())
        },
        &|done, all| {
            if 10 * done / all.max(1) > said.replace(10 * done / all.max(1)) {
                eprintln!("{done} of {all}, {:.0} s", began.elapsed().as_secs_f64());
            }
        },
    )?;
    std::fs::remove_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    println!("{} containers in {:.0} s: quad {}, vertex {}, pixel {}, compute {}, mesh {} made ({} ours), {} joined, {} kept from before", containers.len(), began.elapsed().as_secs_f64(), went.made[0], went.made[1], went.made[2], went.made[3], went.made[4], went.ours, went.joined, went.kept);
    let mut why: BTreeMap<&str, usize> = BTreeMap::new();
    went.missing.iter().for_each(|m| *why.entry(&m.why).or_default() += 1);
    println!("{} not made", went.missing.len());
    why.iter().for_each(|(why, n)| println!("  {n}: {why}"));
    let refused = refused.into_inner().unwrap_or_else(|e| e.into_inner());
    if check {
        println!("{} refused by the validator", refused.len());
        let mut kinds: BTreeMap<String, (usize, String)> = BTreeMap::new();
        for (hash, stage, why) in &refused {
            let first = why.lines().find(|l| l.contains("error")).or(why.lines().next()).unwrap_or_default();
            let class: String = first.chars().filter(|c| !c.is_ascii_digit()).take(150).collect();
            kinds.entry(class).or_insert_with(|| (0, format!("{hash:016x} {stage:?}: {first}"))).0 += 1;
        }
        kinds.values().for_each(|(n, one)| println!("  {n}: such as {one}"));
    }
    if let Some(ready) = against {
        let (ready, made) = (listed(&ready)?, listed(to)?);
        let lacks: Vec<_> = ready.difference(&made).collect();
        println!("the ready pack has {}, ours {}; {} of the ready one's are not in ours, {} of ours not in the ready one", ready.len(), made.len(), lacks.len(), made.difference(&ready).count());
        for form in [0, 2] {
            println!("  form {form}: {:?}", (0..5).map(|s| lacks.iter().filter(|l| l.1 == s && l.2 == form).count()).collect::<Vec<_>>());
        }
        lacks.iter().filter(|l| l.2 == 0).take(40).for_each(|l| println!("  {:016x} stage {}", l.0, l.1));
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}
