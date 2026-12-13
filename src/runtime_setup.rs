//! Native GPU backend auto-detection and windowless Python/PyTorch runtime installer.
//!
//! Installs into `%LOCALAPPDATA%\EasyRVC\runtime` (writable even when Easy-RVC is installed
//! under `C:\Program Files\Easy-RVC`) with zero visible console/batch windows.

use crate::config::{managed_runtime_dir, user_data_dir, write_json};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeBackend {
    /// Modern NVIDIA RTX 20/30/40/50 & GTX 16 -> PyTorch CUDA 12.8
    Cuda,
    /// Older NVIDIA GTX 10/9 (Pascal/Maxwell) -> PyTorch 2.7.1 + CUDA 12.6
    CudaLegacy,
    /// AMD RDNA 4 (RX 9000) / RDNA 3 (RX 7000) / RDNA 3.5 (AI Max) -> native Windows ROCm 7
    Rocm,
}

impl RuntimeBackend {
    pub fn label(self, s: crate::i18n::Strings) -> &'static str {
        match self {
            Self::Cuda => "NVIDIA CUDA 12.8",
            Self::CudaLegacy => s.t("NVIDIA CUDA 12.6（旧卡兼容）", "NVIDIA CUDA 12.6 (Legacy)"),
            Self::Rocm => s.t("AMD 原生 ROCm 7", "AMD Native ROCm 7"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DetectedGpuPlan {
    pub primary_gpu: String,
    pub recommended: Option<RuntimeBackend>,
    pub rocm_gfx: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SetupPhase {
    #[default]
    Idle,
    CheckingLocal,
    ScanningDisks,
    NeedsInstall,
    Preparing,
    DownloadingUv,
    CreatingVenv,
    InstallingTorch,
    InstallingDeps,
    Verifying,
    Done,
    Failed,
    Cancelled,
}

impl SetupPhase {
    pub fn is_probing(self) -> bool {
        matches!(self, Self::CheckingLocal | Self::ScanningDisks)
    }

    pub fn is_installing(self) -> bool {
        matches!(
            self,
            Self::Preparing
                | Self::DownloadingUv
                | Self::CreatingVenv
                | Self::InstallingTorch
                | Self::InstallingDeps
                | Self::Verifying
        )
    }

    pub fn is_busy(self) -> bool {
        self.is_probing() || self.is_installing()
    }
}

#[derive(Debug, Clone, Default)]
pub struct RuntimeSetupSnapshot {
    pub phase: SetupPhase,
    pub elapsed_secs: u64,
    pub last_log: String,
    pub error: Option<String>,
    pub verified_runtime: Option<VerifiedRuntime>,
    pub scan_drive_index: usize,
    pub scan_drive_total: usize,
    pub scan_dirs_visited: u64,
    pub scan_current_path: String,
    pub scan_skipped: bool,
    pub reuse_details: Option<String>,
    pub candidates: Vec<ReusableLocalTorch>,
    requested_candidate: Option<ReusableLocalTorch>,
}

pub struct RuntimeManager {
    state: Arc<Mutex<RuntimeSetupSnapshot>>,
    cancel: Arc<AtomicBool>,
    skip_scan: Arc<AtomicBool>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

enum WorkerOutcome {
    Ready(VerifiedRuntime),
    NeedsInstall,
}

impl RuntimeManager {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(RuntimeSetupSnapshot::default())),
            cancel: Arc::new(AtomicBool::new(false)),
            skip_scan: Arc::new(AtomicBool::new(false)),
            worker: Mutex::new(None),
        }
    }

    pub fn snapshot(&self) -> RuntimeSetupSnapshot {
        self.state.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn cancel(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.requested_candidate = None;
            self.skip_scan.store(false, Ordering::SeqCst);
            self.cancel.store(true, Ordering::SeqCst);
        }
    }

    /// Stop enumeration, retaining all validated choices in the snapshot.
    pub fn skip_scan(&self) {
        if let Ok(mut state) = self.state.lock() {
            if state.phase.is_probing() {
                state.requested_candidate = None;
                self.skip_scan.store(true, Ordering::SeqCst);
                self.cancel.store(true, Ordering::SeqCst);
            }
        }
    }

    pub fn reuse_during_scan(&self, python: &Path) {
        if let Ok(mut state) = self.state.lock() {
            if state.phase.is_probing() && !self.cancel.load(Ordering::SeqCst) {
                if let Some(candidate) = state.candidates.iter().find(|c| c.python == python).cloned() {
                    state.requested_candidate = Some(candidate);
                    self.cancel.store(true, Ordering::SeqCst);
                }
            }
        }
    }

    pub fn clear_transient_probe_state(&self) {
        if let Ok(mut state) = self.state.lock() {
            if !state.phase.is_busy() && state.verified_runtime.is_none() {
                state.error = None;
                state.reuse_details = None;
            }
        }
    }

    /// Discovers existing local CUDA/ROCm PyTorch environments:
    /// 1. Checks common local directories (including `uv` directories).
    /// 2. Falls back to full-disk scanning unless a complete runtime was found.
    /// 3. Automatically completes lightweight audio dependencies when a reusable GPU PyTorch is found.
    /// 4. Stops at `SetupPhase::NeedsInstall` when no GPU PyTorch exists so the user can choose to install.
    pub fn start_discovery(
        &self,
        backend: Option<RuntimeBackend>,
        root: PathBuf,
        server: PathBuf,
        extra_roots: Vec<PathBuf>,
        use_china_mirrors: bool,
        selected_python: Option<PathBuf>,
    ) {
        self.spawn_setup_worker(root.clone(), SetupPhase::CheckingLocal, move |state, cancel| {
            let _lock = lock_runtime_setup(cancel)?;
            let result = if let Some(path) = selected_python {
                inspect_local_python(&path, &server, backend, state, cancel)
            } else {
                probe_local_runtime(backend, &extra_roots, &server, state, cancel)
            };
            let probe = finish_discovery(result, state, cancel)?;
            match probe {
                LocalRuntimeProbe::Ready(runtime) => {
                    activate_runtime(&runtime)?;
                    Ok(WorkerOutcome::Ready(runtime))
                }
                LocalRuntimeProbe::ReusableTorch(candidate) => {
                    if let Ok(mut snap) = state.lock() {
                        snap.reuse_details = Some(format!("{} · {}", candidate.python.display(), candidate.missing.join(", ")));
                    }
                    if !candidate.python.is_file() || !candidate.site_packages.is_dir()
                        || check_venv_home_valid(&candidate.python).is_err()
                    {
                        return Err("Selected Python environment is no longer available.".into());
                    }
                    run_reuse_pipeline(
                        &candidate,
                        &root,
                        &server,
                        use_china_mirrors,
                        state,
                        cancel,
                    )
                    .map(WorkerOutcome::Ready)
                }
                LocalRuntimeProbe::NotFound => Ok(WorkerOutcome::NeedsInstall),
            }
        });
    }

    /// Explicitly installs a fresh GPU PyTorch runtime after the user clicks the install button.
    pub fn start_install(
        &self,
        backend: Option<RuntimeBackend>,
        rocm_gfx: Option<&'static str>,
        root: PathBuf,
        server: PathBuf,
        use_china_mirrors: bool,
    ) {
        self.spawn_setup_worker(root.clone(), SetupPhase::Preparing, move |state, cancel| {
            let _lock = lock_runtime_setup(cancel)?;
            let backend = backend.ok_or("No supported NVIDIA or AMD GPU detected.")?;
            run_install_pipeline(
                backend,
                rocm_gfx,
                &root,
                &server,
                use_china_mirrors,
                state,
                cancel,
            )
            .map(WorkerOutcome::Ready)
        });
    }

    fn spawn_setup_worker<F>(&self, log_root: PathBuf, initial_phase: SetupPhase, job: F)
    where
        F: FnOnce(&Arc<Mutex<RuntimeSetupSnapshot>>, &AtomicBool) -> Result<WorkerOutcome, String>
            + Send
            + 'static,
    {
        let Ok(mut worker) = self.worker.lock() else {
            return;
        };
        {
            let Ok(mut st) = self.state.lock() else {
                return;
            };
            if st.phase.is_busy() {
                return;
            }
            *st = RuntimeSetupSnapshot {
                phase: initial_phase,
                ..Default::default()
            };
        }
        self.cancel.store(false, Ordering::SeqCst);
        self.skip_scan.store(false, Ordering::SeqCst);
        let state = Arc::clone(&self.state);
        let cancel = Arc::clone(&self.cancel);
        let skip_scan = Arc::clone(&self.skip_scan);
        *worker = Some(std::thread::spawn(move || {
            let result = job(&state, &cancel);
            if let Ok(mut st) = state.lock() {
                match result {
                    Ok(WorkerOutcome::Ready(runtime)) => {
                        st.phase = SetupPhase::Done;
                        st.verified_runtime = Some(runtime);
                    }
                    Ok(WorkerOutcome::NeedsInstall) => {
                        st.phase = SetupPhase::NeedsInstall;
                        st.scan_skipped = false;
                        st.last_log.clear();
                        st.scan_current_path.clear();
                    }
                    Err(_) if skip_scan.load(Ordering::SeqCst) => {
                        st.phase = SetupPhase::NeedsInstall;
                        st.scan_skipped = true;
                        st.error = None;
                        st.last_log.clear();
                        st.scan_current_path.clear();
                    }
                    Err(_) if cancel.load(Ordering::SeqCst) => st.phase = SetupPhase::Cancelled,
                    Err(err) => {
                        write_setup_error_log(&log_root, &err);
                        st.phase = SetupPhase::Failed;
                        st.error = Some(err);
                    }
                }
            }
        }));
    }
}

fn lock_runtime_setup(cancel: &AtomicBool) -> Result<std::fs::File, String> {
    use std::fs::{OpenOptions, TryLockError};

    let dir = user_data_dir();
    std::fs::create_dir_all(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    let path = dir.join("runtime-setup.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|err| format!("{}: {err}", path.display()))?;
    while !cancel.load(Ordering::Relaxed) {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(100)),
            Err(TryLockError::Error(err)) => return Err(format!("{}: {err}", path.display())),
        }
    }
    Err("Installation cancelled".into())
}

impl Drop for RuntimeManager {
    fn drop(&mut self) {
        self.cancel();
        if let Ok(slot) = self.worker.get_mut() {
            if let Some(worker) = slot.take() {
                let _ = worker.join();
            }
        }
    }
}

impl SetupPhase {
    pub fn label(self, s: crate::i18n::Strings) -> &'static str {
        match self {
            Self::CheckingLocal => s.t(
                "正在检测本地常见目录（含 uv）的 PyTorch 环境…",
                "Checking common local directories (including uv) for PyTorch…",
            ),
            Self::ScanningDisks => s.t(
                "常见目录未找到，正在全盘扫描 CUDA / ROCm 环境…",
                "Scanning local drives for CUDA / ROCm PyTorch…",
            ),
            Self::NeedsInstall => s.t(
                "未检测到本地 CUDA / ROCm PyTorch 环境，请点击安装依赖。",
                "No local CUDA / ROCm PyTorch found. Click Install Dependencies to set up.",
            ),
            Self::Preparing => s.t(
                "检查安装目录和可用空间",
                "Checking the destination and free space",
            ),
            Self::DownloadingUv => s.t(
                "准备依赖管理工具 (uv)",
                "Preparing the package manager (uv)",
            ),
            Self::CreatingVenv => s.t(
                "准备 Python 并创建隔离环境",
                "Preparing Python and creating the environment",
            ),
            Self::InstallingTorch => s.t(
                "下载并安装 PyTorch",
                "Downloading and installing PyTorch",
            ),
            Self::InstallingDeps => s.t(
                "安装音频和推理依赖",
                "Installing audio and inference dependencies",
            ),
            Self::Verifying => s.t(
                "验证音频引擎和推理设备",
                "Testing the audio engine and inference device",
            ),
            Self::Cancelled => s.t(
                "已取消。可重新扫描或直接安装依赖，已缓存的依赖会复用。",
                "Cancelled. Rescan or install dependencies; cached downloads are reused.",
            ),
            _ => "",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifiedRuntime {
    pub root: PathBuf,
    pub python: PathBuf,
    pub backend: Option<RuntimeBackend>,
    pub summary: String,
    #[serde(default)]
    validation: Option<RuntimeValidation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RuntimeValidation {
    python: PathBuf,
    torch_version: String,
    backend: RuntimeBackend,
    dependencies_complete: bool,
    verified_at: u64,
    fingerprint: String,
    gpus: Vec<String>,
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

impl RuntimeValidation {
    fn new(python: &Path, backend: RuntimeBackend, summary: &str, digest: Option<&str>) -> Option<Self> {
        let fingerprint = digest.filter(|d| d.len() == 64)?.to_owned();
        Some(Self {
            python: python.to_owned(),
            backend,
            torch_version: summary.strip_prefix("PyTorch ")?.split_whitespace().next()?.to_owned(),
            dependencies_complete: true,
            verified_at: now_secs(),
            fingerprint,
            gpus: enumerate_hardware_gpus(),
        })
    }

    fn is_current(&self, runtime: &VerifiedRuntime, now: u64, gpus: &[String]) -> bool {
        self.dependencies_complete && self.fingerprint.len() == 64
            && self.python == runtime.python && Some(self.backend) == runtime.backend
            && runtime.summary.split_whitespace().nth(1) == Some(self.torch_version.as_str())
            && self.gpus == gpus && !gpus.is_empty()
            && now.checked_sub(self.verified_at).is_some_and(|age| age < 24 * 60 * 60)
    }
}

fn cached_runtime_valid(
    runtime: &VerifiedRuntime,
    server: &Path,
    state: &Arc<Mutex<RuntimeSetupSnapshot>>,
    cancel: &AtomicBool,
) -> bool {
    let Some(cache) = &runtime.validation else { return false };
    if !cache.is_current(runtime, now_secs(), &enumerate_hardware_gpus())
        || !runtime.python.is_file() || check_venv_home_valid(&runtime.python).is_err()
    {
        return false;
    }
    let mut command = runtime_probe_command(&runtime.python, server);
    command.arg("--runtime-fingerprint");
    run_hidden(&mut command, Duration::from_secs(5), state, cancel)
        .is_ok_and(|out| out.lines().any(|s| s.strip_prefix("Runtime fingerprint: ") == Some(&cache.fingerprint)))
}

/// An existing local Python environment (Conda / venv / system) that already provides a working
/// GPU-accelerated PyTorch build and can be reused without re-downloading 10+ GiB of GPU wheels.
#[derive(Debug, Clone)]
pub struct ReusableLocalTorch {
    pub python: PathBuf,
    pub site_packages: PathBuf,
    pub backend: RuntimeBackend,
    pub torch_version: String,
    pub missing: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum LocalRuntimeProbe {
    Ready(VerifiedRuntime),
    ReusableTorch(ReusableLocalTorch),
    NotFound,
}

fn activation_path() -> PathBuf {
    user_data_dir().join("active-runtime.json")
}

pub fn active_runtime() -> Option<VerifiedRuntime> {
    serde_json::from_slice(&std::fs::read(activation_path()).ok()?).ok()
}

pub fn activate_runtime(runtime: &VerifiedRuntime) -> Result<(), String> {
    write_json(&activation_path(), runtime)
        .map_err(|err| format!("Could not activate the runtime: {err}"))
}

pub fn preferred_runtime_root() -> PathBuf {
    active_runtime().map_or_else(managed_runtime_dir, |runtime| runtime.root)
}

/// Maximum safe length for a Windows ROCm 7 venv root path.
/// `rocm-sdk-libraries` contains Tensile `.dat.zlib` files with 184-char relative paths;
/// exceeding `259 - 184 = 75` chars triggers a `MAX_PATH` `0xC0000005` crash in `libhipblaslt.dll`.
const ROCM_MAX_VENV_ROOT_LEN: usize = 72;

fn write_setup_error_log(runtime_dir: &Path, err: &str) {
    let _ = std::fs::create_dir_all(runtime_dir);
    let _ = std::fs::write(runtime_dir.join("last-setup.log"), err);
}

/// Extracts the most informative error lines from a setup or runtime crash log,
/// surfacing exception headers (`Exception Code:`, `RuntimeError:`, `error:`) and top
/// stack frames (`#0..#2`) instead of unhelpful tail frames (`#76..#79`, `KERNEL32.DLL`).
pub fn summarize_runtime_error(raw: &str) -> String {
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return String::new();
    }

    // Native crash dump (e.g. `Exception Code: 0xC0000005` + `#0 ...`): keep header + top 2 frames.
    if let Some(exc_idx) = lines
        .iter()
        .position(|l| l.starts_with("Exception Code:") || l.starts_with("Fatal Python error:"))
    {
        return lines[exc_idx..]
            .iter()
            .take(3)
            .copied()
            .collect::<Vec<_>>()
            .join(" | ");
    }

    // Structured error/cause lines (Python tracebacks, uv resolver errors, custom messages).
    let highlights: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| {
            let low = l.to_ascii_lowercase();
            low.starts_with("error:")
                || low.starts_with("cause:")
                || low.contains("runtimeerror:")
                || low.contains("modulenotfounderror:")
                || low.contains("importerror:")
                || low.contains("oserror:")
                || low.contains("max_path")
                || low.contains("timed out")
        })
        .collect();
    if !highlights.is_empty() {
        return highlights
            .into_iter()
            .rev()
            .take(3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" | ");
    }

    lines
        .iter()
        .rev()
        .take(4)
        .copied()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Checks whether a venv's `pyvenv.cfg` points to a base Python `home` that actually exists
/// on this machine. Returns `Err(broken_home)` when a `.venv` was copied from another PC.
pub fn check_venv_home_valid(python_exe: &Path) -> Result<(), String> {
    let Some(venv_dir) = python_exe.parent().and_then(|p| p.parent()) else {
        return Ok(());
    };
    let cfg_path = venv_dir.join("pyvenv.cfg");
    let Ok(text) = std::fs::read_to_string(&cfg_path) else {
        return Ok(());
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("home") {
            let rest = rest.trim_start();
            if let Some(home_val) = rest.strip_prefix('=') {
                let home = home_val.trim();
                if !home.is_empty() && !Path::new(home).exists() {
                    return Err(home.to_string());
                }
            }
        }
    }
    Ok(())
}

/// Fast filesystem pre-filter (0ms, no subprocess): checks whether `torch/__init__.py`
/// exists directly in this Python environment's `Lib/site-packages` or via a `.pth` link.
pub fn python_has_torch_installed(python_exe: &Path) -> bool {
    let Some(py_dir) = python_exe.parent() else {
        return false;
    };
    let mut site_dirs = vec![py_dir.join("Lib").join("site-packages")];
    if let Some(parent) = py_dir.parent() {
        site_dirs.push(parent.join("Lib").join("site-packages"));
    }
    site_dirs.into_iter().any(|dir| {
        if dir.join("torch").join("__init__.py").is_file() {
            return true;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pth"))
            {
                continue;
            }
            if let Ok(content) = std::fs::read_to_string(&path) {
                for line in content.lines().map(str::trim) {
                    if line.is_empty() || line.starts_with('#') || line.starts_with("import ") {
                        continue;
                    }
                    let linked = dir.join(line);
                    if linked.join("torch").join("__init__.py").is_file() {
                        return true;
                    }
                }
            }
        }
        false
    })
}

fn is_windows_store_stub(path: &Path) -> bool {
    path.to_string_lossy()
        .to_ascii_lowercase()
        .contains("\\microsoft\\windowsapps\\")
}

fn python_candidate_key(path: &Path) -> String {
    path.canonicalize()
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_ascii_lowercase()
}

fn push_python_candidate(out: &mut Vec<PathBuf>, seen: &mut HashSet<String>, path: PathBuf) {
    if !path.is_file() || is_windows_store_stub(&path) {
        return;
    }
    if seen.insert(python_candidate_key(&path)) {
        out.push(path);
    }
}

fn push_env_root_pythons(out: &mut Vec<PathBuf>, seen: &mut HashSet<String>, root: &Path) {
    for rel in [
        "python.exe",
        "Scripts\\python.exe",
        "env\\python.exe",
        "python_embeded\\python.exe",
        "python_embedded\\python.exe",
        "runtime\\python.exe",
        "GPT-SoVITS\\runtime\\python.exe",
        "ComfyUI_windows_portable\\python_embeded\\python.exe",
        "ComfyUI\\.venv\\Scripts\\python.exe",
        "engine\\env\\python.exe",
        "engine\\.venv\\Scripts\\python.exe",
        ".venv\\Scripts\\python.exe",
        "venv\\Scripts\\python.exe",
    ] {
        push_python_candidate(out, seen, root.join(rel));
    }
}

fn push_conda_root_pythons(out: &mut Vec<PathBuf>, seen: &mut HashSet<String>, conda_root: &Path) {
    if !conda_root.is_dir() {
        return;
    }
    push_python_candidate(out, seen, conda_root.join("python.exe"));
    if let Ok(entries) = std::fs::read_dir(conda_root.join("envs")) {
        for entry in entries.flatten() {
            let env_dir = entry.path();
            if env_dir.is_dir() {
                push_python_candidate(out, seen, env_dir.join("python.exe"));
            }
        }
    }
}

fn push_managed_runtime_pythons(out: &mut Vec<PathBuf>, seen: &mut HashSet<String>, runtime_root: &Path) {
    if !runtime_root.is_dir() {
        return;
    }
    push_python_candidate(out, seen, runtime_root.join("venv").join("Scripts").join("python.exe"));
    if let Ok(entries) = std::fs::read_dir(runtime_root) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with('v') {
                    push_python_candidate(out, seen, p.join("Scripts").join("python.exe"));
                }
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(runtime_root.join("environments")) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                push_python_candidate(
                    out,
                    seen,
                    p.join("venv").join("Scripts").join("python.exe"),
                );
            }
        }
    }
}

fn push_uv_python_install_dir(out: &mut Vec<PathBuf>, seen: &mut HashSet<String>, dir: &Path) {
    if !dir.is_dir() {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                push_python_candidate(out, seen, p.join("python.exe"));
                push_python_candidate(out, seen, p.join("install").join("python.exe"));
                push_python_candidate(out, seen, p.join("Scripts").join("python.exe"));
            }
        }
    }
}

fn push_uv_venv_collection(out: &mut Vec<PathBuf>, seen: &mut HashSet<String>, dir: &Path) {
    if !dir.is_dir() {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                push_python_candidate(out, seen, p.join("Scripts").join("python.exe"));
                push_python_candidate(out, seen, p.join("python.exe"));
            }
        }
    }
}

