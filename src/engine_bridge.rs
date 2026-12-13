use crate::app_audio::AudioApp;
use crate::runtime_setup::VerifiedRuntime;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ModelLoadState {
    #[default]
    Idle,
    Preparing,
    Loading,
    WarmingUp,
    Ready,
    Failed,
}

impl ModelLoadState {
    pub fn is_loading(self) -> bool {
        matches!(self, Self::Preparing | Self::Loading | Self::WarmingUp)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    Confirmed,
    ProcessExited,
    NoProcess,
    WriteFailed,
    TimedOut,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum EngineStatus {
    #[default]
    Idle,
    Connected,
    Message(String),
    Error(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RebindState {
    #[default]
    Idle,
    Pending,
    Bound,
    Failed { refresh: bool },
}

#[derive(Debug, Clone)]
pub struct EngineTelemetry {
    pub rebind: RebindState,
    pub monitor_stalled: bool,
    pub connected: bool,
    pub running: bool,
    pub model_load: ModelLoadState,
    pub model_stage_detail: Option<String>,
    pub model_load_started_at: Option<Instant>,
    pub model_error: Option<String>,
    pub engine_crashed: bool,
    pub lost_device: Option<String>,
    pub input_device: Option<String>,
    pub monitor_device: Option<String>,
    pub torch_available: bool,
    pub gpu_name: Option<String>,
    pub rms_db: f32,
    pub gated: bool,
    pub latency_ms: f32,
    pub model_vram_mb: f32,
    pub sfx_playing: bool,
    pub sfx_path: Option<String>,
    pub sfx_playback_id: u64,
    pub sfx_finished: bool,
    pub status: EngineStatus,
    pub last_error: Option<String>,
    pub error_seq: u64,
    request_id: u64,
    stop_ack_request_id: u64,
    process_id: Option<u32>,
    process_exited_for_pid: Option<u32>,
    audio_process_id: Option<u32>,
    starting: bool,
}

impl Default for EngineTelemetry {
    fn default() -> Self {
        Self {
            connected: false,
            running: false,
            model_load: ModelLoadState::Idle,
            model_stage_detail: None,
            model_load_started_at: None,
            model_error: None,
            engine_crashed: false,
            rebind: RebindState::Idle,
            monitor_stalled: false,
            lost_device: None,
            input_device: None,
            monitor_device: None,
            torch_available: false,
            gpu_name: None,
            rms_db: -90.0,
            gated: true,
            latency_ms: 0.0,
            model_vram_mb: 0.0,
            sfx_playing: false,
            sfx_path: None,
            sfx_playback_id: 0,
            sfx_finished: false,
            status: EngineStatus::Idle,
            last_error: None,
            error_seq: 0,
            request_id: 0,
            stop_ack_request_id: 0,
            process_id: None,
            process_exited_for_pid: None,
            audio_process_id: None,
            starting: false,
        }
    }
}

impl EngineTelemetry {
    pub fn request_id(&self) -> u64 {
        self.request_id
    }

    pub fn stop_ack_request_id(&self) -> u64 {
        self.stop_ack_request_id
    }

    pub fn audio_process_id(&self) -> Option<u32> {
        self.audio_process_id.or(self.process_id)
    }
}

pub struct StartEngineParams {
    pub model_path: String,
    pub index_path: String,
    pub input_device: Option<String>,
    pub input_device_id: Option<String>,
    pub output_device: Option<String>,
    pub output_device_id: Option<String>,
    pub virtual_output: bool,
    pub monitor_device: Option<String>,
    pub monitor_device_id: Option<String>,
    pub pitch: i32,
    pub f0_method: String,
    pub index_rate: f32,
    pub latency_mode: String,
    pub threshold_db: f32,
    pub vad_enabled: bool,
    pub monitor_enabled: bool,
    pub voice_enabled: bool,
    pub sfx_volume: f32,
    pub sfx_monitor: bool,
    pub hf_endpoint: String,
}

struct ChildHandle {
    child: Child,
    stdin_tx: Sender<Value>,
    writer_failed: Arc<AtomicBool>,
}

enum StopDispatch {
    Sent(u64),
    Done(u64, StopOutcome),
}

pub struct EngineBridge {
    telemetry: Arc<Mutex<EngineTelemetry>>,
    logs: Arc<Mutex<VecDeque<String>>>,
    stop_cv: Arc<Condvar>,
    handle: Arc<Mutex<Option<ChildHandle>>>,
    runtime: Mutex<Option<VerifiedRuntime>>,
    hf_endpoint: Mutex<String>,
}

impl EngineBridge {
    pub fn new() -> Self {
        Self {
            telemetry: Arc::new(Mutex::new(EngineTelemetry::default())),
            logs: Arc::new(Mutex::new(VecDeque::with_capacity(40))),
            stop_cv: Arc::new(Condvar::new()),
            handle: Arc::new(Mutex::new(None)),
            runtime: Mutex::new(None),
            hf_endpoint: Mutex::new(
                crate::config::DownloadMirror::Auto.hf_endpoint().to_string(),
            ),
        }
    }

    pub fn set_hf_endpoint(&self, endpoint: &str) {
        if let Ok(mut guard) = self.hf_endpoint.lock() {
            *guard = endpoint.to_string();
        }
    }

    pub fn snapshot(&self) -> EngineTelemetry {
        self.telemetry
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn recent_logs(&self) -> Vec<String> {
        self.logs
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn last_log(&self) -> Option<String> {
        self.logs.lock().ok().and_then(|g| g.back().cloned())
    }

    fn push_log(logs: &Arc<Mutex<VecDeque<String>>>, line: String) {
        if let Ok(mut q) = logs.lock() {
            if q.len() >= 40 {
                q.pop_front();
            }
            q.push_back(line);
        }
    }

    fn candidate_roots() -> Vec<PathBuf> {
        crate::config::candidate_app_roots()
    }

    pub fn set_runtime(&self, runtime: VerifiedRuntime) {
        if let Ok(mut active) = self.runtime.lock() {
            *active = Some(runtime);
        }
    }

    pub fn verified_runtime(&self) -> Option<VerifiedRuntime> {
        self.runtime.lock().ok()?.clone()
    }

    pub fn resolve_server_script() -> PathBuf {
        for root in Self::candidate_roots() {
            let p = root.join("engine").join("server.py");
            if p.is_file() {
                return p;
            }
        }
        PathBuf::from("engine").join("server.py")
    }

    pub fn ensure_spawned(&self) -> Result<(), String> {
        let mut guard = self.handle.lock().map_err(|_| "IPC 锁异常".to_string())?;
        if let Some(h) = guard.as_mut() {
            if h.child.try_wait().ok().flatten().is_none() {
                return Ok(());
            }
        }

        let runtime = self.verified_runtime().ok_or(
            "推理环境尚未通过检查，请在设置中完成初始化 / Complete runtime setup in Settings first",
        )?;
        let py = runtime.python;
        let script = Self::resolve_server_script();
        if !script.is_file() {
            return Err(format!("找不到实时音频引擎脚本: {}", script.display()));
        }

        let mut cmd = Command::new(&py);
        if let Some(engine_dir) = script.parent() {
            cmd.current_dir(engine_dir);
        }
        let cache_dir = crate::config::assets_cache_dir();
        let _ = std::fs::create_dir_all(&cache_dir);
        let hf_endpoint = self
            .hf_endpoint
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| crate::config::DownloadMirror::Auto.hf_endpoint().to_string());
        cmd.env("PYTHONUTF8", "1")
            .env("PYTHONIOENCODING", "utf-8")
            .env("EASY_RVC_CACHE_DIR", &cache_dir)
            .env("EASY_RVC_HF_ENDPOINT", &hf_endpoint)
            .arg("-u")
            .arg(&script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("启动 Python 音频引擎失败 ({}): {e}", py.display()))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "无法打开引擎 stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "无法打开引擎 stdout".to_string())?;
        let stderr = child.stderr.take();
        let pid = child.id();
        if let Ok(mut t) = self.telemetry.lock() {
            t.process_id = Some(pid);
            t.process_exited_for_pid = None;
            t.audio_process_id = None;
            t.connected = false;
            t.engine_crashed = false;
        }
        if let Ok(mut q) = self.logs.lock() {
            q.clear();
        }

        // Dedicated non-blocking stdin writer thread so UI calls never stall on pipe backpressure.
        let (stdin_tx, stdin_rx) = mpsc::channel::<Value>();
        let writer_failed = Arc::new(AtomicBool::new(false));
        let writer_failed_bg = Arc::clone(&writer_failed);
        std::thread::Builder::new()
            .name("engine-stdin-writer".into())
            .spawn(move || {
                let mut stdin = stdin;
                let mut pending = None;
                while let Some(line) = Self::next_command(&stdin_rx, &mut pending) {
                    if writeln!(stdin, "{line}").is_err() || stdin.flush().is_err() {
                        writer_failed_bg.store(true, Ordering::Release);
                        break;
                    }
                }
            })
            .map_err(|e| format!("Failed to spawn engine writer thread: {e}"))?;

        let telem_out = Arc::clone(&self.telemetry);
        let logs_out = Arc::clone(&self.logs);
        let stop_cv_out = Arc::clone(&self.stop_cv);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut raw = Vec::new();
            loop {
                raw.clear();
                match reader.read_until(b'\n', &mut raw) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&raw);
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                                Self::apply_event_notifying(
                                    &telem_out,
                                    Some(&logs_out),
                                    Some(&stop_cv_out),
                                    pid,
                                    &v,
                                );
                            }
                        }
                    }
                }
            }
            Self::handle_stdout_eof(&telem_out, Some(&logs_out), Some(&stop_cv_out), pid);
        });

        if let Some(err_stream) = stderr {
            let telem_err = Arc::clone(&self.telemetry);
            let logs_err = Arc::clone(&self.logs);
            std::thread::spawn(move || {
                let mut reader = BufReader::new(err_stream);
                let mut raw = Vec::new();
                loop {
                    raw.clear();
                    match reader.read_until(b'\n', &mut raw) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let line = String::from_utf8_lossy(&raw).trim().to_string();
                            if !line.is_empty() {
                                let same_pid = telem_err
                                    .lock()
                                    .map(|t| t.process_id == Some(pid))
                                    .unwrap_or(false);
                                if !same_pid {
                                    return;
                                }
                                Self::push_log(&logs_err, line);
                            }
                        }
                    }
                }
            });
        }

        *guard = Some(ChildHandle {
            child,
            stdin_tx,
            writer_failed,
        });
        Ok(())
    }

    fn handle_stdout_eof(
        telemetry: &Arc<Mutex<EngineTelemetry>>,
        logs: Option<&Arc<Mutex<VecDeque<String>>>>,
        stop_cv: Option<&Condvar>,
        pid: u32,
    ) {
        let last_log = logs
            .and_then(|q| q.lock().ok())
            .and_then(|q| q.back().cloned());
        if let Ok(mut t) = telemetry.lock() {
            if t.process_id != Some(pid) {
                return;
            }
            let was_in_use = t.running || t.starting || t.lost_device.is_some();
            t.connected = false;
            t.rebind = RebindState::Idle;
            t.monitor_stalled = false;
            t.lost_device = None;
            t.running = false;
            t.starting = false;
            t.process_exited_for_pid = Some(pid);
            t.input_device = None;
            t.monitor_device = None;
            if t.model_load.is_loading() || t.model_load == ModelLoadState::Ready {
                t.model_load = ModelLoadState::Failed;
                t.model_stage_detail = None;
                t.model_load_started_at = None;
                t.engine_crashed = true;
                t.model_error = last_log.clone();
            }
            t.rms_db = -90.0;
            t.gated = true;
            t.model_vram_mb = 0.0;
            if was_in_use && t.last_error.is_none() && t.model_load != ModelLoadState::Failed {
                t.engine_crashed = true;
                t.last_error = last_log.or_else(|| Some("Engine process exited unexpectedly".into()));
                t.error_seq += 1;
            }
            if let Some(cv) = stop_cv {
                cv.notify_all();
            }
        }
    }

    #[cfg(test)]
    fn apply_event(telemetry: &Arc<Mutex<EngineTelemetry>>, pid: u32, v: &Value) {
        Self::apply_event_notifying(telemetry, None, None, pid, v);
    }

    fn apply_event_notifying(
        telemetry: &Arc<Mutex<EngineTelemetry>>,
        logs: Option<&Arc<Mutex<VecDeque<String>>>>,
        stop_cv: Option<&Condvar>,
        pid: u32,
        v: &Value,
    ) {
        let Ok(mut t) = telemetry.lock() else {
            return;
        };
        let request = v.get("request_id").and_then(Value::as_u64);
        if t.process_id != Some(pid) || request.is_some_and(|id| id != t.request_id) {
            return;
        }
        let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
        let rebind_ack = matches!(kind, "audio_rebound" | "audio_rebind_failed");
        if (rebind_ack && (t.rebind != RebindState::Pending || request != Some(t.request_id)))
            || (kind == "device_lost" && (request != Some(t.request_id) || !(t.running || t.starting)))
            || (t.lost_device.is_some() && !rebind_ack && !matches!(kind, "log" | "ready" | "error"))
        {
            return;
        }
        let current_sound = v.get("sfx_playback_id").and_then(Value::as_u64) == Some(t.sfx_playback_id);
        match kind {
            "ready" => {
                t.connected = true;
                t.audio_process_id = v.get("pid").and_then(Value::as_u64)
                    .and_then(|pid| u32::try_from(pid).ok());
                t.torch_available = v
                    .get("torch_available")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false);
                t.gpu_name = v
                    .get("gpu_name")
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string());
                t.status = EngineStatus::Connected;
            }
            "metrics" => {
                if let Some(db) = v.get("rms_db").and_then(|x| x.as_f64()) {
                    t.rms_db = db as f32;
                }
                if let Some(g) = v.get("gated").and_then(|x| x.as_bool()) {
                    t.gated = g;
                }
                if let Some(ms) = v.get("latency_ms").and_then(|x| x.as_f64()) {
                    t.latency_ms = ms as f32;
                }
                if let Some(mb) = v.get("model_vram_mb").and_then(|x| x.as_f64()) {
                    t.model_vram_mb = mb as f32;
                }
                if current_sound && !t.sfx_finished {
                    t.sfx_path = v.get("sfx_path").and_then(Value::as_str).map(str::to_owned);
                    t.sfx_playing = t.sfx_path.is_some();
                    t.sfx_finished = !t.sfx_playing;
                }
            }
            "audio_rebound" => {
                t.rebind = RebindState::Bound;
                t.running = true;
                t.lost_device = None;
                let name = v.get("name").and_then(Value::as_str).map(str::to_owned);
                match v.get("device").and_then(Value::as_str) {
                    Some("input") => t.input_device = name,
                    Some("monitor") => {
                        t.monitor_device = name;
                        t.monitor_stalled = false;
                    }
                    _ => {}
                }
            }
            "audio_rebind_failed" => {
                let refresh = v["refresh"].as_bool().unwrap_or(false);
                let running = v["running"].as_bool().unwrap_or(false);
                let device = v["device"].as_str().unwrap_or("input");
                t.rebind = RebindState::Failed { refresh };
                t.running = running;
                if !t.running {
                    t.lost_device = Some(device.to_owned());
                }
                if let Some(msg) = v["message"].as_str() {
                    if let Some(log_buf) = logs {
                        Self::push_log(log_buf, format!("Audio rebind ({device}) failed: {msg}"));
                    }
                    // Recoverable PortAudio-snapshot misses (refresh=true) and non-fatal optional
                    // monitor misses stay in engine logs instead of spamming persistent UI error banners.
                    if !running && !refresh {
                        t.last_error = Some(msg.to_owned());
                        t.error_seq += 1;
                    }
                }
            }
            "monitor_status" if request == Some(t.request_id) => {
                t.monitor_stalled = v["stalled"].as_bool().unwrap_or(false);
            }
            "device_lost" => {
                t.lost_device = Some(v.get("device").and_then(Value::as_str).unwrap_or("audio").into());
                t.running = false;
                t.starting = false;
                t.rms_db = -90.0;
                t.gated = true;
                t.latency_ms = 0.0;
                t.sfx_playing = false;
                t.sfx_finished = false;
                t.sfx_path = None;
                if v["retained"].as_bool() != Some(true) {
                    t.model_load = ModelLoadState::Idle;
                }
                t.model_stage_detail = None;
                t.model_load_started_at = None;
            }
            "state" => {
                t.running = v.get("running").and_then(|x| x.as_bool()).unwrap_or(false);
                t.starting = false;
                if let Some(device) = v.get("input_device") {
                    t.input_device = device.as_str().map(str::to_owned);
                }
                if let Some(device) = v.get("monitor_device") {
                    t.monitor_device = device.as_str().map(str::to_owned);
                }
                if let Some(mb) = v.get("model_vram_mb").and_then(|x| x.as_f64()) {
                    t.model_vram_mb = mb as f32;
                }
                if let Some(msg) = v.get("message").and_then(|x| x.as_str()) {
                    t.status = EngineStatus::Message(msg.to_string());
                }
                if !t.running {
                    let stopped_ack = v
                        .get("stopped_ack")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let matching_request_id = v
                        .get("request_id")
                        .and_then(Value::as_u64)
                        .filter(|&id| id == t.request_id);
                    if stopped_ack {
                        if let Some(ack_id) = matching_request_id {
                            t.stop_ack_request_id = t.stop_ack_request_id.max(ack_id);
                            if let Some(cv) = stop_cv {
                                cv.notify_all();
                            }
                        }
                    }
                    t.input_device = None;
                    t.monitor_device = None;
                    t.sfx_playing = false;
                    t.sfx_path = None;
                    t.rms_db = -90.0;
                    t.gated = true;
                    t.latency_ms = 0.0;
                    t.model_vram_mb = v.get("model_vram_mb").and_then(Value::as_f64).unwrap_or(0.0) as f32;
                }
            }
            "model_progress" => {
                let state = match v.get("stage").and_then(Value::as_str) {
                    Some("preparing") => ModelLoadState::Preparing,
                    Some("loading") => ModelLoadState::Loading,
                    Some("warming_up") => ModelLoadState::WarmingUp,
                    Some("ready") => ModelLoadState::Ready,
                    Some("failed") => ModelLoadState::Failed,
                    _ => return,
                };
                t.model_error = if state == ModelLoadState::Failed {
                    v.get("message")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|message| !message.is_empty())
                        .map(str::to_owned)
                } else {
                    None
                };
                t.model_stage_detail = if state.is_loading() {
                    v.get("detail")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or_else(|| {
                            if t.model_load == state {
                                t.model_stage_detail.clone()
                            } else {
                                None
                            }
                        })
                } else {
                    None
                };
                if state.is_loading() {
                    if t.model_load_started_at.is_none() {
                        t.model_load_started_at = Some(Instant::now());
                    }
                } else {
                    t.model_load_started_at = None;
                }
                t.model_load = state;
            }
            "sfx_started" if current_sound && !t.sfx_finished => {
                t.sfx_playing = true;
                t.sfx_path = v
                    .get("path")
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string());
            }
            "sfx_finished" if current_sound && request == Some(t.request_id) => {
                t.sfx_playing = false;
                t.sfx_path = None;
                t.sfx_finished = true;
            }
            "sfx_failed" if current_sound => {
                t.sfx_playing = false;
                t.sfx_path = None;
                t.sfx_finished = true;
                t.last_error = v.get("message").and_then(Value::as_str).map(str::to_owned);
                if t.last_error.is_some() {
                    t.error_seq += 1;
                }
            }
            "sfx_stopped" if current_sound => {
                t.sfx_playing = false;
                t.sfx_path = None;
            }
            "log" => {
                if let Some(msg) = v.get("message").and_then(|x| x.as_str()) {
                    t.status = EngineStatus::Message(msg.to_string());
                    if let Some(log_buf) = logs {
                        Self::push_log(log_buf, msg.to_string());
                    }
                }
            }
            "error" => {
                if let Some(msg) = v.get("message").and_then(|x| x.as_str()) {
                    t.last_error = Some(msg.to_string());
                    t.error_seq += 1;
                    t.status = EngineStatus::Error(msg.to_string());
                }
            }
            _ => {}
        }
    }

    pub fn send(&self, payload: Value) -> Result<(), String> {
        self.ensure_spawned()?;
        let mut guard = self.handle.lock().map_err(|_| "IPC 锁异常".to_string())?;
        let Some(h) = guard.as_mut() else {
            return Err("音频引擎未启动".into());
        };
        Self::write_command(h, payload)
    }

    // Coalesce only adjacent slider updates already queued behind pipe
    // backpressure. Never cross a start, rebind, stop or playback boundary.
    fn next_command(rx: &mpsc::Receiver<Value>, pending: &mut Option<Value>) -> Option<Value> {
        let mut value = pending.take().or_else(|| rx.recv().ok())?;
        if value["cmd"] == "update" {
            for next in rx.try_iter().take(63) {
                if next["cmd"] != "update" {
                    *pending = Some(next);
                    break;
                }
                if let (Some(fields), Value::Object(patch)) = (value.as_object_mut(), next) {
                    fields.extend(patch);
                }
            }
        }
        Some(value)
    }

    fn write_command(handle: &mut ChildHandle, payload: Value) -> Result<(), String> {
        if handle.writer_failed.load(Ordering::Acquire) {
            return Err("Failed to send command to engine: stdin writer closed".into());
        }
        handle
            .stdin_tx
            .send(payload)
            .map_err(|e| format!("Failed to queue engine command: {e}"))
    }

    pub fn start_stream(&self, params: StartEngineParams) -> Result<u64, String> {
        if self.verified_runtime().is_none() {
            return Err(
                "尚未配置显卡推理环境，请先完成初始化 / Complete GPU runtime setup first".into(),
            );
        }
        let has_model = !params.model_path.is_empty();
        let request_id = {
            let mut t = self.telemetry.lock().map_err(|_| "IPC 锁异常".to_string())?;
            t.request_id += 1;
            t.sfx_playback_id += 1;
            t.last_error = None;
            t.running = false;
            t.starting = true;
            t.input_device = None;
            t.monitor_device = None;
            t.sfx_playing = false;
            t.sfx_path = None;
            t.sfx_finished = false;
            t.model_error = None;
            t.engine_crashed = false;
            t.rebind = RebindState::Idle;
            t.monitor_stalled = false;
            t.lost_device = None;
            t.model_stage_detail = None;
            t.model_load_started_at = if has_model { Some(Instant::now()) } else { None };
            t.model_load = if has_model {
                ModelLoadState::Preparing
            } else {
                ModelLoadState::Idle
            };
            t.model_vram_mb = 0.0;
            t.latency_ms = 0.0;
            t.request_id
        };
        let result = self.send(json!({
            "cmd": "start",
            "request_id": request_id,
            "model_path": params.model_path,
            "index_path": params.index_path,
            "input_device": params.input_device,
            "input_device_id": params.input_device_id,
            "output_device": params.output_device,
            "output_device_id": params.output_device_id,
            "virtual_output": params.virtual_output,
            "monitor_device": params.monitor_device,
            "monitor_device_id": params.monitor_device_id,
            "pitch": params.pitch,
            "f0_method": params.f0_method,
            "index_rate": params.index_rate,
            "latency_mode": params.latency_mode,
            "threshold_db": params.threshold_db,
            "vad_enabled": params.vad_enabled,
            "monitor_enabled": params.monitor_enabled,
            "voice_enabled": params.voice_enabled,
            "sfx_volume": params.sfx_volume,
            "sfx_monitor": params.sfx_monitor,
            "hf_endpoint": params.hf_endpoint,
        }));
        if let Err(error) = &result {
            if let Ok(mut t) = self.telemetry.lock() {
                if t.request_id == request_id {
                    t.starting = false;
                    if has_model {
                        t.model_load = ModelLoadState::Failed;
                        t.model_stage_detail = None;
                        t.model_load_started_at = None;
                        t.model_error = Some(error.clone());
                    }
                }
            }
        }
        result.map(|()| request_id)
    }

    pub fn rebind_audio(
        &self,
        previous: u64,
        kind: &str,
        target: Option<&crate::win_audio::AudioEndpoint>,
    ) -> Result<u64, String> {
        let mut guard = self.handle.lock().map_err(|_| "IPC 锁异常".to_string())?;
        let handle = guard.as_mut().ok_or("音频引擎未启动")?;
        let mut state = self.telemetry.lock().map_err(|_| "IPC 锁异常".to_string())?;
        if state.request_id != previous || !state.connected || state.rebind == RebindState::Pending
            || state.model_load != ModelLoadState::Ready
        {
            return Err("Audio session changed".into());
        }
        let request = previous + 1;
        Self::write_command(handle, json!({
            "cmd": "rebind_audio", "request_id": request, "previous_request_id": previous,
            "device": kind, "name": target.map(|d| &d.name), "endpoint_id": target.map(|d| &d.id),
        }))?;
        state.request_id = request;
        state.rebind = RebindState::Pending;
        Ok(request)
    }

    pub fn cancel_pending_rebind(&self, request_id: u64) {
        if let Ok(mut state) = self.telemetry.lock() {
            if state.request_id == request_id && state.rebind == RebindState::Pending {
                state.rebind = RebindState::Idle;
            }
        }
    }

    pub fn update_live(&self, patch: Value) {
        let mut map = match patch {
            Value::Object(m) => m,
            _ => return,
        };
        map.insert("cmd".into(), Value::String("update".into()));
        let _ = self.send(Value::Object(map));
    }

    pub fn play_sfx(
        &self,
        path: &str,
        local_only: bool,
        monitor: bool,
        clip_gain: f32,
    ) -> Result<(), String> {
        self.play_soundpad(json!({
            "cmd": "play_sfx",
            "path": path,
            "local_only": local_only,
            "monitor": monitor,
            "clip_gain": clip_gain.clamp(0.2, 2.0),
        }))
    }

    pub fn play_app_audio(&self, app: &AudioApp) -> Result<(), String> {
        let helper = std::env::current_exe().map_err(|error| error.to_string())?;
        self.play_soundpad(json!({
            "cmd": "play_app_audio", "pid": app.pid, "name": app.name,
            "helper": helper.to_string_lossy(),
        }))
    }

    fn play_soundpad(&self, mut command: Value) -> Result<(), String> {
        let playback_id = {
            let mut t = self.telemetry.lock().map_err(|_| "IPC 锁异常".to_string())?;
            t.sfx_playback_id += 1;
            t.sfx_playing = false;
            t.sfx_path = None;
            t.sfx_finished = false;
            t.sfx_playback_id
        };
        command["sfx_playback_id"] = json!(playback_id);
        let result = self.send(command);
        if result.is_err() {
            if let Ok(mut t) = self.telemetry.lock() {
                if t.sfx_playback_id == playback_id {
                    t.sfx_finished = true;
                }
            }
        }
        result
    }

    pub fn stop_sfx(&self) {
        let playback_id = {
            let Ok(mut telemetry) = self.telemetry.lock() else {
                return;
            };
            telemetry.sfx_playback_id += 1;
            telemetry.sfx_playing = false;
            telemetry.sfx_path = None;
            telemetry.sfx_finished = false;
            telemetry.sfx_playback_id
        };
        if let Ok(mut handle) = self.handle.lock() {
            if let Some(handle) = handle.as_mut() {
                let _ = Self::write_command(handle, json!({
                    "cmd": "stop_sfx", "sfx_playback_id": playback_id,
                }));
            }
        }
    }

    pub fn stop_stream_keep_cache(&self) {
        let _ = self.stop_stream_inner(false, true);
    }

    pub fn stop_stream_and_wait(&self, timeout: Duration) -> (u64, StopOutcome) {
        self.stop_stream_and_wait_inner(false, timeout)
    }

    pub fn stop_failed_stream_and_wait(&self, timeout: Duration) -> (u64, StopOutcome) {
        self.stop_stream_and_wait_inner(true, timeout)
    }

    fn stop_stream_and_wait_inner(
        &self,
        preserve_model_status: bool,
        timeout: Duration,
    ) -> (u64, StopOutcome) {
        match self.stop_stream_inner(preserve_model_status, false) {
            StopDispatch::Sent(request_id) => {
                let mut outcome = self.wait_for_stop(request_id, timeout);
                if outcome == StopOutcome::TimedOut {
                    if let Ok(mut guard) = self.handle.lock() {
                        if guard
                            .as_mut()
                            .is_some_and(|h| matches!(h.child.try_wait(), Ok(Some(_))))
                        {
                            outcome = StopOutcome::ProcessExited;
                        }
                    }
                }
                (request_id, outcome)
            }
            StopDispatch::Done(request_id, outcome) => (request_id, outcome),
        }
    }

    pub fn is_child_alive(&self) -> bool {
        if let Ok(mut guard) = self.handle.lock() {
            if let Some(h) = guard.as_mut() {
                return matches!(h.child.try_wait(), Ok(None));
            }
        }
        false
    }

    fn is_process_confirmed_exited(
        &self,
        expected_pid: Option<u32>,
        eof_pid: Option<u32>,
    ) -> bool {
        let Some(pid) = expected_pid else {
            return false;
        };
        if let Ok(mut guard) = self.handle.lock() {
            if let Some(h) = guard.as_mut() {
                if h.child.id() == pid {
                    return matches!(h.child.try_wait(), Ok(Some(_)));
                }
            }
        }
        eof_pid == Some(pid)
    }

    pub fn wait_for_stop(&self, request_id: u64, timeout: Duration) -> StopOutcome {
        let deadline = Instant::now() + timeout;
        let Ok(mut guard) = self.telemetry.lock() else {
            return StopOutcome::TimedOut;
        };
        let expected_pid = guard.process_id;
        loop {
            if guard.stop_ack_request_id >= request_id {
                return StopOutcome::Confirmed;
            }
            if expected_pid.is_some()
                && guard.process_exited_for_pid == expected_pid
                && self.is_process_confirmed_exited(expected_pid, guard.process_exited_for_pid)
            {
                return StopOutcome::ProcessExited;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return StopOutcome::TimedOut;
            };
            if remaining.is_zero() {
                return StopOutcome::TimedOut;
            }
            let Ok((next, wait_res)) = self.stop_cv.wait_timeout(guard, remaining) else {
                return StopOutcome::TimedOut;
            };
            guard = next;
            if guard.stop_ack_request_id >= request_id {
                return StopOutcome::Confirmed;
            }
            if expected_pid.is_some()
                && guard.process_exited_for_pid == expected_pid
                && self.is_process_confirmed_exited(expected_pid, guard.process_exited_for_pid)
            {
                return StopOutcome::ProcessExited;
            }
            if wait_res.timed_out() {
                return StopOutcome::TimedOut;
            }
        }
    }

    pub fn clear_model_failure(&self) {
        if let Ok(mut telemetry) = self.telemetry.lock() {
            if telemetry.model_load == ModelLoadState::Failed || telemetry.engine_crashed {
                telemetry.model_load = ModelLoadState::Idle;
                telemetry.model_error = None;
                telemetry.engine_crashed = false;
            }
        }
    }

    fn stop_stream_inner(&self, preserve_model_status: bool, keep_cache: bool) -> StopDispatch {
        let request_id = {
            let Ok(mut t) = self.telemetry.lock() else {
                return StopDispatch::Done(0, StopOutcome::WriteFailed);
            };
            t.request_id += 1;
            t.sfx_playback_id += 1;
            t.running = false;
            t.rebind = RebindState::Idle;
            t.monitor_stalled = false;
            t.lost_device = None;
            t.starting = false;
            t.input_device = None;
            t.monitor_device = None;
            t.sfx_playing = false;
            t.sfx_path = None;
            t.sfx_finished = false;
            if !preserve_model_status {
                t.model_load = ModelLoadState::Idle;
                t.model_stage_detail = None;
                t.model_load_started_at = None;
                t.model_error = None;
            }
            t.request_id
        };
        let Ok(mut guard) = self.handle.lock() else {
            return StopDispatch::Done(request_id, StopOutcome::WriteFailed);
        };
        let Some(handle) = guard.as_mut() else {
            return StopDispatch::Done(request_id, StopOutcome::NoProcess);
        };
        let pid = handle.child.id();
        match handle.child.try_wait() {
            Ok(Some(_)) => {
                if let Ok(mut t) = self.telemetry.lock() {
                    if t.process_id == Some(pid) {
                        t.process_exited_for_pid = Some(pid);
                    }
                }
                return StopDispatch::Done(request_id, StopOutcome::ProcessExited);
            }
            Err(_) => {
                return StopDispatch::Done(request_id, StopOutcome::WriteFailed);
            }
            Ok(None) => {}
        }
        match Self::write_command(
            handle,
            json!({ "cmd": "stop", "request_id": request_id, "keep_cache": keep_cache }),
        ) {
            Ok(()) => StopDispatch::Sent(request_id),
            Err(_) => {
                if matches!(handle.child.try_wait(), Ok(Some(_))) {
                    if let Ok(mut t) = self.telemetry.lock() {
                        if t.process_id == Some(pid) {
                            t.process_exited_for_pid = Some(pid);
                        }
                    }
                    StopDispatch::Done(request_id, StopOutcome::ProcessExited)
                } else {
                    StopDispatch::Done(request_id, StopOutcome::WriteFailed)
                }
            }
        }
    }

    pub fn shutdown(&self) {
        if let Ok(mut guard) = self.handle.lock() {
            if let Some(mut h) = guard.take() {
                let sent = Self::write_command(&mut h, json!({ "cmd": "quit" })).is_ok();
                if sent {
                    let deadline = Instant::now() + Duration::from_millis(300);
                    loop {
                        match h.child.try_wait() {
                            Ok(Some(_)) | Err(_) => return,
                            Ok(None) => {
                                if Instant::now() >= deadline {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(20));
                            }
                        }
                    }
                }
                let _ = h.child.kill();
                let _ = h.child.wait();
            }
        }
    }
}

