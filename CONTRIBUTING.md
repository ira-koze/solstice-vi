# Contributing to Solstice VI

Thank you for helping push Solstice VI forward! Whether you are profiling a GPU bottleneck, testing on NVIDIA/AMD/Intel hardware, fixing a visual edge case, or polishing Solstice Studio's UI, these rules keep every change clean, bisect-friendly, and safe across platforms.

## Pull request rules

1. **Keep PRs focused.** One PR = one clear bug fix, optimization, or feature. Split unrelated refactors so regressions stay easy to bisect.
2. **Never break other GPU vendors or platforms.** Gate AMD-only workarounds behind `is_amd()`, Zen-specific CPU patches behind CPUID vendor/family checks, and Wine/Proton workarounds behind `on_wine()`.
3. **State shader & pipeline cache impact honestly.** Changes to `crates/darner-shader/` or `shaders/` can invalidate cached packs or PSOs — state `NONE`, `PARTIAL`, or `FULL` clearly in the PR template.
4. **Add tests and report real hardware honestly.** Write a unit or regression test that fails without your fix, run the relevant suites, and clearly state whether your change was tested in-game (listing GPU, CPU, driver, OS, and preset) or unit-tested only:
   ```powershell
   # Repo map & shader/pack checks
   cargo test -p darner-core --test repo_map
   cargo test -p darner-shader --lib
   cargo test -p darner-pack --lib

   # Native runtime unit tests
   Push-Location native
   cargo test -p darner-pc --lib -- --test-threads=1
   Pop-Location

   # Solstice Launcher & Solstice Studio tests
   Push-Location apps\solstice-launcher
   cargo test
   Pop-Location
   python -m unittest discover -s apps\solstice-studio\tests -v
   ```
5. **Respect `blobs.rs` PSO scoping.** Native Windows PSO blobs must remain scoped by adapter, driver version, and PIX mode.
6. **Zero copyrighted files, binaries, or personal paths.** Never commit `.exe`, `.dll`, `.pdb`, `.rpf`, `render.pack`, game assets, keys, saves, or hardcoded local drive paths (`C:\Users\...`, `W:\...`). Use environment variables (`SOLSTICE_*` / `DARNER_*`) for optional local test fixtures.
7. **Keep `MAP.md` current.** Adding, moving, or removing a crate, app, tool, top-level `.md`, or `docs/*.md` file requires updating [MAP.md](MAP.md) in the same PR (`crates/darner-core/tests/repo_map.rs` enforces it).
8. **Preserve license & upstream credits.** All contributions are licensed under **GPL-3.0-or-later** ([LICENSE](LICENSE)). Any ported idea, address, or patch from another open-source project must be credited in [NOTICE.md](NOTICE.md) and [CREDITS.md](CREDITS.md) (keeping GPL-3.0 §7(b) attribution notices intact).

## High-impact ways to help right now

- **Submit hardware benchmarks** using the [Benchmark & Feedback template](https://github.com/ira-koze/solstice-vi/issues/new?template=benchmark_report.yml) (especially RDNA 3/4, RTX 30/40/50, and 6–16 core CPUs).
- **Capture F11 visual forensics bursts** (`burst.json` + `jumpiness_heatmap.png`) whenever you spot shadow swimming, reflection glitches, LOD pop, or FG ghosting.
- **Test PRs and releases** and comment with `play.log` metrics (`FPS`, `1% low`, GPU/CPU ms, VRAM).
