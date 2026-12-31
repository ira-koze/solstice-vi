[Solstice VI](README.md) / Roadmap

# Roadmap

**[Latest release](https://github.com/ira-koze/solstice-vi/releases/latest)** · [Setup guide](docs/SETUP.md) · [Architecture](docs/ARCHITECTURE.md) · [Credits](CREDITS.md)

## Available in v0.33.0 (Wave 33)

Every engine patch, shader compiler pass, and desktop studio module in `v0.33.0` is backed by automated Rust/Python unit tests (`342` Rust/GPU/TrueKeys/Studio tests + retail `1.0.2.1` PE byte verification) and live RX 6950 XT + Ryzen 7 7800X3D hardware runs.

| Subsystem | Status in v0.33.0 |
| --- | --- |
| **4-Way Lighting Split + Dynamic LPT (`engine/split.rs`)** | Active by default (`PopCredit::InheritInitial`); eliminates tail lighting stalls |
| **Zero Spin-Poll (`JOB_LOOK=0`) & TTAS+PAUSE Locks (`engine/spins.rs`)** | Active by default on `<= 16`-thread CPUs; TrueKeys `0xE9` detour-safe |
| **AMD Zen 1–4 Masked-Store Fix (`engine/masked_stores.rs`)** | Active automatically on AMD Family 23h/25h CPUs (`LAMPS` & `BATCHES`) |
| **Expanded Capacities (`release_lists`, `job_room`, `object_room`)** | Active (`262k` release list, `4×` job room, `3,000`/`60,000` object room) |
| **RDNA 2 Native Shader Pack (`CONVERTER=11`) & FSR 4.1.2 / 3.1.6 FG** | Verified on RX 6950 XT (`amd-64-rdna2`) with MPO VRR `ALLOW_TEARING` |
| **Solstice Studio & WebView2 Launcher** | Shipped (`Solstice-Launcher.exe` + zero-dep Python loopback backend + 34-mod Forge) |
| **In-Game F1 Control Center, F3 HUD, F4 Trainer & F11 Forensics** | Shipped across all 12 locales with live F11 12-frame jumpiness heatmaps |

## What needs community testing & feedback

We published Solstice VI on GitHub so players and contributors across different hardware configurations can test it and tell us what breaks or can be pushed further:

- **Broader GPU matrix:** Live FPS, 1% lows, VRAM headroom, and F11 burst checks on **AMD RDNA 3 (RX 7000)**, **RDNA 4 (RX 9000)**, **NVIDIA RTX 30/40/50** (DLSS 4/5 + Ray Reconstruction + Frame Warp), and **Intel Arc**.
- **Broader CPU matrix:** Measuring 4-way lighting split + `JOB_LOOK=0` scaling on **6-core (e.g. Ryzen 5 5600 / i5-12400)**, **8-core**, and **12–16+ core** CPUs in dense downtown driving and combat scenes.
- **Residual visual edge cases:** Catching any remaining shadow-cascade shimmer, distant LOD flicker, water/fish artifacts, or FG ghosting using `F11` bursts (`burst.json` + `jumpiness_heatmap.png`).
- **Mesh Multidraw & unclassified GPU buckets:** Increasing `ExecuteIndirect` mesh multidraw match rate and profiling remaining unclassified GPU time on heavy RT scenes.
- **Linux / Proton / Wine testing:** Verifying native DLL stability and heap retention under Proton/Wine & Mesa RADV.

Have numbers or feedback? Open a [Benchmark & Feedback report](https://github.com/ira-koze/solstice-vi/issues/new?template=benchmark_report.yml) or [Bug Report](https://github.com/ira-koze/solstice-vi/issues/new?template=bug_report.yml).

## Wave history

Solstice VI groups major engineering milestones into **waves**. Expand any milestone below for the engineering record.

<details>
<summary><strong>Waves 31–33 · 4-Way Lighting Split, Zen 4 Lock/Masked-Store Fixes, VRAM Relief & Solstice Rebrand</strong></summary>

- **Wave 33 (v0.33.0):** Ported 4-way Lighting Split + Dynamic LPT scheduler (`PopCredit::InheritInitial` in `engine/split.rs`), `JOB_LOOK=0` auto-disable on `<= 16`-thread CPUs (`jobs.rs`), TTAS+`PAUSE` critical-section & MPMC `QueuePop` spin fixes (`engine/spins.rs`, TrueKeys `0xE9` safe), AMD Zen 1–4 `masked_stores.rs` (`LAMPS` & `BATCHES`), `262k` `release_lists.rs`, `4×` `job_room.rs`, `object_room.rs`, and full user-facing Solstice VI branding across F1, all 12 locales, Solstice Studio, and `CREDITS.md`.
- **Wave 32:** VRAM idle trimming & texture-creation stall telemetry, GPU bucket profiling, and `DARNER_NO_PAUSE` / `SOLSTICE_NO_PAUSE` non-interactive readiness automation.
- **Wave 31:** VCRR `v0.7.6` full-res reflection grid guard, hoisted bind plan, Tequila `fast_startup` in-memory `shaders.rpf`, 16× AF embedded static samplers, and F4 Weapons Anywhere (`Fit::SwapRemove` / `SET_WEAPONS_ENABLED`) reliability fix.

</details>

<details>
<summary><strong>Waves 25–30 · Solstice Studio Desktop Suite, WebView2 Launcher, OpenSix VFS & True Add-On Vehicles</strong></summary>

- **Solstice Studio & Native Launcher (`apps/solstice-studio`, `apps/solstice-launcher`):** Built the native Win32 WebView2 desktop launcher (`Solstice-Launcher.exe`) and zero-dependency Python loopback backend with live VRAM budget preview, Mod Forge (34 community mods), RPF9 read-only inspector, ViceRPF true add-on vehicle manager (zero stock car replacement), Saves Vault, Benchmark Lab, and Crash Doctor.
- **OpenSix `O6LITE1` Zero-Copy VFS (`opensix_vfs.rs`, `opensix_lite.rs`):** Added verified virtual archive tails and in-memory TOC redirect/add patching without modifying retail `.rpf` files.
- **F4 Native Trainer & Showroom:** Added 162-thumbnail Vehicle Showroom, 16-slot persistent garage (`trainer_garage.ini`), teleporter bookmarks, Criminal Profile / Temper controls, and clean weapon spawning.

</details>

<details>
<summary><strong>Waves 18–24 · Mesh Multidraw, Batched BVH Unpack, FSR 3.1.6 FG Trilogy & F11 Visual Forensics</strong></summary>

- **Wave 19–24 GPU & Memory Leap:** Cut Ultra RT GPU busy time from `25.62 ms → 14.21 ms` (`-44.5%`), reduced root signatures `1,815 → 420` (`-76.9%`), halved 7,599-PSO disk load (`11.77 s → 5.99 s`), and enabled direct ReBAR uploads (`-87%` CPU memcpy).
- **FSR 3.1.6 FG Trilogy & VRR:** Integrated `between_car` slot isolation, 4-slot copy ring, 30-frame hitch recovery, and Water's MPO `ALLOW_TEARING` Independent Flip policy for smooth FreeSync / G-Sync frame pacing.
- **F11 Forensics Burst (`render/capture.rs`):** Added zero-idle-overhead 12-frame PNG capture + 32×36 temporal jumpiness heatmap (`jumpiness_heatmap.png`) + `burst.json` bisect snapshots.

</details>

<details>
<summary><strong>Waves 1–17 · Native D3D12 Pipeline, AMD RDNA 2 `CONVERTER=11`, Wave64 Conformance & TrueKeys KBM</strong></summary>

- **Native Shader Pack (`amd-64-rdna2`):** Built card-matched static DXIL compilation with `PerUav` coherence, `FINITE_PRODUCTS`, bounded scalar/CBV reads, double-pane glass normal unification (`panes`), `559d` shadow LDS barrier fixes, and `dxil.dll` validation sweeps.
- **Stability & Input:** Integrated TrueKeys native KBM (`truekeys.ini`), WDDM eviction recovery, `DIRECT_QUEUE_COMMON` (`rest_near`), hair shadow & water transmission safeguards, and live F1 bisect toggles.

</details>