fn push_uv_cache_envs(out: &mut Vec<PathBuf>, seen: &mut HashSet<String>, cache_root: &Path) {
    if !cache_root.is_dir() {
        return;
    }
    for sub in ["environments-v2", "environments-v1", "builds-v0"] {
        push_uv_venv_collection(out, seen, &cache_root.join(sub));
    }
}

fn push_uv_candidates(out: &mut Vec<PathBuf>, seen: &mut HashSet<String>) {
    if let Ok(project_env) = std::env::var("UV_PROJECT_ENVIRONMENT") {
        let dir = project_env.trim();
        if !dir.is_empty() {
            push_env_root_pythons(out, seen, Path::new(dir));
        }
    }
    if let Ok(py_dir) = std::env::var("UV_PYTHON_INSTALL_DIR") {
        let dir = py_dir.trim();
        if !dir.is_empty() {
            push_uv_python_install_dir(out, seen, Path::new(dir));
        }
    }
    if let Ok(tool_dir) = std::env::var("UV_TOOL_DIR") {
        let dir = tool_dir.trim();
        if !dir.is_empty() {
            push_uv_venv_collection(out, seen, Path::new(dir));
        }
    }
    if let Ok(cache_dir) = std::env::var("UV_CACHE_DIR") {
        let dir = cache_dir.trim();
        if !dir.is_empty() {
            push_uv_cache_envs(out, seen, Path::new(dir));
        }
    }
    for env_var in ["APPDATA", "LOCALAPPDATA"] {
        if let Ok(base) = std::env::var(env_var) {
            let uv_root = PathBuf::from(base).join("uv");
            push_uv_python_install_dir(out, seen, &uv_root.join("python"));
            push_uv_venv_collection(out, seen, &uv_root.join("tools"));
            push_uv_cache_envs(out, seen, &uv_root.join("cache"));
        }
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let share_uv = PathBuf::from(profile).join(".local").join("share").join("uv");
        push_uv_python_install_dir(out, seen, &share_uv.join("python"));
        push_uv_venv_collection(out, seen, &share_uv.join("tools"));
    }
}

