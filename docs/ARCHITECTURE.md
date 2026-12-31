[Solstice VI](../README.md) / Architecture

# Architecture Overview

Solstice VI combines a direct Xbox-to-Windows DirectX 12 native runtime (`native/`), a static console-to-DXIL shader pack compiler (`crates/darner-shader`, `crates/darner-pack`), and a local desktop management suite (`apps/solstice-studio`, `apps/solstice-launcher`).

## Workspace layout

| Path | Role |
| --- | --- |
| `apps/darner/` | Front-end CLI (`run`, `native-card`, `native-make`, `get-fsr`, `get-dlss`, `zip-logs`), Agility SDK unpacker, and preload UI. |
| `apps/solstice-launcher/` | Lightweight Rust + Win32 WebView2 native window wrapper (`Solstice-Launcher.exe`) with strict 5-folder Explorer allowlist and loopback token handoff. |
| `apps/solstice-studio/` | Zero-dependency Python 3.10+ loopback server (`127.0.0.1:17660`) and dark hardware-editorial web UI for presets, VRAM budgeting, 34-mod Forge, ViceRPF add-on manager, Saves Vault, Benchmark Lab, and Crash Doctor. |
| `crates/darner-shader/` | Console AMD RDNA 2 / DXBC-to-DXIL translator & bitcode optimizer (`CONVERTER=11`, Wave64 conformance, `FINITE_PRODUCTS`, `PerUav` coherence, `WAVE10_OPT`, `DARNER_UNIFIED_BINDLESS`). |
| `crates/darner-pack/` | Offline card-matched `native\render.pack` & `render.raw.pack` builder (`amd-64-rdna2`, `amd-64-later`, `nvidia-32`, etc.). |
| `native/crates/darner-pc/` | Direct in-process Windows DirectX 12 runtime DLL (`darner_native.dll`): command recording, PSO cache, upscalers (FSR/DLSS/XeSS), CPU job scheduler, memory & OpenSix VFS, F1/F3/F4 UI, and F11 forensics capture. |
| `native/truekeys/` | Native keyboard & mouse control layer (`truekeys.ini`), key prompts, and camera input routing (GPL-3.0-only). |
| `shaders/` | Hand-tuned HLSL replacement shaders (shadows, GI, reflections, water transmission, clouds, Ray Reconstruction). |
| `locales/` | 12 localized UI dictionaries (`en`, `de`, `es`, `fr`, `it`, `ja`, `ko`, `pl`, `pt`, `ru`, `uk`, `zh`). |

## Key engineering subsystems

### 1. Parallel CPU scheduling & Zen 1–4 microarchitecture (`native/crates/darner-pc/src/engine/`)

- **4-Way Lighting Split + Dynamic LPT (`split.rs`):** Splits the heavy lighting pass into 4 concurrent buckets and preserves initial queue priority (`PopCredit::InheritInitial`) so lighting begins immediately at frame start instead of stalling behind tail work.
- **Zero Spin-Poll & Lock Contention (`jobs.rs`, `spins.rs`):** Sets `JOB_LOOK=0` automatically on `<= 16`-thread CPUs to eliminate idle spin-polling, and patches title critical-section (`+0x4B40`) and MPMC `QueuePop` (`+0x4D9DA60`) loops to TTAS+`PAUSE` (cleanly preserving TrueKeys `0xE9` detours).
- **Zen 1–4 Masked Stores (`masked_stores.rs`):** Replaces slow microcoded `vpmaskmovd` sequences in `LAMPS` and `BATCHES` hot paths on AMD Zen 1–4 CPUs with plain AVX2/scalar stores.
- **Expanded Engine Capacities (`release_lists.rs`, `job_room.rs`, `object_room.rs`):** Scales per-frame GPU/draw release lists (`40k → 262k`), job pools (`4×`), and object rooms (`3,000` / `60,000`) to prevent dense-city exhaustion and stutters.
- **Anti-Flicker, High-Speed Mips & Crash Guards (`at_speed.rs`, `lamp_maps.rs`, `by_a_hair.rs`, `listeners.rs`, `vehicle_items.rs`):** Lifts the console `> 100 km/h` mip-upgrade refusal, stabilizes local-lamp shadow-map atlas slots across frames, adds distance-scaled CPU occlusion edge margins to stop jitter-induced shadow blinks, serializes concurrent listener detach vs target destruction, and recovers 7 null vehicle-items read sites via VEH for modded/add-on cars.

