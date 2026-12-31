[Solstice VI](README.md) / Roadmap

# Roadmap

**[Latest release](https://github.com/ira-koze/solstice-vi/releases/latest)** · [Setup guide](docs/SETUP.md) · [Architecture](docs/ARCHITECTURE.md) · [Credits](CREDITS.md)

## Available in v0.34.0 (Wave 34)

Every engine patch, shader compiler pass, WDDM memory guard, and desktop studio module in `v0.34.0` is backed by automated Rust/Python unit tests (`350+` Rust/GPU/TrueKeys/Studio tests + retail `1.0.2.1` PE byte-for-byte RVA verification) and live RX 6950 XT + Ryzen 7 7800X3D hardware runs.

| Subsystem | Status in v0.34.0 |
| --- | --- |
| **AMD Radeon WDDM Scratch Residency (`render/drivers_own.rs`)** | Active automatically on native Windows AMD GPUs (`MAXIMUM` priority); stops 20–40× PCIe shader-spill slowdowns |
| **Off-Thread VRAM Heap Freeing (`render/slow.rs` `pc-frees`)** | Active (`On::Freeing` + F3 `FRE` timing); moves WDDM heap drops off frame-waiting threads |
| **Windows `MEM_WRITE_WATCH` Dirty Uploads (`render/cached.rs`)** | Active on native Windows; coalesces dirty 4 KiB page runs for lasting frame data uploads |
| **High-Speed Texture Sharpness (`engine/at_speed.rs`)** | Active (`+0x04FCAB52`); lifts console `> 100 km/h` mip-upgrade throttle |
| **Stable Local-Lamp Shadow Slots & Edge Occlusion (`lamp_maps.rs`, `by_a_hair.rs`)** | Active; eliminates ~700 shadow-slot swaps / 2 min and FSR/DLSS occlusion-jitter shadow blinks |
| **BC1/3/5/7 Block-Packer Barriers (`render/recorder.rs`)** | Active (`waits_for_blocks`); fixes corrupted/colored ground & tattoo tiles |
| **Listener UAF Guard & Modded Vehicle Recovery (`listeners.rs`, `vehicle_items.rs`)** | Active; fixes ~20-min listener-detach UAF crashes & 7 null-page vehicle-item reads |
| **4-Way Lighting Split, `JOB_LOOK=0` & Zen 1–4 Fixes (`split.rs`, `spins.rs`, `masked_stores.rs`)** | Active by default (`PopCredit::InheritInitial`, `262k` release lists, `4×` job & object rooms) |
| **Solstice Studio, WebView2 Launcher & In-Game F1/F3/F4/F11** | Shipped (`Solstice-Launcher.exe`, 34-mod Forge, ViceRPF add-on manager, `scripts/capture-showcase.ps1`) |

## Next up (Wave 35 candidates)

- **Small-lamp FSR bloom stabilization (`steady_glow`):** Prevent thin specular/small-lamp sub-pixel bloom pulsing on FSR upscaling passes.
- **256-byte frame-ring overwrite guard (`reuse.rs`) & thin lighting worker (`thin.rs`):** Protect small transient constant-buffer rings under peak bursts and reduce lighting thread overhead.
- **Dual-CCD X3D V-Cache affinity (`cpus.rs`):** Pin simulation/render threads cleanly to the 3D V-Cache CCD on dual-CCD Ryzen 9 X3D chips (7950X3D / 9950X3D).
- **Tiled fullscreen ray/resolve compute passes & `ExecuteIndirect` mesh multidraw expansion:** Push native GPU busy time even lower on heavy RT scenes without compromising lighting or reflections.

## What needs community testing & feedback

We published Solstice VI so players and contributors across different hardware configurations can test it and tell us what breaks or can be pushed further:

- **Broader GPU matrix:** Live FPS, 1% lows, VRAM headroom, and F11 burst checks on **AMD RDNA 2/3/4 (RX 6000/7000/9000)**, **NVIDIA RTX 30/40/50** (DLSS 4/5 + Ray Reconstruction + Frame Warp), and **Intel Arc**.
- **Broader CPU matrix:** Measuring 4-way lighting split + `JOB_LOOK=0` scaling on **6-core (e.g. Ryzen 5 5600 / i5-12400)**, **8-core**, and **12–16+ core** CPUs in dense downtown driving and combat scenes.
- **In-game showcase captures:** Use `scripts/capture-showcase.ps1` with F11 bursts or screenshots of dense Vice City gameplay, F1 Control Center, F3 HUD, and F4 Trainer.
- **Linux / Proton / Wine testing:** Verifying native DLL stability and heap retention under Proton/Wine & Mesa RADV.

Have numbers or feedback? Open a [Benchmark & Feedback report](https://github.com/ira-koze/solstice-vi/issues/new?template=benchmark_report.yml) or [Bug Report](https://github.com/ira-koze/solstice-vi/issues/new?template=bug_report.yml).

## Wave history

Solstice VI groups major engineering milestones into **waves**. Expand any milestone below for the engineering record.

<details>
<summary><strong>Waves 31–34 · Radeon WDDM Scratch Lock, MEM_WRITE_WATCH, Anti-Flicker Shadows, 4-Way Lighting Split & Solstice Rebrand</strong></summary>

- **Wave 34 (v0.34.0):** Landed 9 verified community breakthroughs: AMD Radeon private driver scratch WDDM `MAXIMUM` priority lock (`render/drivers_own.rs`), off-thread `pc-frees` VRAM heap release (`render/slow.rs` + F3 `FRE`), Windows `MEM_WRITE_WATCH` hardware dirty-page uploads (`render/cached.rs`, `space.rs`, `turns.rs`), high-speed `> 100 km/h` texture-mip throttle lift (`engine/at_speed.rs`), stable local-lamp shadow-map atlas slots (`engine/lamp_maps.rs`), distance-scaled CPU occlusion edge-margin anti-blink (`engine/by_a_hair.rs`), BC1/3/5/7 GPU block-packer barriers (`render/recorder.rs`), concurrent listener-removal UAF lock (`engine/listeners.rs`), and 7-site VEH modded vehicle-items null recovery (`darner-loader/src/vehicle_items.rs`). Added Solstice Studio UI preview & `scripts/capture-showcase.ps1`.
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