/// Discovers existing local Python environments across app directories, managed runtimes,
/// uv installations/tools/cached environments, Conda/Mamba/Miniconda, virtualenvs, and system Pythons.
fn discover_local_python_candidates(
    extra_roots: &[PathBuf],
    state: &Arc<Mutex<RuntimeSetupSnapshot>>,
    cancel: &AtomicBool,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    // 1. Explicit user override
    if let Ok(py) = std::env::var("EASY_RVC_PYTHON") {
        let p = PathBuf::from(py.trim());
        push_python_candidate(&mut out, &mut seen, p);
    }

    // 2. App-adjacent & workspace environments
    for root in crate::config::candidate_app_roots() {
        push_env_root_pythons(&mut out, &mut seen, &root);
    }

    // 3. Managed runtime environments (legacy `venv/`, short `v*/`, and `environments/*/venv/`)
    push_python_candidate(&mut out, &mut seen, crate::config::managed_venv_python());
    push_managed_runtime_pythons(&mut out, &mut seen, &managed_runtime_dir());

    // 4. Caller-provided project roots (e.g. parent directories of configured models/soundpad folders)
    for root in extra_roots {
        push_env_root_pythons(&mut out, &mut seen, root);
        push_managed_runtime_pythons(&mut out, &mut seen, root);
    }

    // 5. Active shell virtual environment / Conda environment
    for var in ["VIRTUAL_ENV", "CONDA_PREFIX"] {
        if let Ok(dir) = std::env::var(var) {
            push_env_root_pythons(&mut out, &mut seen, Path::new(dir.trim()));
        }
    }

    // 6. uv managed Pythons, tool venvs, project env, and cached ephemeral environments
    push_uv_candidates(&mut out, &mut seen);

    // 7. Conda environments registry (`%USERPROFILE%\.conda\environments.txt`) + standard Conda roots
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let profile = PathBuf::from(profile);
        push_env_root_pythons(&mut out, &mut seen, &profile);
        push_env_root_pythons(&mut out, &mut seen, &profile.join("Documents"));
        push_env_root_pythons(&mut out, &mut seen, &profile.join("Desktop"));
        if let Ok(env_list) = std::fs::read_to_string(profile.join(".conda").join("environments.txt"))
        {
            for line in env_list.lines() {
                let dir = line.trim();
                if !dir.is_empty() {
                    push_env_root_pythons(&mut out, &mut seen, Path::new(dir));
                }
            }
        }
        for name in ["miniconda3", "anaconda3", "miniforge3", "mambaforge", ".conda"] {
            push_conda_root_pythons(&mut out, &mut seen, &profile.join(name));
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        for name in ["miniconda3", "anaconda3", "miniforge3", "mambaforge"] {
            push_conda_root_pythons(&mut out, &mut seen, &local.join(name));
        }
        // Standard per-user Python installs (`%LOCALAPPDATA%\Programs\Python\Python3*`)
        if let Ok(entries) = std::fs::read_dir(local.join("Programs").join("Python")) {
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    push_python_candidate(&mut out, &mut seen, entry.path().join("python.exe"));
                }
            }
        }
    }
    for base in ["C:\\ProgramData", "C:\\", "D:\\"] {
        let base = Path::new(base);
        for name in ["miniconda3", "anaconda3", "miniforge3", "mambaforge"] {
            push_conda_root_pythons(&mut out, &mut seen, &base.join(name));
        }
    }

    // 8. System Pythons via `py -0p` and `where.exe python`.
    #[cfg(windows)]
    {
        for (prog, args) in [("py", vec!["-0p"]), ("where.exe", vec!["python"])] {
            let mut cmd = Command::new(prog);
            cmd.args(&args);
            if let Ok(output) = run_hidden(&mut cmd, Duration::from_secs(2), state, cancel) {
                for line in output.lines().map(str::trim).filter(|line| !line.is_empty()) {
                    // `py -0p` prefixes the interpreter path with a version and marker.
                    let candidate = line.find(":\\")
                        .and_then(|index| index.checked_sub(1))
                        .and_then(|start| line.get(start..))
                        .unwrap_or(line);
                    push_python_candidate(&mut out, &mut seen, PathBuf::from(candidate));
                }
            }
        }
    }

    out
}

#[cfg(windows)]
fn local_fixed_drive_roots() -> Result<Vec<PathBuf>, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    use windows_core::PCWSTR;

    const DRIVE_FIXED: u32 = 3;
    let drives = unsafe { GetLogicalDrives() };
    if drives == 0 {
        return Err(format!("Could not enumerate local disks: {}", std::io::Error::last_os_error()));
    }
    Ok((b'A'..=b'Z')
        .filter(|letter| drives & (1 << (letter - b'A')) != 0)
        .map(|letter| PathBuf::from(format!("{}:\\", char::from(letter))))
        .filter(|root| {
            let wide: Vec<_> = root.as_os_str().encode_wide().chain(Some(0)).collect();
            unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) == DRIVE_FIXED }
        })
        .collect())
}

#[cfg(any(windows, test))]
fn compact_scan_path(root: &Path, path: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(root) {
        let mut parts = rel.components().take(2);
        let mut display = root.to_path_buf();
        if let Some(first) = parts.next() {
            display.push(first.as_os_str());
        }
        if let Some(second) = parts.next() {
            display.push(second.as_os_str());
        }
        return display.display().to_string();
    }
    path.display().to_string()
}

#[cfg(any(windows, test))]
fn disk_python_candidates_with_progress<'a, F>(
    root: &'a Path,
    cancel: &'a AtomicBool,
    mut on_dir: F,
) -> impl Iterator<Item = PathBuf> + 'a
where
    F: FnMut(&Path) + 'a,
{
    walkdir::WalkDir::new(root)
        .max_depth(8)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            if !entry.file_type().is_dir() {
                return true;
            }
            let name = entry.file_name();
            let skip_anywhere = [
                "$Recycle.Bin",
                "System Volume Information",
                ".git",
                "node_modules",
                "site-packages",
                "__pycache__",
                "SteamLibrary",
                "Epic Games",
                ".cargo",
                ".rustup",
                ".npm",
            ]
            .iter()
            .any(|skip| name.eq_ignore_ascii_case(skip));
            if skip_anywhere {
                return false;
            }
            if entry.depth() == 1 {
                let skip_root_os = [
                    "Windows",
                    "Recovery",
                    "PerfLogs",
                    "MSOCache",
                    "Config.Msi",
                    "$WinREAgent",
                    "$Windows.~BT",
                    "$Windows.~WS",
                ]
                .iter()
                .any(|skip| name.eq_ignore_ascii_case(skip));
                if skip_root_os {
                    return false;
                }
            }
            true
        })
        .take_while(move |_| !cancel.load(Ordering::Relaxed))
        .filter_map(Result::ok)
        .filter_map(move |entry| {
            if entry.file_type().is_dir() {
                on_dir(entry.path());
                return None;
            }
            if entry.file_type().is_file() && entry.file_name().eq_ignore_ascii_case("python.exe") {
                Some(entry.into_path())
            } else {
                None
            }
        })
}

#[cfg(test)]
fn disk_python_candidates<'a>(root: &'a Path, cancel: &'a AtomicBool) -> impl Iterator<Item = PathBuf> + 'a {
    disk_python_candidates_with_progress(root, cancel, |_| {})
}

// Resolve cancellation and a live choice atomically after all scanner threads have exited.
fn finish_discovery(
    result: Result<LocalRuntimeProbe, String>,
    state: &Arc<Mutex<RuntimeSetupSnapshot>>,
    cancel: &AtomicBool,
) -> Result<LocalRuntimeProbe, String> {
    let mut snap = state.lock().map_err(|_| "Runtime scanner lock unavailable")?;
    let probe = if let Some(candidate) = snap.requested_candidate.take() {
        cancel.store(false, Ordering::SeqCst);
        LocalRuntimeProbe::ReusableTorch(candidate)
    } else if cancel.load(Ordering::SeqCst) {
        return Err("Installation cancelled".into());
    } else {
        result?
    };
    // No more choices are shown after a successful selection; don't clone
    // the full scan result list on each idle tray poll.
    snap.candidates.clear();
    snap.phase = match &probe {
        LocalRuntimeProbe::ReusableTorch(_) => SetupPhase::Preparing,
        _ => SetupPhase::Verifying,
    };
    Ok(probe)
}

fn best_runtime(
    probes: impl IntoIterator<Item = LocalRuntimeProbe>,
    cancel: &AtomicBool,
) -> Result<LocalRuntimeProbe, String> {
    let mut fallback: Option<ReusableLocalTorch> = None;
    for probe in probes {
        if cancel.load(Ordering::SeqCst) {
            return Err("Installation cancelled".into());
        }
        match probe {
            LocalRuntimeProbe::Ready(_) => return Ok(probe),
            LocalRuntimeProbe::ReusableTorch(candidate) => {
                if fallback.as_ref().is_none_or(|old| candidate.missing.len() < old.missing.len()) {
                    fallback = Some(candidate);
                }
            }
            LocalRuntimeProbe::NotFound => {}
        }
    }
    if cancel.load(Ordering::SeqCst) {
        return Err("Installation cancelled".into());
    }
    Ok(fallback.map(LocalRuntimeProbe::ReusableTorch).unwrap_or(LocalRuntimeProbe::NotFound))
}

