[Solstice VI](../README.md) / Setup

# Setup & Building from Source

Everything you need to run a packaged Solstice VI release or compile the native runtime, shader pack builder, and WebView2 desktop launcher from source.

## What you need

- **OS:** Windows 10 (22H2+) or Windows 11 x64
- **GPU:** DirectX 12 Feature Level 12_1+ GPU with **Resizable BAR / AMD Smart Access Memory (SAM)** enabled in BIOS (required for direct Native mode)
- **RAM / VRAM:** 16 GB+ system RAM (32 GB recommended) and 8 GB+ VRAM (12–16 GB recommended for High/Ultra RT)
- **Runtime prerequisites:** [Visual C++ 2015–2022 x64 Redistributable](https://aka.ms/vs/17/release/vc_redist.x64.exe) and Microsoft Edge WebView2 Runtime (pre-installed on Windows 11)
- **Python 3.10+ (optional fallback):** Required only if launching `Solstice-Studio` directly via Python without `Solstice-Launcher.exe` (zero third-party pip packages — stdlib only)
- **Game files:** Your own legally supplied Xbox Series `1.0.2.1` title directory (`game_scarlett_master.exe` and archives). Solstice VI never ships or downloads game files.

## Quick install (Windows Release)

1. **Download & extract** `Solstice-VI-v0.33.0-win64.zip` from [Releases](https://github.com/ira-koze/solstice-vi/releases/latest) into a clean folder (e.g. `D:\Solstice-VI`).
2. **Fetch redistributable upscaler SDKs** from PowerShell inside the extracted folder:
   ```powershell
   # AMD / Intel / universal FSR (recommended on Radeon GPUs)
   .\darner.exe get-fsr

   # NVIDIA DLSS / Ray Reconstruction (optional, for GeForce RTX GPUs)
   .\darner.exe get-dlss
   ```
   > `darner.exe` embeds the required DirectX 12 Agility SDK (`1.620.2`) and extracts `D3D12\D3D12Core.dll` beside itself automatically on first start. For Switch Pro / 8BitDo / generic controllers, you may also place an official Windows x64 `SDL3.dll` beside `darner.exe` (XInput and DualSense/DS4 HID work out of the box without SDL3).
3. **Point Solstice VI at your supplied game folder** using either an environment variable or a local untracked `solstice_paths.json` placed in your extracted Solstice VI folder:
   ```json
   {
     "game_dir": "C:\\Path\\To\\Your\\TitleDirectory",
     "cache_dir": "D:\\solstice-cache"
   }
   ```
   Or set `$env:SOLSTICE_GAME_DIR = 'C:\Path\To\Your\TitleDirectory'` before launching.
4. **Verify readiness** before your first run:
   ```powershell
   powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\check-ready.ps1 -GameDir "C:\Path\To\Your\TitleDirectory"
   ```
5. **Launch Solstice Studio:** Double-click `Solstice-Launcher.exe` (or `Solstice-Studio\Launch-Solstice-Studio.cmd`). Choose a preset, review your live VRAM budget, and click **Launch**.

## Direct CLI launch

You can also launch directly from PowerShell without Solstice Studio:

```powershell
$env:DARNER_CACHE_DIR = 'D:\solstice-cache'
.\darner.exe run "C:\Path\To\Your\TitleDirectory\game_scarlett_master.exe" --execute
```

To pre-build the card-matched native shader pack offline before playing:

```powershell
.\darner.exe native-card
.\darner.exe native-make "C:\Path\To\Your\TitleDirectory\game_scarlett_master.exe"
```

## In-game hotkeys

| Key | Feature |
| --- | --- |
| `F1` | **Solstice VI Control Center** — live graphics, upscaler, RT, CPU/GPU tuning, input, achievements & credits |
| `F3` | **Telemetry HUD** — real-time FPS, 1% lows, native vs FG frame times, VRAM & GPU/CPU breakdown |
| `F4` | **Native Trainer** — vehicle showroom, 16-slot garage, weapons, bookmarks, weather, time & criminal profile |
| `F11` | **Visual Forensics Burst** — captures 12 consecutive frames + temporal jumpiness heatmap (`burst.json`) |

## Folders & persistence

- **Saves & settings:** `<runtime>\data\7952987A\` (or `%LOCALAPPDATA%\darner\data` when running standalone `darner.exe`). Saves are never modified by Solstice Studio's read-only Saves Vault without explicit user backup/restore.
- **Shader & pipeline caches:** `$env:SOLSTICE_CACHE_DIR` / `$env:DARNER_CACHE_DIR`, falling back to `%LOCALAPPDATA%\darner\cache`.
- **Mods:** `<runtime>\mods\` (zero writes to your supplied retail title directory — all OpenSix `O6LITE1`, `mods/override/`, and ViceRPF add-on assets stay isolated inside `mods/`).

## Building from source

### Prerequisites

- Rust `stable` (`rustup`, matching `rust-toolchain.toml`)
- Visual Studio 2022 C++ Build Tools (x64 MSVC toolchain)
- Windows 10/11 SDK with `dxc.exe` and `dxil.dll`
- Python 3.10+ (for running Solstice Studio tests)

### Build commands (PowerShell)

```powershell
$env:RUSTUP_TOOLCHAIN = 'stable'

# 1. Build darner.exe (front-end host + shader pack compiler)
cargo build --release -p darner

# 2. Build the native runtime DLL & launcher stub (native/ workspace)
#    Optional: set RUSTFLAGS="-C target-cpu=native" for Zen 4 / host-tuned codegen
Push-Location native
cargo build --release -p darner-pc --lib
cargo build --release -p darner-native
Pop-Location

# 3. Build Solstice-Launcher.exe (WebView2 native desktop wrapper)
Push-Location apps\solstice-launcher
cargo build --release
Pop-Location
```

### Run tests

```powershell
# Core workspace & repo map checks
cargo test -p darner-core --test repo_map
cargo test -p darner-shader --lib
cargo test -p darner-pack --lib

# Native runtime tests (run F1 panel state tests single-threaded)
Push-Location native
cargo test -p darner-pc --lib -- --test-threads=1
Pop-Location

# Solstice Launcher tests
Push-Location apps\solstice-launcher
cargo test
Pop-Location

# Solstice Studio Python test suite (zero external deps)
python -m unittest discover -s apps\solstice-studio\tests -v
```

### Running a source build

Copy the compiled binaries into one runtime folder:

- `target\release\darner.exe` → `<runtime>\darner.exe`
- `native\target\release\darner_native.dll` → `<runtime>\native\darner_native.dll`
- `native\target\release\darner-native.exe` → `<runtime>\native\darner-native.exe`
- `apps\solstice-launcher\target\release\solstice-launcher.exe` → `<runtime>\Solstice-Launcher.exe`
- `apps\solstice-studio\` → `<runtime>\Solstice-Studio\`

Then run `darner.exe get-fsr` / `darner.exe get-dlss` once (and copy `D3D12\D3D12Core.dll` from NuGet [`Microsoft.Direct3D.D3D12` 1.620.2](https://www.nuget.org/packages/Microsoft.Direct3D.D3D12/1.620.2) if not already unpacked by a release `darner.exe`).

See also: [Upstream Darner Setup Notes](setup-and-quickstart.md) · [Linux & Proton Guide](linux-proton.md) · [Environment Switches](environment-variables.md)
