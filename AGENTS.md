# Repository Guidelines

## Project Overview

Easy-RVC 0.2.3 is a Windows desktop realtime RVC voice changer and Soundpad. The shell is a native Rust + GPUI app (`easy-rvc`). Inference, VAD, and dual-track mixing run in a headless Python process (`engine/server.py`). There is no Electron/WebView. UI copy is zh-CN / en-US / ja-JP.

Do not rename imported `.pth` / `.index` files. Model names are user-facing and persisted as-is.

## Architecture & Data Flow

```mermaid
flowchart LR
  UI["GPUI EasyRvcApp"] --> Ctrl["ui::controller"]
  Ctrl --> Bridge["EngineBridge"]
  Ctrl --> Audio["win_audio / app_audio"]
  Bridge -->|"JSON-Lines stdin"| Py["engine/server.py"]
  Py -->|"JSON-Lines stdout"| Bridge
  Py --> RVC["rvc.realtime"]
  Py --> Pad["soundpad + vad_filter"]
  RVC --> GPU["CUDA or ROCm"]
  Audio --> Cable["VB-CABLE default mic"]
```

1. `src/main.rs` boots GPUI (`windows_subsystem = "windows"` in release), or exits early for `--capture-app-audio <source-pid> <parent-pid>` and `--optimize-vbcable`. `build.rs` embeds `assets/icon.ico` with Windows SDK `rc.exe`. Non-Windows audio helpers are stubs so the crate still compiles.
2. `EasyRvcApp` (`src/ui/app_view.rs`) loads config, scans models, and polls tray, hotkeys, and telemetry: 80 ms active, 220 ms idle, 400 ms in the tray. UI behavior is `impl EasyRvcApp` split across `src/ui/*`, not separate widgets. Views render; `ui::controller` starts and stops audio.
3. Voice on: controller refuses a missing runtime, missing `.pth`, or missing VB-CABLE / physical mic. Preview-only skips the virtual output. `start_stream` bumps `request_id` and sends `start`. `ensure_spawned` launches `<venv>\python.exe -u engine/server.py` with `CREATE_NO_WINDOW`, `PYTHONUTF8=1`, `PYTHONIOENCODING=utf-8`, cwd = engine dir. Stdout is protocol-only (`sys.stdout` rebound to stderr; `_REAL_STDOUT` carries JSON). Stderr is a 40-line ring.
4. Python (`RealtimeAudioEngine` / `VoiceWorker` in `engine/server.py`): WASAPI devices by name, block sizes in `LATENCY_PRESETS` — fast 0.16 s, balanced 0.28 s, quality 0.44 s. Internal rate is 48 kHz (`TARGET_SR` in `engine/soundpad.py`). One GPU model at a time (`_MODEL_LOCK`). Mic audio is resampled, gated (`NoiseGateVAD`), inferred, SOLA-crossfaded, then mixed with Soundpad. Progress events: preparing → loading → warming_up → ready.
5. Commands: `ping`, `start`, `update`, `stop` (`keep_cache`), `play_sfx`, `play_app_audio`, `stop_sfx`, `quit`. `start` / `update` fields: `request_id`, model path, devices, `pitch`, `f0_method` (`fcpe`|`rmvpe`), `index_rate`, `latency_mode`, VAD, monitor. Events: `ready`, `model_progress`, `state`, `pong`, `error`, `sfx_*`, `stopped_ack`. When `PendingAudioStart::can_route` sees the same `request_id` with `running` and model `Ready`, the shell sets the Windows default recording device to CABLE Output.
6. `engine/rvc/realtime/pipeline.py` keeps HuBERT and F0 warm across model switches. `clear_runtime_caches()` drops them on stop. Windows ROCm exits via `os._exit` after a CUDA sync so `rocblas.dll` unload does not crash. Stop, quit, and crash must restore `MicRouteBackup`. Do not leave VB-CABLE as the default.
7. Speakers-only Soundpad uses `LocalSfxPlayer` and does not spawn Python. Mic routes send `play_sfx` / `play_app_audio`. App capture relaunches this exe as `--capture-app-audio`. `scanner` skips `g_` / `d_` / `f0g` / `f0d` checkpoints.

GPU plan (`RuntimeBackend` in `src/runtime_setup.rs`): RTX 20–50 / GTX 16 → CUDA 12.8; GTX 10/9 → CUDA 12.6; RDNA 3/3.5/4 → ROCm 7 by `gfx`. No discrete GPU: Soundpad speakers-only and the mic tester still work via Media Foundation (`src/local_audio.rs`). Runtime is `%LOCALAPPDATA%\EasyRVC\runtime` (uv venv). Cache is `EASY_RVC_CACHE_DIR` or `%LOCALAPPDATA%\EasyRVC\cache`. Background work is `std::thread`, not async, except the GPUI poll timer.

## Key Directories