fn probe_local_runtime(
    backend: Option<RuntimeBackend>,
    extra_roots: &[PathBuf],
    server: &Path,
    state: &Arc<Mutex<RuntimeSetupSnapshot>>,
    cancel: &AtomicBool,
) -> Result<LocalRuntimeProbe, String> {
    if !server.is_file() {
        return Err("Audio engine files are missing".into());
    }
    let active = active_runtime();
    if let Some(runtime) = &active {
        if cached_runtime_valid(runtime, server, state, cancel) {
            // Retain the original full verification timestamp (no sliding expiry).
            return Ok(LocalRuntimeProbe::Ready(runtime.clone()));
        }
    }

    let mut seen = HashSet::new();
    let mut inspect = |python: PathBuf| -> Option<LocalRuntimeProbe> {
        if cancel.load(Ordering::Relaxed)
            || is_windows_store_stub(&python)
            || !python_has_torch_installed(&python)
            || !seen.insert(python_candidate_key(&python))
        {
            return None;
        }
        let probe = inspect_local_python(&python, server, backend, state, cancel).ok()?;
        if let LocalRuntimeProbe::ReusableTorch(candidate) = &probe {
            if let Ok(mut snap) = state.lock() {
                snap.candidates.push(candidate.clone());
            }
        }
        Some(probe)
    };

    // Try a stale/legacy activation once, before enumerating other environments.
    let previous = active.as_ref().and_then(|old| inspect(old.python.clone()));
    if let Some(LocalRuntimeProbe::Ready(mut runtime)) = previous {
        if let Some(old) = active {
            runtime.root = old.root;
        }
        return Ok(LocalRuntimeProbe::Ready(runtime));
    }
    if cancel.load(Ordering::SeqCst) {
        return Err("Installation cancelled".into());
    }
    let candidates = discover_local_python_candidates(extra_roots, state, cancel);
    let common = best_runtime(previous.into_iter().chain(candidates.into_iter().filter_map(&mut inspect)), cancel)?;
    if matches!(common, LocalRuntimeProbe::Ready(_)) {
        return Ok(common);
    }

    // Stage 2: Parallel multi-drive full-disk scan across local fixed drives.
    #[cfg(windows)]
    {
        use std::sync::atomic::{AtomicU64, AtomicUsize};
        use std::sync::mpsc;

        update_status(state, SetupPhase::ScanningDisks);
        let roots = local_fixed_drive_roots()?;
        let total_drives = roots.len();
        let scan_started = Instant::now();
        let stop_scan = AtomicBool::new(false);
        let dirs_visited = AtomicU64::new(0);
        let drives_completed = AtomicUsize::new(0);

        if let Ok(mut snap) = state.lock() {
            snap.scan_drive_total = total_drives;
            snap.scan_drive_index = usize::from(total_drives > 0);
            snap.scan_dirs_visited = 0;
            snap.scan_current_path = roots
                .first()
                .map(|r| r.display().to_string())
                .unwrap_or_default();
        }

        let found_probe = std::thread::scope(|scope| {
            let (tx, rx) = mpsc::sync_channel::<PathBuf>(16);
            let stop_ref = &stop_scan;
            let dirs_ref = &dirs_visited;
            let done_ref = &drives_completed;
            for root in &roots {
                let tx = tx.clone();
                scope.spawn(move || {
                    let mut last_tick = Instant::now();
                    let local_cancel = AtomicBool::new(false);
                    for python in disk_python_candidates_with_progress(root, &local_cancel, |dir| {
                        if cancel.load(Ordering::Relaxed) || stop_ref.load(Ordering::Relaxed) {
                            local_cancel.store(true, Ordering::Relaxed);
                            return;
                        }
                        let count = dirs_ref.fetch_add(1, Ordering::Relaxed) + 1;
                        // Bound metadata I/O bursts and avoid locking the UI snapshot on every directory.
                        if count % 128 == 0 {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        if last_tick.elapsed() >= Duration::from_millis(160) {
                            last_tick = Instant::now();
                            if let Ok(mut snap) = state.lock() {
                                snap.scan_drive_index =
                                    (done_ref.load(Ordering::Relaxed) + 1).min(total_drives);
                                snap.scan_dirs_visited = count;
                                snap.scan_current_path = compact_scan_path(root, dir);
                                snap.elapsed_secs = scan_started.elapsed().as_secs();
                            }
                        }
                    }) {
                        if cancel.load(Ordering::Relaxed) || stop_ref.load(Ordering::Relaxed) {
                            break;
                        }
                        // Pre-filter on worker threads before sending to main inspector.
                        if !is_windows_store_stub(&python) && python_has_torch_installed(&python) {
                            if tx.send(python).is_err() {
                                break;
                            }
                        }
                    }
                    let finished = done_ref.fetch_add(1, Ordering::Relaxed) + 1;
                    if let Ok(mut snap) = state.lock() {
                        snap.scan_drive_index = finished.min(total_drives);
                        snap.scan_dirs_visited = dirs_ref.load(Ordering::Relaxed);
                        snap.elapsed_secs = scan_started.elapsed().as_secs();
                    }
                });
            }
            drop(tx);

            let probes = rx.into_iter().take_while(|_| !cancel.load(Ordering::Relaxed)).filter_map(|python| {
                if let Ok(mut snap) = state.lock() {
                    snap.scan_current_path = python.display().to_string();
                    snap.elapsed_secs = scan_started.elapsed().as_secs();
                }
                inspect(python)
            });
            let result = best_runtime(std::iter::once(common).chain(probes), cancel);
            stop_ref.store(true, Ordering::Relaxed);
            result
        });

        if let Ok(mut snap) = state.lock() {
            snap.scan_dirs_visited = dirs_visited.load(Ordering::Relaxed);
            snap.elapsed_secs = scan_started.elapsed().as_secs();
        }
        found_probe
    }

    #[cfg(not(windows))]
    Ok(common)
}

#[derive(Debug, Deserialize)]
struct TorchInspectPayload {
    backend: String,
    torch_version: String,
    summary: String,
    site_packages: String,
    missing: Vec<String>,
    #[serde(default)]
    ready: bool,
    #[serde(default)]
    fingerprint: Option<String>,
}

fn runtime_probe_command(python: &Path, server: &Path) -> Command {
    let mut command = Command::new(python);
    if let Some(engine) = server.parent() {
        command.current_dir(engine);
    }
    command.env("PYTHONUTF8", "1")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("EASY_RVC_CACHE_DIR", crate::config::assets_cache_dir())
        .arg(server);
    command
}

/// Inspects a specific local `python.exe` to determine whether it is already completely ready
/// (`Ready`), has reusable GPU PyTorch missing only small audio packages (`ReusableTorch`),
/// or cannot be used (`Err`).
fn inspect_local_python(
    python: &Path,
    server: &Path,
    expected_backend: Option<RuntimeBackend>,
    state: &Arc<Mutex<RuntimeSetupSnapshot>>,
    cancel: &AtomicBool,
) -> Result<LocalRuntimeProbe, String> {
    if !server.is_file() {
        return Err("Audio engine files are missing".into());
    }
    if !python.is_file() {
        return Err(format!("Python executable not found: {}", python.display()));
    }
    if let Err(broken_home) = check_venv_home_valid(python) {
        return Err(format!("Python base interpreter is missing: {broken_home}"));
    }

    let mut command = runtime_probe_command(python, server);
    command.args(["--inspect-torch", "auto"]);

    let output = run_hidden(&mut command, Duration::from_secs(90), state, cancel)?;
    let raw_json = output
        .lines()
        .find_map(|line| line.strip_prefix("Torch inspect: "))
        .ok_or("This Python environment does not expose a compatible GPU PyTorch runtime.")?;
    let info: TorchInspectPayload = serde_json::from_str(raw_json)
        .map_err(|err| format!("Failed to parse Python inspection output: {err}"))?;

    let detected_backend = if info.backend.eq_ignore_ascii_case("rocm") {
        RuntimeBackend::Rocm
    } else if expected_backend == Some(RuntimeBackend::CudaLegacy) {
        RuntimeBackend::CudaLegacy
    } else {
        RuntimeBackend::Cuda
    };

    if info.missing.is_empty() {
        let (summary, validation) = if info.ready {
            let validation = RuntimeValidation::new(python, detected_backend, &info.summary, info.fingerprint.as_deref());
            (info.summary, validation)
        } else {
            verify_runtime(python, server, detected_backend, state, cancel)?
        };
        let root = managed_runtime_dir();
        return Ok(LocalRuntimeProbe::Ready(VerifiedRuntime {
            root,
            python: python.to_path_buf(),
            backend: Some(detected_backend),
            summary,
            validation,
        }));
    }

    let site_packages = PathBuf::from(&info.site_packages);
    if !site_packages.is_dir() {
        return Err("Could not locate site-packages for the selected Python environment.".into());
    }

    Ok(LocalRuntimeProbe::ReusableTorch(ReusableLocalTorch {
        python: python.to_path_buf(),
        site_packages,
        backend: detected_backend,
        torch_version: info.torch_version,
        missing: info.missing,
    }))
}

const GIB: u64 = 1024 * 1024 * 1024;

impl RuntimeBackend {
    pub fn required_gib(self) -> u64 {
        match self {
            Self::Cuda | Self::CudaLegacy => 10,
            Self::Rocm => 14,
        }
    }
}

#[cfg(windows)]
pub fn available_gib(root: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let existing = root.ancestors().find(|path| path.is_dir())?;
    let wide: Vec<u16> = existing.as_os_str().encode_wide().chain([0]).collect();
    let mut available = 0;
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut available), None, None) }.ok()?;
    Some(available / GIB)
}

#[cfg(not(windows))]
pub fn available_gib(_: &Path) -> Option<u64> {
    None
}

pub fn detect_gpu_plan() -> DetectedGpuPlan {
    let gpus = enumerate_hardware_gpus();
    classify_gpus(&gpus)
}

#[cfg(windows)]
fn enumerate_hardware_gpus() -> Vec<String> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
    };

    let mut out = Vec::new();
    unsafe {
        let Ok(factory): Result<IDXGIFactory1, _> = CreateDXGIFactory1() else {
            return out;
        };
        let mut idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(idx) {
            idx += 1;
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                continue;
            }
            let nul = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..nul])
                .trim()
                .to_string();
            let low = name.to_lowercase();
            if name.is_empty()
                || low.contains("microsoft basic")
                || low.contains("parsec")
                || low.contains("virtual")
                || low.contains("indirect")
                || low.contains("luminoncore")
            {
                continue;
            }
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

#[cfg(not(windows))]
fn enumerate_hardware_gpus() -> Vec<String> {
    Vec::new()
}

pub fn resolve_amd_rocm_gfx(gpu_name: &str) -> Option<&'static str> {
    let u = gpu_name.to_uppercase();

    // 1. Explicit gfx target embedded in adapter / diagnostic strings
    for known in ["GFX1201", "GFX1200", "GFX1151", "GFX1100", "GFX1101", "GFX1102"] {
        if u.contains(known) {
            return Some(match known {
                "GFX1201" => "gfx1201",
                "GFX1200" => "gfx1200",
                "GFX1151" => "gfx1151",
                "GFX1100" => "gfx1100",
                "GFX1101" => "gfx1101",
                _ => "gfx1102",
            });
        }
    }

    // 2. Exact known SKUs for optimal architecture wheel selection
    if u.contains("9070") || u.contains("R9700") {
        Some("gfx1201")
    } else if u.contains("9060") {
        Some("gfx1200")
    } else if u.contains("7900") || u.contains("W7900") || u.contains("W7800") {
        Some("gfx1100")
    } else if u.contains("7800")
        || u.contains("7700 XT")
        || u.contains("W7700")
        || u.contains("V710")
    {
        Some("gfx1101")
    } else if u.contains("7600") || u.contains("7700S") {
        Some("gfx1102")
    } else if u.contains("8060S") || u.contains("8050S") || u.contains("AI MAX") {
        Some("gfx1151")
    } else if is_amd_series(&u, &["RX 9", "PRO W9", "RADEON AI PRO R9"]) {
        // 3. Architecture-family fallback for newer RDNA 4 SKUs
        Some("gfx1201")
    } else if is_amd_series(&u, &["RX 7", "PRO W7"]) {
        // 4. Architecture-family fallback for other RDNA 3 SKUs
        Some("gfx1100")
    } else if is_amd_series(&u, &["RADEON 80"]) {
        // 5. Architecture-family fallback for Strix Halo / RDNA 3.5 APUs
        Some("gfx1151")
    } else {
        None
    }
}

fn is_amd_series(upper_gpu_name: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| {
        if let Some(pos) = upper_gpu_name.find(prefix) {
            let after = &upper_gpu_name[pos + prefix.len()..];
            after
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_digit())
        } else {
            false
        }
    })
}

fn is_legacy_nvidia(gpu_name: &str) -> bool {
    let u = gpu_name.to_uppercase();
    [
        "GTX 10", "GTX 9", "GT 1030", "MX1", "MX2", "MX3", "TITAN X", "QUADRO P", "QUADRO M",
    ]
    .iter()
    .any(|pat| u.contains(pat))
}

fn is_legacy_discrete_amd(gpu_name: &str) -> bool {
    let u = gpu_name.to_uppercase();
    ["RX 6", "RX 5", "VEGA", "RADEON VII", "PRO W6"]
        .iter()
        .any(|pat| u.contains(pat))
}

pub fn classify_gpus(gpus: &[String]) -> DetectedGpuPlan {
    if gpus.is_empty() {
        return DetectedGpuPlan {
            primary_gpu: "未检测到受支持的独立显卡".into(),
            recommended: None,
            rocm_gfx: None,
        };
    }

    // 1. Prefer NVIDIA discrete GPU
    if let Some(nv) = gpus.iter().find(|g| {
        let u = g.to_uppercase();
        u.contains("NVIDIA") || u.contains("GEFORCE") || u.contains("RTX") || u.contains("GTX")
    }) {
        let recommended = if is_legacy_nvidia(nv) {
            RuntimeBackend::CudaLegacy
        } else {
            RuntimeBackend::Cuda
        };
        return DetectedGpuPlan {
            primary_gpu: nv.clone(),
            recommended: Some(recommended),
            rocm_gfx: None,
        };
    }

    // 2. Native Windows ROCm 7 AMD GPU (RX 9000 / RX 7000 / Ryzen AI Max)
    let amd_gpus: Vec<&String> = gpus
        .iter()
        .filter(|g| {
            let u = g.to_uppercase();
            u.contains("AMD") || u.contains("RADEON")
        })
        .collect();

    for amd in &amd_gpus {
        if let Some(gfx) = resolve_amd_rocm_gfx(amd) {
            return DetectedGpuPlan {
                primary_gpu: (*amd).clone(),
                recommended: Some(RuntimeBackend::Rocm),
                rocm_gfx: Some(gfx),
            };
        }
    }

    // 3. Older discrete AMD GPU (RX 6000 / RX 5000 / Vega)
    if let Some(old_amd) = amd_gpus.iter().find(|g| is_legacy_discrete_amd(g)) {
        return DetectedGpuPlan {
            primary_gpu: (*old_amd).clone(),
            recommended: None,
            rocm_gfx: None,
        };
    }

    // 4. Integrated AMD / Intel / other -> no supported realtime GPU backend
    DetectedGpuPlan {
        primary_gpu: gpus[0].clone(),
        recommended: None,
        rocm_gfx: None,
    }
}

