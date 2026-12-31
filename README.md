<h1><a href="https://github.com/ira-koze/solstice-vi/releases/latest"><picture><source media="(max-width: 600px)" srcset="docs/images/cover-small.jpg"><img src="docs/images/cover.jpg" width="100%" alt="Solstice VI — Open-Source Native DirectX 12 Runtime, AMD RDNA 2 &amp; Zen 4 Optimizations, and Solstice Studio"></picture></a></h1>

<p align="center">
  <a href="https://github.com/ira-koze/solstice-vi/releases/latest"><strong>Download</strong></a> &nbsp;·&nbsp;
  <a href="docs/SETUP.md"><strong>Setup</strong></a> &nbsp;·&nbsp;
  <a href="#solstice-studio"><strong>Studio</strong></a> &nbsp;·&nbsp;
  <a href="#choose-a-preset"><strong>Presets</strong></a> &nbsp;·&nbsp;
  <a href="#showcase--benchmarks"><strong>Benchmarks</strong></a> &nbsp;·&nbsp;
  <a href="docs/ARCHITECTURE.md"><strong>Architecture</strong></a> &nbsp;·&nbsp;
  <a href="ROADMAP.md"><strong>Roadmap</strong></a> &nbsp;·&nbsp;
  <a href="CREDITS.md"><strong>Credits</strong></a>
</p>

Run your own copy of the Xbox Series title natively on Windows with a **direct DirectX 12 renderer**, **4-way parallel lighting & zero spin-poll CPU scheduling**, **AMD Radeon WDDM scratch residency & Zen 4 optimizations**, and the **Solstice Studio** desktop launcher and Mod Forge. Solstice VI is free and open source under GPL-3.0.

**For Windows 10/11 x64 with a DirectX 12 GPU and Resizable BAR / AMD SAM enabled.** You supply your own Xbox Series title files (`game_scarlett_master.exe` and archives).