| Path | Role |
| --- | --- |
| `src/` | GPUI shell, IPC, audio routing, runtime installer, updates |
| `src/ui/` | Views and `controller` / `state`. One view file per surface |
| `engine/` | IPC daemon: `server.py`, `soundpad.py`, `vad_filter.py` |
| `engine/rvc/` | Trimmed Applio realtime stack (HuBERT, FCPE/RMVPE, HiFi-GAN) |
| `engine/tests/` | Python unittest (needs torch) |
| `installer/` | Inno Setup 6 (`Easy-RVC.iss` + `ChineseSimplified.isl`) |
| `scripts/build_installer.ps1` | Release exe → `dist/Easy-RVC-Setup-<version>.exe` |
| `build.rs` | Embeds `assets/icon.ico` via `rc.exe` |
| `.github/workflows/` | `ci.yml` tests; `release.yml` tests, builds, publishes on `v*` |

## Development Commands

Windows only for a real run. GPUI release builds need Windows SDK x64 `fxc.exe` and `rc.exe` on `PATH`.

```powershell
$sdk = (Get-ChildItem 'C:\Program Files (x86)\Windows Kits\10\bin' -Recurse -Filter fxc.exe | Where-Object { $_.FullName -match '\\x64\\' } | Select-Object -Last 1).DirectoryName
$env:PATH = "$sdk;$env:USERPROFILE\.cargo\bin;$env:PATH"
cargo test --locked
cargo build --release --locked
.\start-easy-rvc.bat
.\scripts\build_installer.ps1          # needs Inno Setup 6: winget install JRSoftware.InnoSetup
```

`.\scripts\build_installer.ps1` runs `cargo build --release` **without** `--locked`, then `ISCC.exe` on `installer\Easy-RVC.iss`. CI and `release.yml` use `--locked`. The script does not ship `start-easy-rvc.bat` or `engine\tests` (the iss excludes `.venv`, tests, and predictor weights).

Python engine tests (23 `test_*` methods; README agrees). `engine/.venv` is a local dev venv. The app-managed interpreter is `%LOCALAPPDATA%\EasyRVC\runtime\.venv\Scripts\python.exe` (`managed_venv_python`). Either works if `PYTHONPATH=engine`.

```powershell
$env:PYTHONPATH = "engine"
.\engine\.venv\Scripts\python.exe -m unittest discover -s engine\tests -v
```

CI (`.github/workflows/ci.yml`) is `cargo test --locked` on `windows-latest` after putting `fxc.exe` on `PATH`. No clippy, rustfmt, or coverage gate. `release.yml` (tag `v*` or `workflow_dispatch`) runs that test, `cargo build --release --locked`, then `ISCC /DMyAppVersion=$ver`. The iss default is `0.2.3` (`#ifndef MyAppVersion`). A manual dispatch left at the workflow input default stamps **0.1.0**, not the Cargo version. Keep `Cargo.toml`, the iss default, and the tag in sync.

Rust 2021, stable toolchain. Package manager is Cargo (`Cargo.lock` is committed; pass `--locked`). Python deps are not installed by Cargo; the in-app installer uses uv. There is no Bun/Node/npm toolchain.

## Code Conventions & Common Patterns

- **UI strings.** Every user-facing literal goes through `Strings::t(zh, en)`. Japanese is not a third argument: `src/i18n_ja.rs` `ja_lookup` matches on the English key. `every_t_call_has_japanese_translation` walks `src/**/*.rs` and fails if a `.t("…", "…")` English string has no arm. Add the Japanese line in the same change. `LanguageSetting` serializes `snake_case` (`auto`, `zh_cn`, `en_us`, `ja_jp`).
- **Config enums.** `#[serde(rename_all = "snake_case")]` on `F0Method`, `LatencyMode`, `CloseAction`, `SoundpadOutput`. `AppConfig` is `#[serde(default)]`. New fields need a default or old `%APPDATA%\EasyRVC\config.json` files fail to load.
- **Per-model memory.** Pitch and index rate persist in `<stem>.easyrvc.json` beside the `.pth` (`ModelSidecarConfig`). Config maps are only a fallback when the model folder is read-only. Do not rename models to sanitize them.
- **Errors.** Library and bridge APIs return `Result<T, String>`. UI surfaces failures as `BannerNotice::error` (optional `BannerAction` opens a settings section or the engine log). Do not unwrap IPC locks on the UI path; `snapshot()` already falls back to default telemetry.
- **IPC / threads.** `EngineBridge` is `Arc<Mutex<…>>` plus a stdin channel. UI reads `snapshot()` / `recent_logs()` (40-line ring). Live tweaks use `update_live` (`cmd: update`). Stop paths wait on `stopped_ack` (`StopOutcome`). Python commands are a flat `if cmd ==` chain in `main()`; unknown commands emit `{"type":"error"}`.
- **Windows-only code.** Gate with `#[cfg(windows)]`. Non-Windows stubs in `win_audio.rs` / `app_audio.rs` keep `cargo test` from needing a device. Child processes that must stay invisible use `CREATE_NO_WINDOW` (`0x08000000`).
- **GPU process.** Do not import torch at module import time on the IPC thread before the early `--inspect-torch` / `--check-runtime` exits. stdout stays protocol-only.
- **Naming.** Rust modules are snake_case files; UI views are `*_view.rs`. Python stays near Applio names inside `engine/rvc/`.

## Important Files