fn update_status(state: &Mutex<RuntimeSetupSnapshot>, phase: SetupPhase) {
    if let Ok(mut st) = state.lock() {
        st.phase = phase;
        st.elapsed_secs = 0;
        st.last_log.clear();
    }
}

#[cfg(windows)]
struct ProcessJob(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl ProcessJob {
    fn attach(child: &std::process::Child) -> windows::core::Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        unsafe {
            let job = Self(CreateJobObjectW(None, None)?);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )?;
            AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle()))?;
            Ok(job)
        }
    }
}

#[cfg(windows)]
impl Drop for ProcessJob {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

fn run_hidden(
    command: &mut Command,
    timeout: Duration,
    state: &Arc<Mutex<RuntimeSetupSnapshot>>,
    cancel: &AtomicBool,
) -> Result<String, String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("Installation cancelled".into());
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);

    let mut child = command
        .spawn()
        .map_err(|err| format!("{}: {err}", command.get_program().to_string_lossy()))?;
    #[cfg(windows)]
    let job = ProcessJob::attach(&child).ok();

    fn read_output(
        pipe: impl std::io::Read + Send + 'static,
        state: Arc<Mutex<RuntimeSetupSnapshot>>,
    ) -> std::thread::JoinHandle<Vec<String>> {
        std::thread::spawn(move || {
            let mut tail = std::collections::VecDeque::new();
            for line in BufReader::new(pipe).split(b'\n').map_while(Result::ok) {
                let line = String::from_utf8_lossy(&line);
                for line in line
                    .trim()
                    .split('\r')
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                {
                    if let Ok(mut snap) = state.lock() {
                        snap.last_log = line.chars().take(240).collect();
                    }
                    if tail.len() == 12 {
                        tail.pop_front();
                    }
                    tail.push_back(line.to_owned());
                }
            }
            tail.into()
        })
    }

    let out = read_output(child.stdout.take().unwrap(), Arc::clone(state));
    let err = read_output(child.stderr.take().unwrap(), Arc::clone(state));
    let started = Instant::now();
    let status = loop {
        let elapsed = started.elapsed();
        if let Ok(mut snap) = state.lock() {
            snap.elapsed_secs = elapsed.as_secs();
        }
        let cancelled = cancel.load(Ordering::SeqCst);
        if cancelled || elapsed >= timeout {
            #[cfg(windows)]
            drop(job);
            let _ = child.kill();
            let _ = child.wait();
            return Err(if cancelled {
                "Installation cancelled"
            } else {
                "Operation timed out"
            }
            .into());
        }
        if let Some(status) = child.try_wait().map_err(|err| err.to_string())? {
            break status;
        }
        let poll_ms = if elapsed < Duration::from_millis(500) {
            10
        } else if elapsed < Duration::from_secs(2) {
            25
        } else {
            100
        };
        std::thread::sleep(Duration::from_millis(poll_ms));
    };
    #[cfg(windows)]
    drop(job);
    let stdout = out.join().unwrap_or_default().join("\n");
    let stderr = err.join().unwrap_or_default().join("\n");
    if status.success() {
        Ok(stdout)
    } else {
        Err(format!("{status}\n{stderr}\n{stdout}")
            .trim_end()
            .to_string())
    }
}

fn run_hidden_command(
    program: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    state: &Arc<Mutex<RuntimeSetupSnapshot>>,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let mut command = Command::new(program);
    command.args(args).envs(envs.iter().copied());
    run_hidden(&mut command, Duration::from_secs(7200), state, cancel)
}

fn verify_runtime(
    python: &Path,
    server: &Path,
    backend: RuntimeBackend,
    state: &Arc<Mutex<RuntimeSetupSnapshot>>,
    cancel: &AtomicBool,
) -> Result<(String, Option<RuntimeValidation>), String> {
    if !server.is_file() {
        return Err("Audio engine files are missing".into());
    }
    let kind = match backend {
        RuntimeBackend::Cuda | RuntimeBackend::CudaLegacy => "cuda",
        RuntimeBackend::Rocm => "rocm",
    };
    let mut command = runtime_probe_command(python, server);
    command.args(["--check-runtime", kind]);
    let output = run_hidden(&mut command, Duration::from_secs(120), state, cancel)?;
    let summary = output.lines().find_map(|line| line.strip_prefix("Runtime verified: "))
        .ok_or("The audio engine returned no verification result")?;
    let digest = output.lines().find_map(|line| line.strip_prefix("Runtime fingerprint: "));
    Ok((summary.to_owned(), RuntimeValidation::new(python, backend, summary, digest)))
}

fn find_system_uv(
    state: &Arc<Mutex<RuntimeSetupSnapshot>>,
    cancel: &AtomicBool,
) -> Option<PathBuf> {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let profile = PathBuf::from(profile);
        for rel in [
            PathBuf::from(".local").join("bin").join("uv.exe"),
            PathBuf::from(".cargo").join("bin").join("uv.exe"),
        ] {
            let candidate = profile.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let candidate = PathBuf::from(local).join("uv").join("uv.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    #[cfg(windows)]
    {
        let mut cmd = Command::new("where.exe");
        cmd.arg("uv");
        if let Ok(output) = run_hidden(&mut cmd, Duration::from_secs(2), state, cancel) {
            for line in output.lines().map(str::trim).filter(|l| !l.is_empty()) {
                let candidate = PathBuf::from(line);
                if candidate.is_file() && !is_windows_store_stub(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn resolve_uv_cache_dir(runtime_dir: &Path) -> PathBuf {
    if let Ok(dir) = std::env::var("UV_CACHE_DIR") {
        let p = PathBuf::from(dir.trim());
        if p.is_dir() {
            return p;
        }
    }
    for env_var in ["LOCALAPPDATA", "APPDATA"] {
        if let Ok(base) = std::env::var(env_var) {
            let candidate = PathBuf::from(base).join("uv").join("cache");
            if candidate.is_dir() {
                return candidate;
            }
        }
    }
    runtime_dir.join("uv-cache")
}

fn paths_share_drive(a: &Path, b: &Path) -> bool {
    match (a.components().next(), b.components().next()) {
        (Some(std::path::Component::Prefix(pa)), Some(std::path::Component::Prefix(pb))) => pa
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&pb.as_os_str().to_string_lossy()),
        _ => false,
    }
}

const PYTHON_BUILD_STANDALONE_CHINA_MIRROR: &str =
    "https://registry.npmmirror.com/-/binary/python-build-standalone";

pub fn pypi_index_candidates(use_china_mirrors: bool) -> &'static [&'static str] {
    if use_china_mirrors {
        &[
            "https://mirrors.aliyun.com/pypi/simple",
            "https://pypi.tuna.tsinghua.edu.cn/simple",
            "https://pypi.org/simple",
        ]
    } else {
        &[
            "https://pypi.org/simple",
            "https://mirrors.aliyun.com/pypi/simple",
        ]
    }
}

pub fn pytorch_cuda_index_candidates(cu_tag: &str, use_china_mirrors: bool) -> Vec<String> {
    let tag = cu_tag.trim().trim_matches('/');
    let nju = format!("https://mirrors.nju.edu.cn/pytorch/whl/{tag}");
    let sjtu = format!("https://mirror.sjtu.edu.cn/pytorch-wheels/{tag}");
    let official = format!("https://download.pytorch.org/whl/{tag}");
    if use_china_mirrors {
        vec![nju, sjtu, official]
    } else {
        vec![official, nju]
    }
}

fn ensure_uv(
    tools_dir: &Path,
    download_dir: &Path,
    use_china_mirrors: bool,
    state: &Arc<Mutex<RuntimeSetupSnapshot>>,
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    let uv = tools_dir.join("uv.exe");
    if uv.is_file() {
        return Ok(uv);
    }
    if let Some(existing) = find_system_uv(state, cancel) {
        return Ok(existing);
    }
    std::fs::create_dir_all(tools_dir).map_err(|err| err.to_string())?;
    let script = r#"
        $ErrorActionPreference = 'Stop'
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        $zip = Join-Path $env:EASY_RVC_DOWNLOAD_DIR 'uv.zip'
        $extractDir = Join-Path $env:EASY_RVC_DOWNLOAD_DIR 'uv-extract'

        function Try-ExtractUvZip([string]$url) {
            if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force -ErrorAction SilentlyContinue }
            if (Test-Path -LiteralPath $extractDir) { Remove-Item -LiteralPath $extractDir -Recurse -Force -ErrorAction SilentlyContinue }
            Invoke-WebRequest -Uri $url -OutFile $zip -UseBasicParsing -TimeoutSec 120
            Expand-Archive -LiteralPath $zip -DestinationPath $extractDir -Force
            $exe = Get-ChildItem -LiteralPath $extractDir -Recurse -Filter 'uv.exe' -File | Select-Object -First 1
            if (!$exe) { throw 'The downloaded uv archive is missing uv.exe' }
            Move-Item -LiteralPath $exe.FullName -Destination $env:EASY_RVC_UV_PATH -Force
        }

        function Try-PypiUvWheel([string]$indexUrl) {
            $base = [Uri]$indexUrl
            $html = (Invoke-WebRequest -Uri $base -UseBasicParsing -TimeoutSec 20).Content
            $ms = [regex]::Matches($html, 'href="([^"]*uv-([0-9]+\.[0-9]+\.[0-9]+)-[^"]*win_amd64\.whl[^"]*)"')
            if ($ms.Count -eq 0) { throw "No win_amd64 wheel found at $indexUrl" }
            $best = $ms | ForEach-Object {
                [PSCustomObject]@{
                    Ver  = [version]$_.Groups[2].Value
                    Href = ($_.Groups[1].Value -replace '#.*$','')
                }
            } | Sort-Object Ver -Descending | Select-Object -First 1
            $wheelUrl = [Uri]::new($base, $best.Href).AbsoluteUri
            Try-ExtractUvZip $wheelUrl
        }

        $china = ($env:EASY_RVC_USE_CHINA_MIRRORS -eq '1')
        $attempts = if ($china) {
            @(
                { Try-PypiUvWheel 'https://mirrors.aliyun.com/pypi/simple/uv/' },
                { Try-PypiUvWheel 'https://pypi.tuna.tsinghua.edu.cn/simple/uv/' },
                { Try-ExtractUvZip 'https://github.com/astral-sh/uv/releases/latest/download/uv-x86_64-pc-windows-msvc.zip' }
            )
        } else {
            @(
                { Try-ExtractUvZip 'https://github.com/astral-sh/uv/releases/latest/download/uv-x86_64-pc-windows-msvc.zip' },
                { Try-PypiUvWheel 'https://mirrors.aliyun.com/pypi/simple/uv/' }
            )
        }

        $lastErr = $null
        foreach ($step in $attempts) {
            try {
                & $step
                if (Test-Path -LiteralPath $env:EASY_RVC_UV_PATH) { exit 0 }
            } catch {
                $lastErr = $_
            }
        }
        throw "Failed to download uv from all sources: $lastErr"
    "#;
    let mut command = Command::new("powershell.exe");
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("EASY_RVC_DOWNLOAD_DIR", download_dir)
        .env("EASY_RVC_UV_PATH", &uv)
        .env(
            "EASY_RVC_USE_CHINA_MIRRORS",
            if use_china_mirrors { "1" } else { "0" },
        );
    run_hidden(&mut command, Duration::from_secs(240), state, cancel)?;
    Ok(uv)
}

struct PendingEnvironment(Option<PathBuf>);

impl Drop for PendingEnvironment {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

fn short_venv_tag() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mix = ((nanos as u64) ^ ((std::process::id() as u64) << 16)) % (36 * 36 * 36 * 36);
    const CHARS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut n = mix;
    let mut buf = [b'0'; 4];
    for slot in buf.iter_mut().rev() {
        *slot = CHARS[(n % 36) as usize];
        n /= 36;
    }
    format!("v{}", std::str::from_utf8(&buf).unwrap_or("0001"))
}

fn check_rocm_path_budget(backend: RuntimeBackend, venv_dir: &Path) -> Result<(), String> {
    if backend == RuntimeBackend::Rocm {
        let len = venv_dir.as_os_str().len();
        if len > ROCM_MAX_VENV_ROOT_LEN {
            return Err(format!(
                "AMD ROCm 7 依赖路径过长（当前目录 {} 共 {len} 字符，超过 Windows MAX_PATH 安全上限 {ROCM_MAX_VENV_ROOT_LEN} 字符），请点击「更改」选择更短的路径（例如 C:\\EasyRVC-rt 或 D:\\EasyRVC-rt）。",
                venv_dir.display()
            ));
        }
    }
    Ok(())
}

const MANAGED_VENV_MARKER: &str = ".easyrvc-managed-venv";
const RUNTIME_ROOT_MARKER: &str = ".easyrvc-runtime-root";

/// Ensures user-selected runtime storage paths never dump managed venvs or cleanup logic
/// directly into a general folder such as `D:\` or `Downloads`. Appends a short dedicated
/// `EasyRVC-rt` subfolder unless the path already targets an Easy-RVC runtime directory.
pub fn normalize_runtime_root(dir: PathBuf) -> PathBuf {
    if dir.join(RUNTIME_ROOT_MARKER).is_file() {
        return dir;
    }
    let already_dedicated = dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(|name| {
            let low = name.to_ascii_lowercase();
            low == "easyrvc-rt"
                || low == "easy-rvc-rt"
                || (low == "runtime"
                    && dir
                        .parent()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                        .is_some_and(|p| p.eq_ignore_ascii_case("easyrvc")))
        })
        .unwrap_or(false);
    if already_dedicated {
        dir
    } else {
        dir.join("EasyRVC-rt")
    }
}

fn cleanup_superseded_venvs(runtime_dir: &Path, keep_venv: &Path) {
    let keep_lower = keep_venv.to_string_lossy().to_ascii_lowercase();
    if let Ok(entries) = std::fs::read_dir(runtime_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            if p.to_string_lossy().to_ascii_lowercase() == keep_lower {
                continue;
            }
            // Safety: ONLY remove directories explicitly owned by Easy-RVC via marker file.
            // Never delete arbitrary user folders such as `videos/` or `environments/`.
            if p.join(MANAGED_VENV_MARKER).is_file() {
                let _ = std::fs::remove_dir_all(&p);
            }
        }
    }
}

fn resolve_base_python_for_reuse(python_exe: &Path) -> PathBuf {
    if let Some(venv_dir) = python_exe.parent().and_then(|p| p.parent()) {
        if let Ok(text) = std::fs::read_to_string(venv_dir.join("pyvenv.cfg")) {
            for line in text.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix("home") {
                    if let Some(home) = rest.trim_start().strip_prefix('=').map(str::trim) {
                        let base = PathBuf::from(home).join("python.exe");
                        if base.is_file() {
                            return base;
                        }
                    }
                }
            }
        }
    }
    python_exe.to_path_buf()
}

fn run_uv_pip_across_indices(
    uv: &Path,
    base_args: &[&str],
    index_flag: &str,
    indices: &[&str],
    uv_envs: &[(&str, &str)],
    state: &Arc<Mutex<RuntimeSetupSnapshot>>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut last_err = String::new();
    for (idx, url) in indices.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return Err("Installation cancelled".into());
        }
        let mut args: Vec<&str> = Vec::with_capacity(base_args.len() + 2);
        args.extend_from_slice(&base_args[..2]); // "pip", "install"
        args.push(index_flag);
        args.push(url);
        args.extend_from_slice(&base_args[2..]);
        match run_hidden_command(uv, &args, uv_envs, state, cancel) {
            Ok(_) => return Ok(()),
            Err(err) => {
                if cancel.load(Ordering::SeqCst) {
                    return Err(err);
                }
                last_err = err;
                if idx + 1 < indices.len() {
                    if let Ok(mut st) = state.lock() {
                        st.last_log = format!("镜像源暂不可用，自动切换备用源 ({})…", indices[idx + 1]);
                    }
                }
            }
        }
    }
    Err(last_err)
}

