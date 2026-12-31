## Summary
<!-- Briefly explain what this PR fixes or improves and link any related issue(s), e.g. Fixes #<n> -->

## Motivation & Root Cause
<!-- For bug fixes: exact code path, D3D12/shader rule, or timing bottleneck. For features: concrete user benefit. -->

## Shader / Pipeline Cache Impact
- [ ] **NONE** — no change to shader pack or pipeline cache keys
- [ ] **PARTIAL** — scoped shader/rule change (programs affected: `...`)
- [ ] **FULL** — core translator (`crates/darner-shader/`) or `CONVERTER` bump

## Before / After Evidence (Required for perf / shader / GPU PRs)
- **Measured impact:** *(FPS, 1% low, GPU/CPU ms, VRAM delta, or DXIL byte delta)*
- **Vendor / platform scope:** *(Windows AMD / Windows NVIDIA / Windows Intel / Linux-Proton)*

## Testing & Verification
- [ ] Regression / unit tests added and passing
- [ ] `cargo test -p darner-core --test repo_map` passes (`MAP.md` updated if needed)
- [ ] Relevant `cargo test` and `python -m unittest discover -s apps/solstice-studio/tests -v` pass
- [ ] Tested on hardware: *(GPU, CPU, driver, OS, preset — or explicitly state "unit-tested only")*

## Hygiene Checklist
- [ ] Focused on one clear fix or feature
- [ ] AMD/Zen/Wine workarounds properly gated (`is_amd()`, CPUID check, `on_wine()`)
- [ ] No binaries (`.exe`, `.dll`, `.pdb`), copyrighted game assets, personal paths, or secrets
- [ ] Upstream credits & licenses preserved in `NOTICE.md` / `CREDITS.md` (GPL-3.0-or-later)