impl Drop for EngineBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_setup::check_venv_home_valid;

    #[test]
    #[ignore = "set EASY_RVC_QA_PYTHON to a Python with the audio test dependencies"]
    fn integration_json_lines_with_simulated_portaudio() {
        let python = std::env::var_os("EASY_RVC_QA_PYTHON").expect("missing integration interpreter");
        let mut child = Command::new(python).current_dir("engine")
            .env("PYTHONUTF8", "1")
            .args(["-B", "-c", r#"
import server, sys
sys.path.insert(0, "tests")
from test_realtime_audio import RealtimeAudioTests
sys.modules["sounddevice"] = RealtimeAudioTests.fake_sd()
server.main()
"#])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let pid = child.id();
        let mut input = child.stdin.take().unwrap();
        for packet in [
            json!({"cmd":"start","request_id":1}),
            json!({"cmd":"update","index_rate":0}),
            json!({"cmd":"rebind_audio","request_id":2,"previous_request_id":1,"device":"input","name":"USB Mic"}),
            json!({"cmd":"rebind_audio","request_id":3,"previous_request_id":2,"device":"input","name":"absent"}),
            json!({"cmd":"stop","request_id":4}),
            json!({"cmd":"quit"}),
        ] {
            writeln!(input, "{packet}").unwrap();
        }
        drop(input);
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        let state = Arc::new(Mutex::new(EngineTelemetry {
            process_id: Some(pid), request_id: 1, ..EngineTelemetry::default()
        }));
        let mut seen = vec![];
        for line in String::from_utf8(result.stdout).unwrap().lines() {
            let event: Value = serde_json::from_str(line).unwrap();
            let kind = event["type"].as_str().unwrap();
            assert_ne!(kind, "error", "{event}");
            if matches!(kind, "audio_rebound" | "audio_rebind_failed") {
                let mut st = state.lock().unwrap();
                st.request_id += 1;
                st.rebind = RebindState::Pending;
            } else if event["stopped_ack"] == true {
                state.lock().unwrap().request_id = 4;
            }
            EngineBridge::apply_event(&state, pid, &event);
            let st = state.lock().unwrap();
            if matches!(kind, "audio_rebound" | "audio_rebind_failed") {
                assert!(st.running);
                seen.push(st.rebind);
            }
        }
        assert_eq!(seen, [RebindState::Bound, RebindState::Failed { refresh: true }]);
        assert_eq!(state.lock().unwrap().stop_ack_request_id(), 4);
    }

    #[test]
    fn pending_updates_merge_by_field_but_do_not_cross_rebind() {
        let (tx, rx) = mpsc::channel();
        for packet in [
            json!({"cmd":"update","index_rate":0.4,"pitch":1}),
            json!({"cmd":"update","pitch":3}),
            json!({"cmd":"rebind_audio","request_id":14}),
            json!({"cmd":"update","pitch":9}),
        ] { tx.send(packet).unwrap(); }
        drop(tx);
        let mut pending = None;
        assert_eq!(EngineBridge::next_command(&rx, &mut pending).unwrap(),
                   json!({"cmd":"update","index_rate":0.4,"pitch":3}));
        assert_eq!(EngineBridge::next_command(&rx, &mut pending).unwrap()["request_id"], 14);
        assert_eq!(EngineBridge::next_command(&rx, &mut pending).unwrap()["pitch"], 9);
        assert!(EngineBridge::next_command(&rx, &mut pending).is_none());
    }

    #[test]
    fn retained_model_rebind_and_finish_require_matching_session_and_clip() {
        let t = Arc::new(Mutex::new(EngineTelemetry {
            process_id: Some(42), request_id: 12, running: true,
            model_load: ModelLoadState::Ready, sfx_playback_id: 3,
            ..EngineTelemetry::default()
        }));
        let send = |event: Value| EngineBridge::apply_event(&t, 42, &event);
        send(json!({"type":"device_lost","request_id":12,"device":"input","retained":true}));
        {
            let mut s = t.lock().unwrap();
            assert_eq!(s.model_load, ModelLoadState::Ready);
            s.request_id = 13;
            s.rebind = RebindState::Pending;
        }
        send(json!({"type":"audio_rebound","request_id":12,"name":"old"}));
        assert!(!t.lock().unwrap().running);
        send(json!({"type":"audio_rebound","request_id":13,"device":"input","name":"new"}));
        send(json!({"type":"audio_rebind_failed","request_id":13,"refresh":true}));
        send(json!({"type":"device_lost","request_id":12,"device":"input"}));
        send(json!({"type":"sfx_finished","request_id":12,"sfx_playback_id":3}));
        send(json!({"type":"sfx_finished","request_id":13,"sfx_playback_id":2}));
        assert!(!t.lock().unwrap().sfx_finished);
        send(json!({"type":"sfx_finished","request_id":13,"sfx_playback_id":3}));
        let s = t.lock().unwrap();
        assert!(s.running && s.lost_device.is_none() && s.sfx_finished);
        assert_eq!(s.model_load, ModelLoadState::Ready);
        assert_eq!(s.input_device.as_deref(), Some("new"));
        assert_eq!(s.stop_ack_request_id(), 0);
    }

    #[test]
    fn recoverable_rebind_failure_does_not_spam_error_banner_and_timeout_clears_pending() {
        let t = Arc::new(Mutex::new(EngineTelemetry {
            process_id: Some(42), request_id: 20, running: true,
            model_load: ModelLoadState::Ready, rebind: RebindState::Pending,
            ..EngineTelemetry::default()
        }));
        let send = |event: Value| EngineBridge::apply_event(&t, 42, &event);
        send(json!({
            "type": "audio_rebind_failed", "request_id": 20, "running": true,
            "device": "monitor", "refresh": true,
            "message": "Audio endpoint is not in the PortAudio snapshot",
        }));
        {
            let mut s = t.lock().unwrap();
            assert_eq!(s.rebind, RebindState::Failed { refresh: true });
            assert_eq!(s.error_seq, 0);
            assert!(s.last_error.is_none());
            // Terminal non-refresh failure while stopped still raises an error.
            s.request_id = 21;
            s.rebind = RebindState::Pending;
        }
        send(json!({
            "type": "audio_rebind_failed", "request_id": 21, "running": false,
            "device": "input", "refresh": false, "message": "Device busy",
        }));
        {
            let s = t.lock().unwrap();
            assert_eq!(s.error_seq, 1);
            assert_eq!(s.last_error.as_deref(), Some("Device busy"));
            assert_eq!(s.lost_device.as_deref(), Some("input"));
        }

        let bridge = EngineBridge::new();
        {
            let mut s = bridge.telemetry.lock().unwrap();
            s.request_id = 30;
            s.rebind = RebindState::Pending;
        }
        bridge.cancel_pending_rebind(29);
        assert_eq!(bridge.snapshot().rebind, RebindState::Pending);
        bridge.cancel_pending_rebind(30);
        assert_eq!(bridge.snapshot().rebind, RebindState::Idle);
    }

    #[test]
    fn lost_stream_is_terminal_but_not_a_stop_ack() {
        let t = Arc::new(Mutex::new(EngineTelemetry {
            process_id: Some(42), request_id: 12, running: true,
            model_load: ModelLoadState::WarmingUp,
            sfx_playback_id: 3, sfx_playing: true,
            ..EngineTelemetry::default()
        }));
        let send = |event: Value| EngineBridge::apply_event(&t, 42, &event);
        send(json!({"type":"device_lost", "request_id":11}));
        send(json!({"type":"device_lost"}));
        send(json!({"type":"sfx_stopped","request_id":12,"sfx_playback_id":2}));
        assert!(t.lock().unwrap().running);
        assert!(t.lock().unwrap().sfx_playing);
        send(json!({"type":"device_lost","request_id":12,"device":"input"}));
        send(json!({"type":"state","request_id":12,"running":true}));
        send(json!({"type":"model_progress","request_id":12,"stage":"ready"}));
        send(json!({"type":"sfx_started","request_id":12,"sfx_playback_id":3}));
        let snap = t.lock().unwrap();
        assert_eq!(snap.lost_device.as_deref(), Some("input"));
        assert_eq!(snap.model_load, ModelLoadState::Idle);
        assert_eq!(snap.stop_ack_request_id(), 0);
        assert!(!snap.running && !snap.sfx_playing);
    }

    #[test]
    fn soundpad_completion_only_uses_the_latest_clip() {
        let t = Arc::new(Mutex::new(EngineTelemetry {
            process_id: Some(42),
            sfx_playback_id: 9,
            ..EngineTelemetry::default()
        }));
        let metrics = |playback, path| {
            EngineBridge::apply_event(&t, 42, &json!({
                "type": "metrics", "sfx_playback_id": playback, "sfx_path": path,
            }));
        };
        metrics(8, None::<&str>);
        assert!(!t.lock().unwrap().sfx_finished);
        metrics(9, Some("clip.wav"));
        assert!(t.lock().unwrap().sfx_playing);
        metrics(9, None);
        metrics(9, Some("late.wav"));
        EngineBridge::apply_event(&t, 42, &json!({
            "type": "sfx_started", "sfx_playback_id": 9, "path": "clip.wav",
        }));
        assert!(t.lock().unwrap().sfx_finished);
        assert!(!t.lock().unwrap().sfx_playing);
    }

    #[test]
    fn monitor_name_follows_the_confirmed_stream() {
        let t = Arc::new(Mutex::new(EngineTelemetry {
            process_id: Some(42),
            request_id: 7,
            ..EngineTelemetry::default()
        }));
        for (request, state) in [
            (7, json!({"running": true, "monitor_device": "Actual monitor"})),
            (6, json!({"running": true, "monitor_device": "Stale monitor"})),
            (7, json!({"running": true, "rvc_ready": true})),
        ] {
            let mut event = state;
            event["type"] = json!("state");
            event["request_id"] = json!(request);
            EngineBridge::apply_event(&t, 42, &event);
        }
        assert_eq!(t.lock().unwrap().monitor_device.as_deref(), Some("Actual monitor"));
        EngineBridge::apply_event(&t, 42, &json!({"type": "state", "request_id": 7, "running": false}));
        assert!(t.lock().unwrap().monitor_device.is_none());
    }

    #[test]
    fn model_progress_belongs_to_the_current_start_request() {
        let telemetry = Arc::new(Mutex::new(EngineTelemetry {
            process_id: Some(42),
            request_id: 7,
            model_load: ModelLoadState::Preparing,
            ..EngineTelemetry::default()
        }));
        let current = || telemetry.lock().unwrap().model_load;
        let progress = |pid, request_id, stage| {
            EngineBridge::apply_event(
                &telemetry,
                pid,
                &json!({"type": "model_progress", "request_id": request_id, "stage": stage}),
            );
        };
        progress(42, 6, "ready");
        progress(41, 7, "ready");
        assert_eq!(current(), ModelLoadState::Preparing);
        progress(42, 7, "loading");
        assert_eq!(current(), ModelLoadState::Loading);
        EngineBridge::apply_event(
            &telemetry,
            42,
            &json!({"type": "model_progress", "request_id": 7, "stage": "loading", "detail": "正在加载语音编码器"}),
        );
        assert_eq!(
            telemetry.lock().unwrap().model_stage_detail.as_deref(),
            Some("正在加载语音编码器")
        );
        progress(42, 7, "warming_up");
        assert_eq!(current(), ModelLoadState::WarmingUp);
        progress(42, 7, "ready");
        assert_eq!(current(), ModelLoadState::Ready);
        assert!(telemetry.lock().unwrap().model_stage_detail.is_none());
        EngineBridge::apply_event(
            &telemetry,
            42,
            &json!({"type": "error", "message": "Soundpad error"}),
        );
        assert_eq!(current(), ModelLoadState::Ready);

        EngineBridge::apply_event(
            &telemetry,
            42,
            &json!({"type": "model_progress", "request_id": 7, "stage": "failed", "message": "Invalid weights"}),
        );
        assert_eq!(current(), ModelLoadState::Failed);
        assert_eq!(telemetry.lock().unwrap().model_error.as_deref(), Some("Invalid weights"));
        EngineBridge::apply_event(
            &telemetry,
            42,
            &json!({"type": "model_progress", "request_id": 7, "stage": "failed", "message": "  "}),
        );
        assert_eq!(current(), ModelLoadState::Failed);
        assert!(telemetry.lock().unwrap().model_error.is_none());
    }

    #[test]
    fn detects_broken_pyvenv_home() {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "easy-rvc-venv-check-{}-{suffix}",
            std::process::id()
        ));
        let scripts = base.join("Scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        let venv_py = scripts.join("python.exe");
        std::fs::write(&venv_py, b"").unwrap();
        std::fs::write(
            base.join("pyvenv.cfg"),
            "home = Z:\\definitely-does-not-exist-easy-rvc\\python\nversion_info = 3.12.0\n",
        )
        .unwrap();

        let err = check_venv_home_valid(&venv_py).unwrap_err();
        assert!(err.contains("definitely-does-not-exist-easy-rvc"));

        // Valid existing directory passes cleanly
        std::fs::write(
            base.join("pyvenv.cfg"),
            format!("home = {}\nversion_info = 3.12.0\n", base.display()),
        )
        .unwrap();
        assert!(check_venv_home_valid(&venv_py).is_ok());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn wait_for_stop_wakes_only_on_strict_stopped_ack_or_eof() {
        let bridge = Arc::new(EngineBridge::new());
        {
            let mut t = bridge.telemetry.lock().unwrap();
            t.process_id = Some(99);
            t.request_id = 5;
            t.running = true;
        }
        // Must ignore request_id: null and stopped_ack: false
        EngineBridge::apply_event_notifying(
            &bridge.telemetry,
            Some(&bridge.logs),
            Some(&bridge.stop_cv),
            99,
            &json!({"type": "state", "request_id": null, "running": false, "stopped_ack": true}),
        );
        assert_eq!(bridge.telemetry.lock().unwrap().stop_ack_request_id(), 0);
        EngineBridge::apply_event_notifying(
            &bridge.telemetry,
            Some(&bridge.logs),
            Some(&bridge.stop_cv),
            99,
            &json!({"type": "state", "request_id": 5, "running": false, "stopped_ack": false}),
        );
        assert_eq!(bridge.telemetry.lock().unwrap().stop_ack_request_id(), 0);
        EngineBridge::apply_event_notifying(
            &bridge.telemetry,
            Some(&bridge.logs),
            Some(&bridge.stop_cv),
            99,
            &json!({"type": "state", "request_id": 5, "running": false}),
        );
        assert_eq!(bridge.telemetry.lock().unwrap().stop_ack_request_id(), 0);

        let telemetry = Arc::clone(&bridge.telemetry);
        let logs = Arc::clone(&bridge.logs);
        let stop_cv = Arc::clone(&bridge.stop_cv);
        let notifier = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25));
            EngineBridge::apply_event_notifying(
                &telemetry,
                Some(&logs),
                Some(&stop_cv),
                99,
                &json!({"type": "state", "request_id": 5, "running": false, "stopped_ack": true}),
            );
        });

        let started = Instant::now();
        let outcome = bridge.wait_for_stop(5, Duration::from_millis(500));
        let elapsed = started.elapsed();
        notifier.join().unwrap();

        assert_eq!(outcome, StopOutcome::Confirmed);
        assert!(elapsed < Duration::from_millis(350));
        assert_eq!(bridge.telemetry.lock().unwrap().stop_ack_request_id(), 5);
    }

    #[test]
    fn error_seq_increments_on_sfx_failed_error_and_eof() {
        let telemetry = Arc::new(Mutex::new(EngineTelemetry {
            process_id: Some(77),
            request_id: 3,
            sfx_playback_id: 10,
            running: true,
            connected: true,
            ..EngineTelemetry::default()
        }));

        // 1. sfx_failed increments error_seq even for repeated identical messages
        EngineBridge::apply_event(
            &telemetry,
            77,
            &json!({"type": "sfx_failed", "sfx_playback_id": 10, "message": "Decode failed"}),
        );
        {
            let t = telemetry.lock().unwrap();
            assert_eq!(t.error_seq, 1);
            assert_eq!(t.last_error.as_deref(), Some("Decode failed"));
            assert!(t.sfx_finished);
        }

        // 2. error event increments error_seq
        EngineBridge::apply_event(
            &telemetry,
            77,
            &json!({"type": "error", "request_id": 3, "message": "Decode failed"}),
        );
        {
            let t = telemetry.lock().unwrap();
            assert_eq!(t.error_seq, 2);
            assert_eq!(t.last_error.as_deref(), Some("Decode failed"));
        }

        // 3. Unexpected EOF while in use increments error_seq when last_error was cleared
        {
            let mut t = telemetry.lock().unwrap();
            t.last_error = None;
            t.running = true;
        }
        let cv = Condvar::new();
        EngineBridge::handle_stdout_eof(&telemetry, None, Some(&cv), 77);
        {
            let t = telemetry.lock().unwrap();
            assert_eq!(t.error_seq, 3);
            assert!(t.last_error.is_some());
            assert!(t.engine_crashed);
            assert_eq!(t.process_exited_for_pid, Some(77));
            assert_eq!(t.stop_ack_request_id(), 0);
        }
    }

    #[test]
    fn missing_runtime_does_not_mark_model_as_failed() {
        let bridge = EngineBridge::new();
        let err = bridge
            .start_stream(StartEngineParams {
                model_path: "demo.pth".into(),
                index_path: String::new(),
                input_device: None,
                input_device_id: None,
                output_device: None,
                output_device_id: None,
                virtual_output: true,
                monitor_device: None,
                monitor_device_id: None,
                pitch: 0,
                f0_method: "fcpe".into(),
                index_rate: 0.5,
                latency_mode: "balanced".into(),
                threshold_db: -45.0,
                vad_enabled: true,
                monitor_enabled: false,
                voice_enabled: true,
                sfx_volume: 0.85,
                sfx_monitor: true,
                hf_endpoint: "https://huggingface.co".into(),
            })
            .unwrap_err();
        assert!(err.contains("推理环境") || err.contains("runtime"));
        assert_eq!(bridge.snapshot().model_load, ModelLoadState::Idle);
    }

    #[test]
    fn wait_for_stop_returns_process_exited_on_eof_and_no_process_when_unspawned() {
        let bridge = Arc::new(EngineBridge::new());
        let (_req, outcome) = bridge.stop_stream_and_wait(Duration::from_millis(50));
        assert_eq!(outcome, StopOutcome::NoProcess);

        {
            let mut t = bridge.telemetry.lock().unwrap();
            t.process_id = Some(88);
            t.request_id = 4;
            t.running = true;
        }
        let telemetry = Arc::clone(&bridge.telemetry);
        let stop_cv = Arc::clone(&bridge.stop_cv);
        let notifier = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            EngineBridge::handle_stdout_eof(&telemetry, None, Some(&stop_cv), 88);
        });
        let outcome = bridge.wait_for_stop(4, Duration::from_millis(500));
        notifier.join().unwrap();
        assert_eq!(outcome, StopOutcome::ProcessExited);
    }

    #[test]
    fn logs_are_decoupled_from_telemetry_and_bounded() {
        let bridge = EngineBridge::new();
        {
            let mut t = bridge.telemetry.lock().unwrap();
            t.process_id = Some(55);
        }
        for i in 0..50 {
            EngineBridge::apply_event_notifying(
                &bridge.telemetry,
                Some(&bridge.logs),
                None,
                55,
                &json!({"type": "log", "message": format!("line-{i}")}),
            );
        }
        let logs = bridge.recent_logs();
        assert_eq!(logs.len(), 40);
        assert_eq!(logs.first().map(String::as_str), Some("line-10"));
        assert_eq!(bridge.last_log().as_deref(), Some("line-49"));
        assert_eq!(bridge.snapshot().status, EngineStatus::Message("line-49".into()));
    }
}