fn install_aux_rvc_deps(
    uv: &Path,
    venv_py_str: &str,
    uv_envs: &[(&str, &str)],
    only_missing: Option<&[String]>,
    use_china_mirrors: bool,
    state: &Arc<Mutex<RuntimeSetupSnapshot>>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let torch_dependent = [
        "torchfcpe",
        "local-attention",
        "hyper-connections",
    ];
    let general_deps = [
        "numpy",
        "scipy",
        "sounddevice",
        "soundfile",
        "soxr",
        "webrtcvad-wheels",
        "faiss-cpu",
        "einops",
        "requests",
    ];

    let need = |pkg: &str| -> bool {
        match only_missing {
            None => true,
            Some(list) => list.iter().any(|m| m.eq_ignore_ascii_case(pkg)),
        }
    };
    let pypi_mirrors = pypi_index_candidates(use_china_mirrors);

    // Install packages that declare a `torch` dependency with `--no-deps` so PyPI can NEVER
    // replace the installed NVIDIA CUDA or AMD ROCm PyTorch build with a CPU wheel.
    let mut no_deps_args: Vec<&str> = vec!["pip", "install", "--python", venv_py_str, "--no-deps"];
    let mut no_deps_count = 0usize;
    for pkg in torch_dependent {
        if need(pkg) {
            no_deps_args.push(pkg);
            no_deps_count += 1;
        }
    }
    if no_deps_count > 0 {
        run_uv_pip_across_indices(
            uv,
            &no_deps_args,
            "--index-url",
            pypi_mirrors,
            uv_envs,
            state,
            cancel,
        )?;
    }

    let mut general_args: Vec<&str> = vec![
        "pip",
        "install",
        "--python",
        venv_py_str,
        "--no-upgrade",
    ];
    let mut general_count = 0usize;
    for pkg in general_deps {
        if need(pkg) {
            general_args.push(pkg);
            general_count += 1;
        }
    }
    if general_count > 0 {
        run_uv_pip_across_indices(
            uv,
            &general_args,
            "--index-url",
            pypi_mirrors,
            uv_envs,
            state,
            cancel,
        )?;
    }

    Ok(())
}

struct UvWorkspace {
    pending: PendingEnvironment,
    venv_dir: PathBuf,
    venv_py: PathBuf,
    uv: PathBuf,
    cache_dir: PathBuf,
    temp_dir: PathBuf,
    link_mode: &'static str,
}

fn prepare_uv_workspace(
    runtime_dir: &Path,
    backend: RuntimeBackend,
    min_free_gib: u64,
    use_china_mirrors: bool,
    state: &Arc<Mutex<RuntimeSetupSnapshot>>,
    cancel: &AtomicBool,
) -> Result<UvWorkspace, String> {
    if !runtime_dir.is_absolute() {
        return Err("The runtime folder must be an absolute path".into());
    }
    if let Some(free) = available_gib(runtime_dir) {
        if free < min_free_gib {
            return Err(format!(
                "{}: {free} GiB free, at least {min_free_gib} GiB required",
                runtime_dir.display()
            ));
        }
    }
    std::fs::create_dir_all(runtime_dir)
        .map_err(|err| format!("{}: {err}", runtime_dir.display()))?;
    let _ = std::fs::write(runtime_dir.join(RUNTIME_ROOT_MARKER), b"easy-rvc\n");
    let venv_dir = runtime_dir.join(short_venv_tag());
    check_rocm_path_budget(backend, &venv_dir)?;
    let pending = PendingEnvironment(Some(venv_dir.clone()));
    let venv_py = venv_dir.join("Scripts").join("python.exe");
    let cache_dir = resolve_uv_cache_dir(runtime_dir);
    let link_mode = if paths_share_drive(&cache_dir, &venv_dir) {
        "hardlink"
    } else {
        "copy"
    };
    let temp_dir = runtime_dir.join(".tmp");
    std::fs::create_dir_all(&temp_dir).map_err(|err| err.to_string())?;

    update_status(state, SetupPhase::DownloadingUv);
    let uv = ensure_uv(
        &runtime_dir.join("tools"),
        &temp_dir,
        use_china_mirrors,
        state,
        cancel,
    )?;
    let _ = std::fs::remove_file(temp_dir.join("uv.zip"));

    Ok(UvWorkspace {
        pending,
        venv_dir,
        venv_py,
        uv,
        cache_dir,
        temp_dir,
        link_mode,
    })
}

fn finalize_verified_runtime(
    mut ws: UvWorkspace,
    runtime_dir: &Path,
    backend: RuntimeBackend,
    server: &Path,
    state: &Arc<Mutex<RuntimeSetupSnapshot>>,
    cancel: &AtomicBool,
) -> Result<VerifiedRuntime, String> {
    update_status(state, SetupPhase::Verifying);
    let (summary, validation) = verify_runtime(&ws.venv_py, server, backend, state, cancel)?;
    if cancel.load(Ordering::SeqCst) {
        return Err("Installation cancelled".into());
    }
    let runtime = VerifiedRuntime {
        root: runtime_dir.to_owned(),
        python: ws.venv_py,
        backend: Some(backend),
        validation,
        summary,
    };
    let _ = std::fs::write(ws.venv_dir.join(MANAGED_VENV_MARKER), b"easy-rvc\n");
    activate_runtime(&runtime)?;
    ws.pending.0 = None;
    cleanup_superseded_venvs(runtime_dir, &ws.venv_dir);
    let _ = std::fs::remove_dir_all(&ws.temp_dir);
    Ok(runtime)
}

fn run_reuse_pipeline(
    candidate: &ReusableLocalTorch,
    runtime_dir: &Path,
    server: &Path,
    use_china_mirrors: bool,
    state: &Arc<Mutex<RuntimeSetupSnapshot>>,
    cancel: &AtomicBool,
) -> Result<VerifiedRuntime, String> {
    let ws = prepare_uv_workspace(
        runtime_dir,
        candidate.backend,
        1,
        use_china_mirrors,
        state,
        cancel,
    )?;
    let base_python = resolve_base_python_for_reuse(&candidate.python);
    let base_py_str = base_python.to_string_lossy();
    let cache = ws.cache_dir.to_string_lossy();
    let temp = ws.temp_dir.to_string_lossy();
    let venv = ws.venv_dir.to_string_lossy();
    let venv_py_str = ws.venv_py.to_string_lossy();
    let uv_envs = [
        ("UV_CACHE_DIR", cache.as_ref()),
        ("UV_LINK_MODE", ws.link_mode),
        ("TEMP", temp.as_ref()),
        ("TMP", temp.as_ref()),
        ("UV_HTTP_TIMEOUT", "90"),
        ("UV_NO_CONFIG", "1"),
        ("PYTHONUTF8", "1"),
    ];

    update_status(state, SetupPhase::CreatingVenv);
    run_hidden_command(
        &ws.uv,
        &["venv", "--no-python-downloads", "--python", &base_py_str, &venv],
        &uv_envs,
        state,
        cancel,
    )?;

    // Link existing local PyTorch + CUDA/ROCm site-packages via a `.pth` file so we reuse them
    // in place without copying or polluting the user's original environment.
    let overlay_site = ws.venv_dir.join("Lib").join("site-packages");
    std::fs::create_dir_all(&overlay_site).map_err(|err| err.to_string())?;
    let pth_path = overlay_site.join("easy_rvc_reused_torch.pth");
    std::fs::write(&pth_path, format!("{}\n", candidate.site_packages.display()))
        .map_err(|err| format!("Failed to link local PyTorch site-packages: {err}"))?;

    let conda_dll_dir = [candidate.python.parent(), base_python.parent()]
        .into_iter()
        .flatten()
        .map(|root| root.join("Library").join("bin"))
        .find(|dir| dir.is_dir());
    if let Some(conda_dll_dir) = conda_dll_dir {
        // Quote paths as Python string literals and retain the directory
        // handle for the interpreter lifetime, including delayed DLL imports.
        let quoted = serde_json::to_string(&conda_dll_dir.to_string_lossy())
            .map_err(|err| err.to_string())?;
        let code = format!(
            "import os\nif hasattr(os, 'add_dll_directory') and os.path.isdir({quoted}):\n    _rvc_dll_dir = os.add_dll_directory({quoted})\n"
        );
        std::fs::write(overlay_site.join("sitecustomize.py"), code)
            .map_err(|err| format!("Could not configure Conda DLL search paths: {err}"))?;
    }

    if candidate.missing.iter().any(|m| m.eq_ignore_ascii_case("torchaudio")) {
        update_status(state, SetupPhase::InstallingTorch);
        let ta_spec = format!("torchaudio=={}", candidate.torch_version);
        if candidate.backend == RuntimeBackend::Rocm {
            run_hidden_command(
                &ws.uv,
                &[
                    "pip",
                    "install",
                    "--python",
                    &venv_py_str,
                    "--no-deps",
                    "--index-url",
                    "https://repo.amd.com/rocm/whl-multi-arch/",
                    &ta_spec,
                ],
                &uv_envs,
                state,
                cancel,
            )?;
        } else {
            let cu_tag = candidate
                .torch_version
                .split('+')
                .nth(1)
                .filter(|t| t.starts_with("cu"))
                .unwrap_or("cu128");
            let mirrors = pytorch_cuda_index_candidates(cu_tag, use_china_mirrors);
            let mirror_refs: Vec<&str> = mirrors.iter().map(String::as_str).collect();
            run_uv_pip_across_indices(
                &ws.uv,
                &["pip", "install", "--python", &venv_py_str, "--no-deps", &ta_spec],
                "--index-url",
                &mirror_refs,
                &uv_envs,
                state,
                cancel,
            )?;
        }
    }

    update_status(state, SetupPhase::InstallingDeps);
    install_aux_rvc_deps(
        &ws.uv,
        &venv_py_str,
        &uv_envs,
        Some(&candidate.missing),
        use_china_mirrors,
        state,
        cancel,
    )?;
    finalize_verified_runtime(ws, runtime_dir, candidate.backend, server, state, cancel)
}