> [!WARNING]
> **This repository contains no copyrighted game files, archives, shaders, keys, or saves.** Solstice VI is an independent open-source project built on [Darner](https://git.gtahub.st/TrustNo1/Darner) and [Hustler](https://git.gtahub.st/skodar/CoinTosser), and is not affiliated with or endorsed by the title's developer or publisher. Use at your own risk. [Safety & security](SECURITY.md)

## Quick start

1. **[Download the latest release](https://github.com/ira-koze/solstice-vi/releases/latest)** (`Solstice-VI-v0.34.0-win64.zip`) and extract it to a short folder path (for example `D:\Solstice-VI`).
2. **Fetch redistributable GPU SDKs and point to your game folder.** Run `darner.exe get-fsr` (AMD/universal FSR) or `darner.exe get-dlss` (NVIDIA DLSS), then set `SOLSTICE_GAME_DIR` (or create a local `solstice_paths.json`) pointing to the folder containing your supplied `game_scarlett_master.exe`.
3. **Open Solstice Studio.** Double-click `Solstice-Launcher.exe` (or `Launch-Solstice-Studio.cmd`), pick a preset, verify hardware readiness (`scripts/check-ready.ps1`), and click **PLAY**. First launch compiles a card-matched shader pack once so gameplay runs stutter-free.

[Full setup & build guide](docs/SETUP.md) · [Troubleshooting & crashes](docs/troubleshooting-and-crashes.md) · [Controls & input](docs/controls-and-input.md)

## Solstice Studio

<p align="center">
  <img src="docs/images/studio.jpg" width="100%" alt="Solstice Studio — Native WebView2 desktop launcher, preset picker, Auto-Tune, Mod Forge, and hardware diagnostics">
</p>

Solstice Studio (`Solstice-Launcher.exe` + zero-dependency Python 3.10+ loopback backend on `127.0.0.1`) gives you one-click preset switching, live VRAM budget previews, **Mod Forge** (34 indexed community mods), **ViceRPF** true add-on vehicle management (zero stock car replacement), **Saves Vault**, **Benchmark Lab**, and **Crash Doctor**.

## Choose a preset

| Preset | Target experience | Key defaults |
| --- | --- | --- |
| **Solstice Quality** | Balanced 1080p/1440p native crispness without frame-gen latency | FSR 4.1.2 Quality, RCAS 0.2, 16× AF, GI & Reflections Medium, RT Shadows Low, FG Off |
| **80fps No-FG** | High-framerate responsiveness with zero frame-gen ghosting | FSR 4.1.2 Balanced, full-res texture streaming boost, GI/Reflections Medium, FG Off |
| **Solstice Ultra RT** | Maximum ray-traced lighting and reflection fidelity | FSR 4.1.2 Ultra Quality, GI & Reflections High, RT Dir Medium / Local Low, FG Off |
| **FSR Frame Gen** | High-refresh FreeSync / G-Sync smoothness | FSR 4.1.2 Ultra Quality + FSR 3.1.6 2× Frame Gen (4-slot ring + MPO VRR tearing) |
| **Native AA** | Zero upscaling softness at native output resolution | FSR 4.1.2 Native AA (100% render scale), GI & Reflections High, FG Off |
| **Safe Bisect** | Minimal-surface diagnostic profile for isolating driver or visual bugs | Conservative shader/render toggles + DRED fault breadcrumbs enabled |

> Standard console profiles (`series-s`, `series-x`, `ps5-pro`) and all live settings remain editable in-game from **F1 (Control Center)** without restarting.

## What's inside (Wave 34)

| Area | Highlights |
| --- | --- |
| **AMD Radeon & Memory Residency** | Locks Radeon private driver shader-spill allocations at WDDM `MAXIMUM` priority (`drivers_own.rs`, eliminating 20–40× PCIe spill slowdowns), moves WDDM VRAM heap drops off frame-waiting threads (`pc-frees` + F3 `FRE` counter), and uses Windows `MEM_WRITE_WATCH` hardware dirty-page tracking (`cached.rs`) for faster lasting-data uploads. |
| **CPU & Threading** | 4-way parallel lighting split with dynamic LPT scheduling (`PopCredit::InheritInitial`), `JOB_LOOK=0` zero spin-poll on `<= 16`-thread CPUs, TTAS+`PAUSE` critical-section & MPMC queue spin fixes, Zen 1–4 `vpmaskmovd` masked-store replacements, and 262k GPU/draw release lists (`4×` job & object rooms). |
| **Visual Fidelity & Anti-Flicker** | Lifts the console `> 100 km/h` texture-mip throttle (`at_speed.rs`) so roads and buildings stay razor-sharp at highway speeds, stabilizes local-lamp shadow-map atlas slots across frames (`lamp_maps.rs`), adds distance-scaled CPU occlusion edge margins (`by_a_hair.rs`) to stop shadow blink on FSR/DLSS jitter, and inserts BC1/BC3/BC5/BC7 GPU block-packer barriers (`recorder.rs`). |
| **DirectX 12 & Upscaling** | Card-matched native DXIL shader pack (`CONVERTER=11`), Wave64 conformance (`PerUav` coherence, `FINITE_PRODUCTS`), 8-way sharded MRU PSO lookup + `AtomicPtr` fast-path, `ExecuteIndirect` mesh multidraw & batched BVH unpack, 16× AF embedded static samplers, FSR 4.1.2 + FSR 3.1.6 2× FG (`between_car` + MPO VRR `ALLOW_TEARING`), and NVIDIA DLSS / Ray Reconstruction / Frame Warp. |
| **Long-Session Stability** | Serializes concurrent listener detach vs target destruction (`listeners.rs`, fixing ~20-minute UAF crashes), adds 7-site VEH recovery for modded/add-on vehicles missing item tables (`vehicle_items.rs`), and preserves `fast_startup` in-memory `shaders.rpf`. |
| **In-Game Tools** | **F1** Control Center (12 locales), **F3** Telemetry & Frame-Pacing HUD (including `FRE` freeing-VRAM timing), **F4** Native Trainer (162-thumbnail Vehicle Showroom, 16-slot Garage, Weapons, Bookmarks, Criminal Profile), **F11** 12-Frame Visual Forensics Burst & Temporal Jumpiness Heatmap, and **TrueKeys** native KBM controls. |

## Showcase & Benchmarks

### Hardware reference (Wave 18 → Wave 34)

Verified on **AMD Radeon RX 6950 XT (16 GB, ReBAR/SAM On) + Ryzen 7 7800X3D + 32 GB DDR5, Windows 11**:

| Metric (Ultra RT, native D3D12) | Early Baseline (Wave 18) | Solstice VI (Wave 19–34) | Impact |
| --- | --- | --- | --- |
| Graphics GPU Busy Time | `25.62 ms` | `14.21 ms` | **−44.5% GPU frame time** |
| Root Signatures Compiled | `1,815` | `420` | **−76.9% root-sig bloat** |
| PSO Disk Load (`7,599` PSOs) | `11.77 s` | `5.99 s` | **2.0× faster startup** |
| Direct ReBAR / CPU Upload Copy | `60.3 GiB` / `5.27 s` | `7.6 GiB` / `0.97 s` + `MEM_WRITE_WATCH` | **−87% CPU memcpy + dirty-page upload** |
| Radeon WDDM Scratch Eviction | Lowest priority (20–40× stalls) | `D3DDDI_ALLOCATIONPRIORITY_MAXIMUM` | **Zero PCIe shader-spill cliffs** |

> **Have an RX 7000/9000, RTX 30/40/50, Intel Arc, or 6–16 core CPU?** Share your FPS, 1% lows, VRAM usage, and preset in the **[Benchmark & Feedback form](https://github.com/ira-koze/solstice-vi/issues/new?template=benchmark_report.yml)**.

### Capturing in-game screenshots for the gallery

Press **F11** in-game (to capture a 12-frame lossless burst + temporal jumpiness heatmap) or take a screenshot of the **F1 Control Center**, **F3 FPS/Telemetry HUD**, **F4 Native Trainer**, or **Vice City driving**, then run the included helper to strip metadata and export optimized gallery shots into `docs/images/screenshots/`:

```powershell
# Import latest F11 burst frame as docs/images/screenshots/gameplay-city.jpg
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\capture-showcase.ps1 -Slot gameplay-city

# Import any custom capture for F1 menu, F3 HUD, F4 trainer, or F11 heatmap
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\capture-showcase.ps1 -Slot f4-trainer -Source "D:\Captures\f4_trainer.png"
```

## Common questions

<details>
<summary>Do I need to build from source to try Solstice VI?</summary>

No. Download the ready-to-run Windows package from [Releases](https://github.com/ira-koze/solstice-vi/releases/latest), supply your own Xbox Series title directory, and run `darner.exe get-fsr` or `darner.exe get-dlss`. Building from source only requires Rust stable, Visual Studio 2022 C++ Build Tools, and the Windows 10/11 SDK (`dxc.exe`) — see [docs/SETUP.md](docs/SETUP.md#building-from-source).

</details>

<details>
<summary>Does Solstice VI work on both AMD and NVIDIA GPUs?</summary>

Yes. While many of Solstice VI's shader and WDDM residency waves were profiled heavily on AMD RDNA 2 (`RX 6950 XT`) and Ryzen Zen 4 (`7800X3D`), all AMD-specific lowering and WDDM scratch locks are cleanly vendor-gated (`is_amd()` / VendorId `0x1002`) so NVIDIA (DLSS, Ray Reconstruction, Reflex, Frame Warp) and Intel GPUs continue working on the same build.

</details>

<details>
<summary>Why does the first launch build a shader pack?</summary>

Solstice VI recompiles console shaders once into a card-matched local `native\render.pack` DXIL pack and pre-warms D3D12 pipelines (`render.pipelines`) for your exact GPU and driver version. Subsequent launches load cached pipelines in seconds instead of stuttering during gameplay.

</details>

<details>
<summary>How do I report a crash, visual bug, or FPS result?</summary>

Run `darner.exe zip-logs` (or press **F11** in-game to capture a 12-frame forensics burst + `burst.json` heatmap), review your logs to make sure no private paths are exposed, and open a [Bug Report](https://github.com/ira-koze/solstice-vi/issues/new?template=bug_report.yml) or [Benchmark & Feedback report](https://github.com/ira-koze/solstice-vi/issues/new?template=benchmark_report.yml).

</details>

## Project links

[GitHub](https://github.com/ira-koze/solstice-vi) · [GTAHub mirror](https://git.gtahub.st/lisanalgaib/solstice-vi) · [Solstice Studio source](apps/solstice-studio/) · [Native Launcher source](apps/solstice-launcher/) · [Roadmap](ROADMAP.md) · [Contributing](CONTRIBUTING.md) · [Get help](SUPPORT.md) · [Report a security issue](SECURITY.md#report-a-security-or-safety-issue)

[GPL-3.0](LICENSE) · [Upstream notices](NOTICE.md) · [Full credits](CREDITS.md) · [Support development on Ko-fi](https://ko-fi.com/hrntirakoze)
