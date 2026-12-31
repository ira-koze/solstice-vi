//! Compiles our own HLSL (`shaders/replace` of Darner) for the programs we wrote ourselves, so that a player's PC needs no compiler.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[path = "../../apps/darner/build_support/dxc_path.rs"]
#[allow(dead_code, reason = "Darner's own build uses all of it")]
mod dxc_path;

fn dxc() -> PathBuf {
    let named = std::env::var_os("DXC").filter(|d| !d.is_empty());
    if let Some(named) = named.as_ref().filter(|n| !dxc_path::is_bare(n)) {
        return named.into();
    }
    let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let newest = std::fs::read_dir(kits).into_iter().flatten().flatten().map(|v| v.path().join(r"x64\dxc.exe")).filter(|p| p.is_file()).max();
    if let (None, Some(kit)) = (&named, newest) {
        return kit;
    }
    let name = named.unwrap_or_else(|| "dxc".into());
    let (path, ext) = (std::env::var_os("PATH").unwrap_or_default(), std::env::var("PATHEXT").unwrap_or_default());
    dxc_path::on_path(&name, &path, Some(ext.as_str()), Path::is_file).unwrap_or_else(|| name.into())
}

/// Of the program that says which pixels get a ray of the reflections, for its raw form (from VODKA, whose raw reflections are by Beer; GPL-3.0-or-later):
/// how likely one is stands against a pattern that moves with the frames, and in the raw form only what is certain gets one.
const RAW: (&str, &str, &str) = ("f0c91b4d2578f5bf.compute", "return max(t2, t1) > ign;", "return max(t2, t1) >= 1.0f;");

/// The forms a source of ours is compiled in.
struct Job<'a> {
    name: String,
    from: &'a Path,
    include: &'a Path,
    /// Optional second include directory (e.g. `shaders/replace` for `view_heap_layout.hlsli` in `shaders/native`).
    extra_include: Option<&'a Path>,
    /// Its views at registers.
    tabled: bool,
    raw: bool,
    /// Native replacement (`shaders/native`).
    native: bool,
    /// Optional extra `-D` preprocessor define (`-DLARP_SUN_BLOCK=1`, `-DDARNER_SHIFT_Z`).
    extra_define: Option<&'static str>,
}