fn run_install_pipeline(
    backend: RuntimeBackend,
    rocm_gfx: Option<&'static str>,
    runtime_dir: &Path,
    server: &Path,
    use_china_mirrors: bool,
    state: &Arc<Mutex<RuntimeSetupSnapshot>>,
    cancel: &AtomicBool,
) -> Result<VerifiedRuntime, String> {
    let ws = prepare_uv_workspace(
        runtime_dir,
        backend,
        backend.required_gib(),
        use_china_mirrors,
        state,
        cancel,
    )?;
    let python_dir = runtime_dir.join(".python");
    let py_dir = python_dir.to_string_lossy();
    let cache = ws.cache_dir.to_string_lossy();
    let temp = ws.temp_dir.to_string_lossy();
    let venv = ws.venv_dir.to_string_lossy();
    let venv_py_str = ws.venv_py.to_string_lossy();
    let uv_envs = [
        ("UV_PYTHON_INSTALL_DIR", py_dir.as_ref()),
        ("UV_CACHE_DIR", cache.as_ref()),
        ("UV_LINK_MODE", ws.link_mode),
        ("TEMP", temp.as_ref()),
        ("TMP", temp.as_ref()),
        ("UV_HTTP_TIMEOUT", "90"),
        ("UV_NO_CONFIG", "1"),
        ("PYTHONUTF8", "1"),
    ];

    update_status(state, SetupPhase::CreatingVenv);
    if use_china_mirrors {
        let mut py_mirror_envs = uv_envs.to_vec();
        py_mirror_envs.push(("UV_PYTHON_INSTALL_MIRROR", PYTHON_BUILD_STANDALONE_CHINA_MIRROR));
        if let Err(err) = run_hidden_command(
            &ws.uv,
            &["venv", "--managed-python", "--python", "3.12", &venv],
            &py_mirror_envs,
            state,
            cancel,
        ) {
            if cancel.load(Ordering::SeqCst) {
                return Err(err);
            }
            if let Ok(mut st) = state.lock() {
                st.last_log = "Python 国内镜像暂不可用，正在自动回退官方源…".into();
            }
            let _ = std::fs::remove_dir_all(&ws.venv_dir);
            run_hidden_command(
                &ws.uv,
                &["venv", "--managed-python", "--python", "3.12", &venv],
                &uv_envs,
                state,
                cancel,
            )?;
        }
    } else {
        run_hidden_command(
            &ws.uv,
            &["venv", "--managed-python", "--python", "3.12", &venv],
            &uv_envs,
            state,
            cancel,
        )?;
    }

    update_status(state, SetupPhase::InstallingTorch);
    match backend {
        RuntimeBackend::Cuda => {
            let mirrors = pytorch_cuda_index_candidates("cu128", use_china_mirrors);
            let mirror_refs: Vec<&str> = mirrors.iter().map(String::as_str).collect();
            run_uv_pip_across_indices(
                &ws.uv,
                &["pip", "install", "--python", &venv_py_str, "torch", "torchaudio"],
                "--index-url",
                &mirror_refs,
                &uv_envs,
                state,
                cancel,
            )?;
        }
        RuntimeBackend::CudaLegacy => {
            let mirrors = pytorch_cuda_index_candidates("cu126", use_china_mirrors);
            let mirror_refs: Vec<&str> = mirrors.iter().map(String::as_str).collect();
            run_uv_pip_across_indices(
                &ws.uv,
                &[
                    "pip",
                    "install",
                    "--python",
                    &venv_py_str,
                    "torch==2.7.1",
                    "torchaudio==2.7.1",
                ],
                "--index-url",
                &mirror_refs,
                &uv_envs,
                state,
                cancel,
            )?;
        }
        RuntimeBackend::Rocm => {
            let gfx = rocm_gfx.ok_or("A supported AMD GPU is required for ROCm")?;
            let rocm_pkg = format!("rocm[libraries,device-{gfx}]==7.14.1");
            let torch_pkg = format!("torch[device-{gfx}]==2.11.0+rocm7.14.1");
            let pypi_mirrors = pypi_index_candidates(use_china_mirrors);
            run_uv_pip_across_indices(
                &ws.uv,
                &[
                    "pip",
                    "install",
                    "--python",
                    &venv_py_str,
                    "--index-url",
                    "https://repo.amd.com/rocm/whl-multi-arch/",
                    "--index-strategy",
                    "unsafe-best-match",
                    &rocm_pkg,
                    &torch_pkg,
                    "torchaudio==2.11.0+rocm7.14.1",
                ],
                "--extra-index-url",
                pypi_mirrors,
                &uv_envs,
                state,
                cancel,
            )?;
        }
    }

    update_status(state, SetupPhase::InstallingDeps);
    install_aux_rvc_deps(
        &ws.uv,
        &venv_py_str,
        &uv_envs,
        None,
        use_china_mirrors,
        state,
        cancel,
    )?;
    finalize_verified_runtime(ws, runtime_dir, backend, server, state, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    #[ignore = "set EASY_RVC_QA_PYTHON to a complete local GPU environment"]
    fn integration_full_gpu_probe_then_cached_probe_without_activation() {
        let python = PathBuf::from(std::env::var_os("EASY_RVC_QA_PYTHON").expect("missing GPU interpreter"));
        let server = std::env::current_dir().unwrap().join("engine/server.py");
        let mgr = RuntimeManager::new();
        let start = Instant::now();
        let LocalRuntimeProbe::Ready(runtime) =
            inspect_local_python(&python, &server, None, &mgr.state, &mgr.cancel).unwrap()
        else { panic!("incomplete runtime"); };
        let full = start.elapsed();
        let packed = serde_json::to_vec(&runtime).unwrap();
        let mut saved: VerifiedRuntime = serde_json::from_slice(&packed).unwrap();
        let start = Instant::now();
        assert!(cached_runtime_valid(&saved, &server, &mgr.state, &mgr.cancel));
        eprintln!("Full GPU probe: {full:?}; cached probe: {:?}", start.elapsed());
        saved.validation.as_mut().unwrap().fingerprint = "0".repeat(64);
        assert!(!cached_runtime_valid(&saved, &server, &mgr.state, &mgr.cancel));
    }

    #[test]
    fn runtime_validation_has_fixed_expiry_and_tracks_gpu_python_and_legacy_activation() {
        let mut runtime: VerifiedRuntime = serde_json::from_str(
            r#"{"root":"app","python":"python.exe","summary":"PyTorch 2.11 · GPU","backend":"Rocm"}"#
        ).unwrap();
        assert!(runtime.validation.is_none());
        let mut cache = RuntimeValidation::new(&runtime.python, RuntimeBackend::Rocm,
            &runtime.summary, Some(&"f".repeat(64))).unwrap();
        let gpus = vec!["RX 9070".to_owned()];
        cache.gpus = gpus.clone();
        let now = cache.verified_at;
        assert!(cache.is_current(&runtime, now, &gpus));
        assert!(!cache.is_current(&runtime, now + 86400, &gpus));
        assert!(!cache.is_current(&runtime, now - 1, &gpus));
        assert!(!cache.is_current(&runtime, now, &["other GPU".to_owned()]));
        runtime.python = "moved.exe".into();
        assert!(!cache.is_current(&runtime, now, &gpus));
        runtime.python = cache.python.clone();
        runtime.backend = Some(RuntimeBackend::Cuda);
        assert!(!cache.is_current(&runtime, now, &gpus));
        runtime.backend = Some(RuntimeBackend::Rocm);
        cache.dependencies_complete = false;
        assert!(!cache.is_current(&runtime, now, &gpus));
    }

    #[test]
    fn skip_retains_choices_and_only_the_requested_verified_candidate_interrupts_discovery() {
        let mgr = RuntimeManager::new();
        {
            let mut snap = mgr.state.lock().unwrap();
            snap.phase = SetupPhase::ScanningDisks;
            snap.candidates.push(ReusableLocalTorch {
                python: "found.exe".into(), site_packages: "site".into(),
                backend: RuntimeBackend::Cuda, torch_version: "2.10".into(),
                missing: vec!["soundfile".into()],
            });
        }
        mgr.reuse_during_scan(Path::new("unprobed.exe"));
        assert!(!mgr.cancel.load(Ordering::SeqCst));
        mgr.skip_scan();
        assert!(finish_discovery(Ok(LocalRuntimeProbe::NotFound), &mgr.state, &mgr.cancel).is_err());
        assert_eq!(mgr.snapshot().candidates.len(), 1);
        mgr.cancel.store(false, Ordering::SeqCst);
        mgr.skip_scan.store(false, Ordering::SeqCst);
        mgr.reuse_during_scan(Path::new("found.exe"));
        assert!(mgr.cancel.load(Ordering::SeqCst));
        let picked = finish_discovery(Err("cancelled".into()), &mgr.state, &mgr.cancel);
        assert!(matches!(picked, Ok(LocalRuntimeProbe::ReusableTorch(c)) if c.python == Path::new("found.exe")));
        assert!(!mgr.cancel.load(Ordering::SeqCst));
        assert_eq!(mgr.snapshot().phase, SetupPhase::Preparing);
    }

    #[test]
    fn clear_transient_probe_state_drops_stale_error_and_reuse_details_when_idle() {
        let mgr = RuntimeManager::new();
        {
            let mut snap = mgr.state.lock().unwrap();
            snap.phase = SetupPhase::Cancelled;
            snap.error = Some("invalid python".into());
            snap.reuse_details = Some("bad.exe · soundfile".into());
        }
        mgr.clear_transient_probe_state();
        let snap = mgr.snapshot();
        assert!(snap.error.is_none());
        assert!(snap.reuse_details.is_none());
    }

    #[cfg(windows)]
    #[test]
    fn discovers_portable_comfy_and_sovits_before_disk_scan() {
        let suffix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("easy-rvc-portable-scan-{suffix}"));
        let _cleanup = PendingEnvironment(Some(root.clone()));
        let paths = [root.join(r"ComfyUI_windows_portable\python_embeded\python.exe"),
            root.join(r"GPT-SoVITS\runtime\python.exe"), root.join(r"ComfyUI\.venv\Scripts\python.exe")];
        for file in &paths {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, b"").unwrap();
        }
        let mut found = Vec::new();
        push_env_root_pythons(&mut found, &mut HashSet::new(), &root);
        assert!(paths.iter().all(|p| found.contains(p)));
    }

    #[test]
    fn runtime_selection_prefers_complete_then_fewest_missing_and_honors_cancel() {
        let cancel = AtomicBool::new(false);
        let incomplete = |count| LocalRuntimeProbe::ReusableTorch(ReusableLocalTorch {
            python: "python.exe".into(), site_packages: "site-packages".into(),
            backend: RuntimeBackend::Rocm, torch_version: "2.11".into(),
            missing: vec!["missing".into(); count],
        });
        let ready = LocalRuntimeProbe::Ready(VerifiedRuntime {
            root: "runtime".into(), python: "complete.exe".into(), backend: None, summary: String::new(), validation: None,
        });
        let probes = [incomplete(1), ready].into_iter().chain(std::iter::once_with(|| panic!("late probe")));
        assert!(matches!(best_runtime(probes, &cancel), Ok(LocalRuntimeProbe::Ready(_))));
        assert!(matches!(best_runtime([incomplete(3), incomplete(1)], &cancel),
            Ok(LocalRuntimeProbe::ReusableTorch(c)) if c.missing.len() == 1));
        let interrupted = std::iter::once(incomplete(2)).chain(std::iter::from_fn(|| {
            cancel.store(true, Ordering::SeqCst);
            None
        }));
        assert!(best_runtime(interrupted, &cancel).is_err());
    }

    #[test]
    fn disk_search_finds_nested_python_and_skips_recycle_bin_windows_and_node_modules() {
        let suffix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("easy-rvc-disk-scan-{suffix}"));
        let _cleanup = PendingEnvironment(Some(root.clone()));
        let found = root.join("Other Kits").join("portable").join("Python.EXE");
        let recycled = root.join("$Recycle.Bin").join("python.exe");
        let win_dir = root.join("Windows").join("System32").join("python.exe");
        let node_mod = root.join("web").join("node_modules").join("python.exe");
        for file in [&found, &recycled, &win_dir, &node_mod] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, b"").unwrap();
        }
        let cancel = AtomicBool::new(false);
        assert_eq!(disk_python_candidates(&root, &cancel).collect::<Vec<_>>(), vec![found]);
        cancel.store(true, Ordering::Relaxed);
        assert!(disk_python_candidates(&root, &cancel).next().is_none());
    }

    #[test]
    fn uv_discovery_finds_managed_python_tools_and_cached_environments() {
        let suffix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("easy-rvc-uv-scan-{suffix}"));
        let _cleanup = PendingEnvironment(Some(root.clone()));

        let uv_py = root.join("python").join("cpython-3.12.8-windows").join("python.exe");
        let uv_tool = root.join("tools").join("rvc-cli").join("Scripts").join("python.exe");
        let uv_env = root.join("cache").join("environments-v2").join("abc123").join("Scripts").join("python.exe");
        for file in [&uv_py, &uv_tool, &uv_env] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, b"").unwrap();
        }

        let mut out = Vec::new();
        let mut seen = HashSet::new();
        push_uv_python_install_dir(&mut out, &mut seen, &root.join("python"));
        push_uv_venv_collection(&mut out, &mut seen, &root.join("tools"));
        push_uv_cache_envs(&mut out, &mut seen, &root.join("cache"));

        assert_eq!(out, vec![uv_py, uv_tool, uv_env]);
    }

    #[cfg(windows)]
    #[test]
    fn cancellation_does_not_wait_for_a_child_with_no_stdout() {
        let state = Arc::new(Mutex::new(RuntimeSetupSnapshot::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&cancel);
        let requested = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            signal.store(true, Ordering::SeqCst);
        });

        let mut child = Command::new("powershell.exe");
        child.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 10"]);
        let started = Instant::now();
        let result = run_hidden(&mut child, Duration::from_secs(8), &state, &cancel);
        requested.join().unwrap();
        assert_eq!(result.unwrap_err(), "Installation cancelled");
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn classifies_modern_and_legacy_nvidia_amd_and_unsupported_gpus() {
        let nv = classify_gpus(&[
            "Intel(R) UHD Graphics 770".into(),
            "NVIDIA GeForce RTX 4070 SUPER".into(),
        ]);
        assert_eq!(nv.recommended, Some(RuntimeBackend::Cuda));
        assert!(nv.primary_gpu.contains("4070"));

        let nv_old = classify_gpus(&["NVIDIA GeForce GTX 1060 6GB".into()]);
        assert_eq!(nv_old.recommended, Some(RuntimeBackend::CudaLegacy));

        let rx9070 = classify_gpus(&["AMD Radeon RX 9070 XT".into()]);
        assert_eq!(rx9070.recommended, Some(RuntimeBackend::Rocm));
        assert_eq!(rx9070.rocm_gfx, Some("gfx1201"));

        let rx7800 = classify_gpus(&["AMD Radeon RX 7800 XT".into()]);
        assert_eq!(rx7800.recommended, Some(RuntimeBackend::Rocm));
        assert_eq!(rx7800.rocm_gfx, Some("gfx1101"));

        let rx6750 = classify_gpus(&["AMD Radeon RX 6750 XT".into()]);
        assert_eq!(rx6750.recommended, None);

        let intel = classify_gpus(&["Intel(R) Iris(R) Xe Graphics".into()]);
        assert_eq!(intel.recommended, None);

        // Architecture-family fallbacks for newer / unlisted RDNA 4 & RDNA 3 SKUs
        assert_eq!(resolve_amd_rocm_gfx("AMD Radeon RX 9080 XT"), Some("gfx1201"));
        assert_eq!(resolve_amd_rocm_gfx("AMD Radeon PRO W9800"), Some("gfx1201"));
        assert_eq!(resolve_amd_rocm_gfx("AMD Radeon RX 7950 XTX"), Some("gfx1100"));
        assert_eq!(resolve_amd_rocm_gfx("AMD Radeon 8040S Graphics"), Some("gfx1151"));
        assert_eq!(resolve_amd_rocm_gfx("AMD Custom GPU (gfx1200)"), Some("gfx1200"));
        assert_eq!(resolve_amd_rocm_gfx("AMD Radeon RX 6800 XT"), None);
    }

    #[test]
    fn short_venv_path_stays_safely_under_windows_max_path_for_rocm() {
        let base = Path::new(r"C:\Users\69480\AppData\Local\EasyRVC\runtime");
        let venv = base.join(short_venv_tag());
        assert!(check_rocm_path_budget(RuntimeBackend::Rocm, &venv).is_ok());
        // Longest ROCm 7 Tensile library relative path is 184 chars; total must stay < 260.
        assert!(venv.as_os_str().len() + 184 < 260);

        let too_deep = Path::new(
            r"C:\Users\VeryLongWindowsAccountName\AppData\Local\EasyRVC\runtime\environments\12345-1796722409994\venv",
        );
        assert!(check_rocm_path_budget(RuntimeBackend::Rocm, too_deep).is_err());
        assert!(check_rocm_path_budget(RuntimeBackend::Cuda, too_deep).is_ok());
    }

    #[test]
    fn summarize_runtime_error_surfaces_crash_header_instead_of_tail_frames() {
        let crash = "exit code: -1\nException Code: 0xC0000005\n#0 0x1234 libhipblaslt.dll\n#1 0x5678 torch_hip.dll\n#78 KERNEL32.DLL\n#79 ntdll.dll";
        let summary = summarize_runtime_error(crash);
        assert!(summary.contains("Exception Code: 0xC0000005"));
        assert!(summary.contains("libhipblaslt.dll"));
        assert!(!summary.contains("KERNEL32.DLL"));
    }

    #[test]
    fn python_has_torch_installed_detects_venv_and_base_layouts() {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("easy-rvc-torch-check-{suffix}"));
        let venv_py = root.join("venv").join("Scripts").join("python.exe");
        let base_py = root.join("base").join("python.exe");
        std::fs::create_dir_all(venv_py.parent().unwrap()).unwrap();
        std::fs::create_dir_all(base_py.parent().unwrap()).unwrap();
        std::fs::write(&venv_py, b"").unwrap();
        std::fs::write(&base_py, b"").unwrap();

        assert!(!python_has_torch_installed(&venv_py));
        assert!(!python_has_torch_installed(&base_py));

        let venv_torch = root.join("venv").join("Lib").join("site-packages").join("torch");
        let base_torch = root.join("base").join("Lib").join("site-packages").join("torch");
        std::fs::create_dir_all(&venv_torch).unwrap();
        std::fs::create_dir_all(&base_torch).unwrap();
        std::fs::write(venv_torch.join("__init__.py"), b"").unwrap();
        std::fs::write(base_torch.join("__init__.py"), b"").unwrap();

        assert!(python_has_torch_installed(&venv_py));
        assert!(python_has_torch_installed(&base_py));

        // Also detect `.pth`-linked torch (such as Easy-RVC's own reused overlay venvs)
        let overlay_py = root.join("overlay").join("Scripts").join("python.exe");
        let overlay_site = root.join("overlay").join("Lib").join("site-packages");
        std::fs::create_dir_all(overlay_py.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&overlay_site).unwrap();
        std::fs::write(&overlay_py, b"").unwrap();
        assert!(!python_has_torch_installed(&overlay_py));
        std::fs::write(
            overlay_site.join("easy_rvc_reused_torch.pth"),
            format!("{}\n", root.join("venv").join("Lib").join("site-packages").display()),
        )
        .unwrap();
        assert!(python_has_torch_installed(&overlay_py));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn normalize_runtime_root_creates_dedicated_subfolder_for_general_dirs() {
        assert_eq!(
            normalize_runtime_root(PathBuf::from(r"D:\")),
            PathBuf::from(r"D:\EasyRVC-rt")
        );
        assert_eq!(
            normalize_runtime_root(PathBuf::from(r"C:\Users\alice\Downloads")),
            PathBuf::from(r"C:\Users\alice\Downloads\EasyRVC-rt")
        );
        // Already-dedicated paths remain idempotent
        assert_eq!(
            normalize_runtime_root(PathBuf::from(r"D:\EasyRVC-rt")),
            PathBuf::from(r"D:\EasyRVC-rt")
        );
        assert_eq!(
            normalize_runtime_root(PathBuf::from(r"C:\Users\alice\AppData\Local\EasyRVC\runtime")),
            PathBuf::from(r"C:\Users\alice\AppData\Local\EasyRVC\runtime")
        );
    }

    #[test]
    fn cleanup_superseded_venvs_never_deletes_unrelated_user_folders() {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("easy-rvc-cleanup-safe-{suffix}"));
        let videos = root.join("videos");
        let user_envs = root.join("environments");
        let old_managed = root.join("v0001");
        let keep_managed = root.join("v0002");
        std::fs::create_dir_all(&videos).unwrap();
        std::fs::create_dir_all(&user_envs).unwrap();
        std::fs::create_dir_all(&old_managed).unwrap();
        std::fs::create_dir_all(&keep_managed).unwrap();
        std::fs::write(videos.join("clip.mp4"), b"user-data").unwrap();
        std::fs::write(user_envs.join("important.txt"), b"user-data").unwrap();
        std::fs::write(old_managed.join(MANAGED_VENV_MARKER), b"easy-rvc\n").unwrap();
        std::fs::write(keep_managed.join(MANAGED_VENV_MARKER), b"easy-rvc\n").unwrap();

        cleanup_superseded_venvs(&root, &keep_managed);

        assert!(videos.join("clip.mp4").is_file(), "must never delete user videos/");
        assert!(user_envs.join("important.txt").is_file(), "must never delete user environments/");
        assert!(keep_managed.is_dir(), "must keep active venv");
        assert!(!old_managed.exists(), "should clean up superseded Easy-RVC-managed venv");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mirror_candidates_order_china_and_official_with_fallback() {
        let pypi_cn = pypi_index_candidates(true);
        assert_eq!(pypi_cn[0], "https://mirrors.aliyun.com/pypi/simple");
        assert_eq!(*pypi_cn.last().unwrap(), "https://pypi.org/simple");

        let pypi_off = pypi_index_candidates(false);
        assert_eq!(pypi_off[0], "https://pypi.org/simple");
        assert!(pypi_off.len() >= 2);

        let pt_cn = pytorch_cuda_index_candidates("cu128", true);
        assert_eq!(pt_cn[0], "https://mirrors.nju.edu.cn/pytorch/whl/cu128");
        assert_eq!(pt_cn[1], "https://mirror.sjtu.edu.cn/pytorch-wheels/cu128");
        assert_eq!(pt_cn[2], "https://download.pytorch.org/whl/cu128");

        let pt_off = pytorch_cuda_index_candidates("cu126", false);
        assert_eq!(pt_off[0], "https://download.pytorch.org/whl/cu126");
        assert_eq!(pt_off[1], "https://mirrors.nju.edu.cn/pytorch/whl/cu126");
    }
}