| File | Why it matters |
| --- | --- |
| `src/main.rs` | Process entry and the two helper CLI modes |
| `src/ui/app_view.rs` | `EasyRvcApp` root view |
| `src/ui/controller.rs` | Voice pipeline, mic restore, Soundpad actions |
| `src/ui/state.rs` | `ActiveTab`, `SettingsSection`, banners |
| `src/engine_bridge.rs` | JSON-Lines client and telemetry |
| `src/config.rs` | `AppConfig`, paths, sidecar JSON |
| `src/runtime_setup.rs` | GPU plan, uv venv, `--check-runtime` |
| `src/win_audio.rs` | Endpoints, VB-CABLE, default-mic swap |
| `src/i18n.rs`, `src/i18n_ja.rs` | `t(zh, en)` plus Japanese table |
| `engine/server.py` | Daemon, command dispatch, ROCm exit |
| `engine/rvc/realtime/pipeline.py` | Inference graph and model caches |
| `Cargo.toml` | Version, GPUI, release LTO profile |

Paths: config `%APPDATA%\EasyRVC\config.json` (else `easy-rvc-config.json` beside the app). User data and runtime `%LOCALAPPDATA%\EasyRVC`. App root is the first ancestor of the exe (4 levels) or cwd that contains `engine/server.py`, else `models/`, `sounds/`, or `drivers/`.

## Runtime/Tooling Preferences

- Ship and test on Windows x64. GPUI needs Windows SDK x64 `fxc.exe` and `rc.exe` on `PATH` before `cargo build` / `cargo test`. `build.rs` panics on Windows if `rc.exe` is missing. CI only prepends the `fxc.exe` directory.
- Rust: stable, edition 2021, no `rust-toolchain.toml`. `Cargo.lock` format 4; pass `--locked`. Release profile: `opt-level=3`, thin LTO, `codegen-units=1`, `strip`. No `[dev-dependencies]`.
- Python **3.12**, installed by the app via uv (`uv venv --managed-python --python 3.12`), not by Cargo. uv is the latest Windows zip, or a system `uv.exe`. The installer sets `UV_NO_CONFIG=1`.
- Do not `uv pip install -r engine/requirements.txt` to reproduce the runtime. That file is the version floor. `src/runtime_setup.rs` installs torch from a GPU index, then `--no-deps` for `torchfcpe`, `local-attention`, and `hyper-connections` (the last two are not in `requirements.txt`), then `--no-upgrade` for numpy/scipy/audio/faiss. That stops PyPI from swapping in a CPU torch. Wheels: cu128 unpinned; legacy cu126 pins `torch==2.7.1` / `torchaudio==2.7.1`; ROCm pins `rocm[libraries,device-{gfx}]==7.14.1` and `torch[device-{gfx}]==2.11.0+rocm7.14.1`. Do not pin a GPU wheel in `requirements.txt`.
- Installer: Inno Setup 6 `ISCC.exe`. Output is `dist/`. Tag `v*` to cut a GitHub release.
- No rustfmt, clippy, Docker, or env example in-repo. Match surrounding style. Do not add a formatter gate.

## Testing & QA

Two unit stacks. No pytest, coverage config, or dev-dependencies. CI (`.github/workflows/ci.yml`, also the release workflow) runs only `cargo test --locked`.

Rust tests are private `mod tests` at the bottom of the module. The tree has 62 `#[test]` fns; README's "55" is stale. One is ignored: `live_github_redirect_check_bypasses_api_rate_limit` in `src/update_check.rs` (live GitHub redirect). Default `cargo test` skips it; `cargo test --locked -- --ignored` runs it.

Modules with tests: `config`, `scanner`, `model_import`, `engine_bridge`, `runtime_setup`, `update_check`, `win_audio`, `app_audio`, `local_audio`, `i18n`, `ui/hotkeys`, `ui/state`, `ui/spectrum_tokens`, `ui/tray`. The i18n test walks `src/**/*.rs`, parses `.t("zh", "en")`, and fails if the English key has no `=>` arm in `src/i18n_ja.rs`. Add the Japanese line in the same change. `spectrum_tokens` locks WCAG contrast for every color scheme.

Not covered: GPUI view/controller files, `main.rs`, `gpu_monitor.rs`, the WASAPI policy path in `app_output.rs`, installer scripts, and almost all of `engine/rvc/` beyond what `test_model_rates.py` pulls in. Filter with `cargo test --locked <substring>`.

Python: stdlib `unittest`, 23 `test_*` methods. `engine/tests/test_model_rates.py` (4, real `Synthesizer` / Hubert graphs, CUDA optional) and `test_realtime_audio.py` (19, IPC, VAD, resampling, Soundpad mix; `unittest.mock`, temp WAVs, no fixture dir). Imports are top-level `server`, `soundpad`, `vad_filter`, `rvc.*`.

```powershell
$env:PYTHONPATH = "engine"
.\engine\.venv\Scripts\python.exe -m unittest discover -s engine\tests -v
```

CI does not run these. Run them when changing `engine/`. `test_model_rates.py` loads torch; it is not a fast pure-Python check. No line-coverage threshold except the Japanese key walk, which is all-or-nothing.