fn main() {
    let shaders = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders");
    let root = shaders.join("replace");
    let native_dir = shaders.join("native");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let dxc = dxc();
    println!("cargo:rerun-if-changed={}", root.display());
    println!("cargo:rerun-if-changed={}", native_dir.display());
    println!("cargo:rerun-if-env-changed=DXC");
    // (`<hash>.<stage>.hlsl` alone: `.rooted.hlsl` is for lists behind root views, which this port has not.)
    let mut sources: Vec<(String, PathBuf)> = std::fs::read_dir(&root)
        .expect("shaders/replace")
        .flatten()
        .filter_map(|e| Some((e.file_name().to_str()?.strip_suffix(".hlsl")?.to_owned(), e.path())))
        .filter(|(name, _)| name.split('.').count() == 2)
        .collect();
    sources.sort();
    let mut native_sources: Vec<(String, PathBuf)> = if native_dir.is_dir() {
        std::fs::read_dir(&native_dir)
            .expect("shaders/native")
            .flatten()
            .filter_map(|e| Some((e.file_name().to_str()?.strip_suffix(".hlsl")?.to_owned(), e.path())))
            .filter(|(name, _)| name.split('.').count() == 2)
            .collect()
    } else {
        Vec::new()
    };
    native_sources.sort();
    // Each as it is (with `-DLARP_SUN_BLOCK=1` for sun-shadow kernels that support it, plus a
    // `.sun_block_off` variant without the define for `DARNER_SUN_BLOCK=0` opt-out), and those
    // with a `.tabled` file with their views at registers too.
    let sun_block_sources: std::collections::HashSet<String> = sources
        .iter()
        .filter(|(_, from)| std::fs::read_to_string(from).is_ok_and(|t| t.contains("LARP_SUN_BLOCK")))
        .map(|(name, _)| name.clone())
        .collect();
    let mut jobs: Vec<Job> = sources
        .iter()
        .map(|(name, from)| Job {
            name: name.clone(),
            from,
            include: &root,
            extra_include: None,
            tabled: false,
            raw: false,
            native: false,
            extra_define: sun_block_sources.contains(name).then_some("-DLARP_SUN_BLOCK=1"),
        })
        .collect();
    jobs.extend(
        sources
            .iter()
            .filter(|(name, _)| sun_block_sources.contains(name))
            .map(|(name, from)| Job {
                name: format!("{name}.sun_block_off"),
                from,
                include: &root,
                extra_include: None,
                tabled: false,
                raw: false,
                native: false,
                extra_define: None,
            }),
    );
    jobs.extend(
        sources
            .iter()
            .filter(|(name, _)| root.join(format!("{name}.tabled")).is_file())
            .map(|(name, from)| Job {
                name: format!("{name}.tabled"),
                from,
                include: &root,
                extra_include: None,
                tabled: true,
                raw: false,
                native: false,
                extra_define: None,
            }),
    );
    let raw: Vec<Job> = jobs.iter().filter(|j| j.name.starts_with(RAW.0)).map(|j| Job { name: format!("{}.raw", j.name), raw: true, ..*j }).collect();
    assert!(!raw.is_empty(), "{} is not there for its raw form", RAW.0);
    jobs.extend(raw);
    for (name, from) in &native_sources {
        jobs.push(Job { name: format!("{name}.native-amd"), from, include: &native_dir, extra_include: Some(&root), tabled: false, raw: false, native: true, extra_define: None });
        jobs.push(Job { name: format!("{name}.native-nv"), from, include: &native_dir, extra_include: Some(&root), tabled: false, raw: false, native: true, extra_define: Some("-DDARNER_SHIFT_Z") });
    }
    let (next, failed) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while let Some(Job { name, from, include, extra_include, tabled, raw, native, extra_define }) = jobs.get(next.fetch_add(1, Relaxed)) {
                    let profile = match name.split('.').nth(1).expect("two parts") {
                        "compute" => "cs_6_6",
                        "pixel" => "ps_6_6",
                        "vertex" => "vs_6_6",
                        "mesh" => "ms_6_6",
                        other => panic!("{name}: stage {other}"),
                    };
                    let to = out.join(format!("{name}.dxil"));
                    let source = if *native {
                        from.to_path_buf()
                    } else {
                        // (What Darner's ray programs count for its log: nobody binds a place for that here.)
                        let text = std::fs::read_to_string(from).expect("a source");
                        let kept: String = text.lines().filter(|l| !l.trim_start().starts_with("rt_counts.") && !l.contains("rt_counts : register(u252")).map(|l| l.to_owned() + "\n").collect();
                        let kept = if *raw {
                            assert_eq!(kept.matches(RAW.1).count(), 1, "{name}: the place of its raw form");
                            kept.replace(RAW.1, RAW.2)
                        } else {
                            kept
                        };
                        let source = out.join(format!("{name}.hlsl"));
                        std::fs::write(&source, kept).expect("a source without its counts");
                        source
                    };
                    let mut cmd = Command::new(&dxc);
                    cmd.args(["-nologo", "-T", profile, "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect", "-Qstrip_debug", "-DDARNER_VIEW_HEAP_SIZE=1000000u"])
                        .args(tabled.then_some("-DDARNER_PACK_TABLES"))
                        .args(*extra_define)
                        .arg("-I")
                        .arg(include);
                    if let Some(inc) = extra_include {
                        cmd.arg("-I").arg(inc);
                    }
                    let run = cmd.arg(&source).arg("-Fo").arg(&to).output();
                    match run {
                        Ok(run) if run.status.success() => {}
                        Ok(run) => failed.lock().unwrap().push(format!("{name}: {}", String::from_utf8_lossy(&run.stderr))),
                        Err(e) => failed.lock().unwrap().push(format!("{}: {e}; name the compiler in DXC", dxc.display())),
                    }
                }
            });
        }
    });
    let failed = failed.into_inner().unwrap();
    assert!(failed.is_empty(), "our programs:\n{}", failed.join("\n"));
    let mut list = String::from("pub(crate) static OURS: &[Ours] = &[\n");
    for (name, _) in &sources {
        let (hash, stage) = name.split_once('.').expect("two parts");
        // (The form with its views at registers, where the program has one.)
        let tabled = match root.join(format!("{name}.tabled")).is_file() {
            true => format!("Some(include_bytes!({:?}))", out.join(format!("{name}.tabled.dxil"))),
            false => "None".to_owned(),
        };
        let text = |kind: &str| {
            let at = root.join(format!("{name}.{kind}"));
            if at.is_file() { format!("Some(include_str!({at:?}))") } else { "None".to_owned() }
        };
        let raw = |form: &str| match name == RAW.0 && out.join(format!("{name}{form}.dxil")).is_file() {
            true => format!("Some(include_bytes!({:?}))", out.join(format!("{name}{form}.dxil"))),
            false => "None".to_owned(),
        };
        let raw = format!("[{}, {}]", raw(".raw"), raw(".tabled.raw"));
        let sun_block_off = match sun_block_sources.contains(name) {
            true => format!("Some(include_bytes!({:?}))", out.join(format!("{name}.sun_block_off.dxil"))),
            false => "None".to_owned(),
        };
        let code = out.join(format!("{name}.dxil"));
        list += &format!(
            "Ours {{ hash: 0x{hash}, stage: {stage:?}, code: include_bytes!({code:?}), sun_block_off: {sun_block_off}, views: {}, interface: {}, cbvs: {}, srvs: {}, tsrvs: {}, tuavs: {}, tabled: {tabled}, raw: {raw}, registers: {} }},\n",
            text("views"),
            text("interface"),
            text("cbvs"),
            text("srvs"),
            text("tsrvs"),
            text("tuavs"),
            text("tabled"),
        );
    }
    list += "];\npub(crate) static NATIVE: &[Native] = &[\n";
    for (name, from) in &native_sources {
        let (hash, stage) = name.split_once('.').expect("two parts");
        let text = std::fs::read_to_string(from).expect("a native source");
        let binds_nv = text
            .lines()
            .find_map(|l| l.strip_prefix("// BINDS: "))
            .map(str::trim)
            .unwrap_or_else(|| panic!("{name}.hlsl: missing `// BINDS: <digest>`"));
        let binds_amd = text
            .lines()
            .find_map(|l| l.strip_prefix("// BINDS_AMD: "))
            .map(str::trim)
            .unwrap_or(binds_nv);
        let code_amd = out.join(format!("{name}.native-amd.dxil"));
        let code_nv = out.join(format!("{name}.native-nv.dxil"));
        list += &format!(
            "Native {{ hash: 0x{hash}, stage: {stage:?}, binds_amd: {binds_amd:?}, code_amd: include_bytes!({code_amd:?}), binds_nv: {binds_nv:?}, code_nv: include_bytes!({code_nv:?}) }},\n"
        );
    }
    list += "];\n";
    std::fs::write(out.join("ours.rs"), list).expect("the list of our programs");
}