### 2. DirectX 12 native renderer & AMD RDNA 2 pipeline (`native/crates/darner-pc/src/render/`, `crates/darner-shader/`)

- **Radeon WDDM Residency & Zero-Stall Memory (`drivers_own.rs`, `slow.rs`, `cached.rs`):** Pins AMD private driver shader-spill allocations at WDDM `MAXIMUM` priority (`D3DKMTSetAllocationPriority`), moves WDDM VRAM heap releases onto a dedicated off-thread `pc-frees` worker (`On::Freeing` / F3 `FRE`), and uses Windows `MEM_WRITE_WATCH` hardware dirty-page tracking for lasting frame uploads.
- **Static Card-Matched DXIL Packs (`CONVERTER=11`):** Precompiles console shaders once into `render.pack` with Wave64 lane safety, bounded CBV/SRV reads, rooted descriptor promotion, BC1/3/5/7 block-packer GPU memory barriers (`waits_for_blocks`), and `16×` anisotropic filtering on embedded static samplers.
- **Low-Overhead Recording & PSO Lookup:** Combines VCRR's settled-PSO `AtomicPtr` fast-path, Tequila's 8-way sharded MRU lookup, per-list CBV dedup, 32-entry batched descriptor seqlock gathers, `ExecuteIndirect` mesh multidraw, and batched BVH unpack.
- **Frame Generation & VRR Presentation:** Supports FSR 4.1.2 upscaling + FSR 3.1.6 2× Frame Gen with `between_car` ghost/foot-shadow slot isolation, 4-slot copy ring, 30-frame hitch recovery, and default-on MPO `ALLOW_TEARING` Independent Flip for FreeSync / G-Sync monitors.

### 3. Zero-touch modding & OpenSix `O6LITE1` VFS (`system/files.rs`, `engine/opensix_lite.rs`, `apps/solstice-studio/server/`)

- **Read-only retail directory:** Solstice VI never writes to your supplied game folder.
- **OpenSix `O6LITE1` Virtual Tail VFS:** Mounts `.o6meta`/`.o6tail` pairs and `opensix-lite.txt` redirect/add manifests in memory over read-only retail `.rpf` archives with strict 64-byte header + size validation.
- **True Add-On Vehicles (`vicerpf`):** Integrates `vicerpf` loose `RSC8` add-on vehicles alongside stock traffic without corrupting standard vehicles, surfaced in the F4 Vehicle Showroom with 162 thumbnail cards.

### 4. Visual forensics & telemetry (`render/capture.rs`, `panels/`, `apps/solstice-studio/server/benchmark_lab.py`)

- **F11 Burst Forensics:** Zero-overhead idle atomic hook; pressing `F11` captures 12 consecutive presented PNG frames, a 32×36 BT.709 luma/chroma temporal jumpiness heatmap (`jumpiness_heatmap.png`), and `burst.json` telemetry (draw/dispatch/ring counters, render scale, active bisect flags).
- **Benchmark Lab & Crash Doctor:** Solstice Studio parses `play.log`, `gpu-profile.txt`, `crashes.log`, and `burst.json` locally so regressions and driver faults can be compared side-by-side before opening an issue.

See [MAP.md](../MAP.md) for the complete file-by-file repository index and [NOTICE.md](../NOTICE.md) for upstream attributions.
