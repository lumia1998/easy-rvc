use crate::app_audio::{self, AppOutputBackup};
use crate::i18n::{LanguageSetting, Strings};
use crate::scanner::SoundClip;
use crate::ui::theme::{ColorScheme, ThemeMode};
use crate::win_audio::{self, MicRouteBackup};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    static FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    let sequence = FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(".easyrvc-{}-{sequence}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
    let write_result = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = write_result.and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_can_replace_existing_preferences() {
        let suffix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("easy-rvc-config-test-{}-{suffix}", std::process::id()));
        let path = dir.join("config.json");
        write_json(&path, &"first").unwrap();
        write_json(&path, &"second").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "\"second\"");
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn soundpad_hotkeys_stay_pinned_when_earlier_clip_is_added() {
        let mut cfg = AppConfig::default();
        let clip = |name: &str| SoundClip {
            display_name: name.into(),
            group: String::new(),
            path: PathBuf::from(format!("C:\\sounds\\{name}.wav")),
        };

        let initial = vec![clip("beta"), clip("gamma")];
        assert!(cfg.sync_soundpad_hotkeys(&initial));
        assert_eq!(cfg.soundpad_hotkey_slot("C:\\sounds\\beta.wav"), Some(0));
        assert_eq!(cfg.soundpad_hotkey_slot("C:\\sounds\\gamma.wav"), Some(1));

        // Adding a clip that sorts alphabetically first must NOT shift existing hotkey slots.
        let rescanned = vec![clip("alpha"), clip("beta"), clip("gamma")];
        assert!(cfg.sync_soundpad_hotkeys(&rescanned));
        assert_eq!(cfg.soundpad_hotkey_slot("C:\\sounds\\beta.wav"), Some(0));
        assert_eq!(cfg.soundpad_hotkey_slot("C:\\sounds\\gamma.wav"), Some(1));
        assert_eq!(cfg.soundpad_hotkey_slot("C:\\sounds\\alpha.wav"), Some(2));
    }

    #[test]
    fn heals_stale_models_and_sounds_dirs_after_relocation() {
        let suffix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!("easy-rvc-reloc-test-{}-{suffix}", std::process::id()));
        let models = base.join("models");
        let sounds = base.join("sounds");
        fs::create_dir_all(&models).unwrap();
        fs::create_dir_all(&sounds).unwrap();

        let mut cfg = AppConfig::default();
        cfg.models_dir = base.join("nonexistent-old-models").to_string_lossy().to_string();
        cfg.soundpad_dir = base.join("nonexistent-old-sounds").to_string_lossy().to_string();
        assert!(cfg.heal_relocated_dirs(&base));
        assert_eq!(PathBuf::from(&cfg.models_dir), models);
        assert_eq!(PathBuf::from(&cfg.soundpad_dir), sounds);

        // Existing valid directories must stay untouched
        assert!(!cfg.heal_relocated_dirs(&base));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn soundpad_output_defaults_and_roundtrips_via_serde() {
        let legacy: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.soundpad_output, SoundpadOutput::Speakers);

        for (mode, expected) in [
            (SoundpadOutput::SpeakersAndMic, "\"speakers_and_mic\""),
            (SoundpadOutput::Speakers, "\"speakers\""),
            (SoundpadOutput::Mic, "\"mic\""),
        ] {
            let encoded = serde_json::to_string(&mode).unwrap();
            assert_eq!(encoded, expected);
            let decoded: SoundpadOutput = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, mode);
        }
        assert!(SoundpadOutput::SpeakersAndMic.sends_to_mic());
        assert!(SoundpadOutput::SpeakersAndMic.plays_locally());
        assert!(!SoundpadOutput::Speakers.sends_to_mic());
        assert!(SoundpadOutput::Speakers.plays_locally());
        assert!(SoundpadOutput::Mic.sends_to_mic());
        assert!(!SoundpadOutput::Mic.plays_locally());
    }

    #[test]
    fn color_scheme_defaults_to_terracotta_and_roundtrips() {
        let legacy: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.color_scheme, ColorScheme::Terracotta);
        for scheme in ColorScheme::ALL {
            let encoded = serde_json::to_string(&scheme).unwrap();
            let decoded: ColorScheme = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, scheme);
        }
    }

    #[test]
    fn hotkey_config_defaults_and_roundtrips() {
        let legacy: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.hotkeys, HotkeyConfig::default());
        assert_eq!(
            legacy.hotkeys.soundpad_slot_label(0).as_deref(),
            Some("Ctrl+Alt+1")
        );
        let custom = HotkeyConfig {
            toggle_voice: "F8".into(),
            stop_sfx: "Ctrl+Shift+S".into(),
            soundpad_modifier: "Ctrl+Shift".into(),
        };
        let encoded = serde_json::to_string(&custom).unwrap();
        let decoded: HotkeyConfig = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, custom);
        assert_eq!(
            decoded.soundpad_slot_label(8).as_deref(),
            Some("Ctrl+Shift+9")
        );
    }

    #[test]
    fn download_mirror_defaults_to_auto_and_roundtrips() {
        let legacy: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.download_mirror, DownloadMirror::Auto);
        assert!(DownloadMirror::China.use_china_mirrors());
        assert_eq!(DownloadMirror::China.hf_endpoint(), "https://hf-mirror.com");
        assert!(!DownloadMirror::Official.use_china_mirrors());
        assert_eq!(
            DownloadMirror::Official.hf_endpoint(),
            "https://huggingface.co"
        );
        for mode in DownloadMirror::ALL {
            let encoded = serde_json::to_string(&mode).unwrap();
            let decoded: DownloadMirror = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, mode);
        }
    }

    #[test]
    fn switch_without_backup_only_clears_matching_process_and_endpoint() {
        let backup = AppOutputBackup::new_for_test(
            4242,
            "C:\\Apps\\Music\\player.exe",
            "{0.0.0.00000000}.{cable-id}",
        );
        // Same process + same rescued cable endpoint -> clear
        assert!(should_clear_app_output_backup(
            &backup,
            4242,
            "c:\\apps\\music\\PLAYER.EXE",
            Some("{0.0.0.00000000}.{CABLE-ID}"),
        ));
        // Same process with no rescued endpoint filter -> clear
        assert!(should_clear_app_output_backup(
            &backup,
            4242,
            "C:\\Apps\\Music\\player.exe",
            None,
        ));
        // PID reused by a different executable -> preserve backup!
        assert!(!should_clear_app_output_backup(
            &backup,
            4242,
            "C:\\Apps\\Other\\game.exe",
            Some("{0.0.0.00000000}.{cable-id}"),
        ));
        assert!(!should_clear_app_output_backup(
            &backup,
            4242,
            "C:\\Apps\\Other\\game.exe",
            None,
        ));
        // Different PID -> preserve backup!
        assert!(!should_clear_app_output_backup(
            &backup,
            9999,
            "C:\\Apps\\Music\\player.exe",
            Some("{0.0.0.00000000}.{cable-id}"),
        ));
        // Same process, different rescued endpoint -> preserve backup!
        assert!(!should_clear_app_output_backup(
            &backup,
            4242,
            "C:\\Apps\\Music\\player.exe",
            Some("{0.0.0.00000000}.{other-endpoint}"),
        ));
    }
}

fn should_clear_app_output_backup(
    backup: &AppOutputBackup,
    pid: u32,
    executable: &str,
    rescued_from_endpoint: Option<&str>,
) -> bool {
    match rescued_from_endpoint {
        Some(from) => backup.matches_target_process(pid, executable, from),
        None => backup.matches_process(pid, executable),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum F0Method {
    Fcpe,
    Rmvpe,
}

impl F0Method {
    pub fn as_str(&self) -> &'static str {
        match self {
            F0Method::Fcpe => "fcpe",
            F0Method::Rmvpe => "rmvpe",
        }
    }

    pub fn short_label(&self) -> &'static str {
        match self {
            F0Method::Fcpe => "FCPE",
            F0Method::Rmvpe => "RMVPE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LatencyMode {
    Fast,
    Balanced,
    Quality,
}

impl LatencyMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            LatencyMode::Fast => "fast",
            LatencyMode::Balanced => "balanced",
            LatencyMode::Quality => "quality",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseAction {
    Ask,
    MinimizeToTray,
    Exit,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadMirror {
    #[default]
    Auto,
    China,
    Official,
}

impl DownloadMirror {
    pub const ALL: [Self; 3] = [Self::Auto, Self::China, Self::Official];

    pub fn use_china_mirrors(self) -> bool {
        match self {
            Self::China => true,
            Self::Official => false,
            Self::Auto => {
                crate::i18n::LanguageSetting::Auto.resolve() == crate::i18n::ActiveLang::ZhCn
            }
        }
    }

    pub fn hf_endpoint(self) -> &'static str {
        if self.use_china_mirrors() {
            "https://hf-mirror.com"
        } else {
            "https://huggingface.co"
        }
    }

    pub fn label(self, s: Strings) -> &'static str {
        match self {
            Self::Auto => s.t("自动", "Auto"),
            Self::China => s.t("国内镜像", "China Mirrors"),
            Self::Official => s.t("官方源", "Official"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoundpadOutput {
    SpeakersAndMic,
    #[default]
    Speakers,
    Mic,
}

impl SoundpadOutput {
    pub const ALL: [Self; 3] = [Self::SpeakersAndMic, Self::Speakers, Self::Mic];

    pub fn sends_to_mic(self) -> bool {
        self != Self::Speakers
    }

    pub fn plays_locally(self) -> bool {
        self != Self::Mic
    }

    pub fn label(self, s: Strings) -> &'static str {
        match self {
            Self::SpeakersAndMic => s.t("扬声器和麦克风", "Speakers & Mic"),
            Self::Speakers => s.t("仅扬声器", "Speakers Only"),
            Self::Mic => s.t("仅麦克风", "Mic Only"),
        }
    }

    pub fn audience_hint(self, s: Strings) -> &'static str {
        match self {
            Self::SpeakersAndMic => s.t(
                "自己和对方都听见（同时在本机扬声器与虚拟麦克风播放）",
                "Both you and your mic hear it (speakers and virtual mic)",
            ),
            Self::Speakers => s.t(
                "只有自己听见（本机直接试听，无需配置推理环境）",
                "Only you hear it (local preview, no AI runtime required)",
            ),
            Self::Mic => s.t(
                "仅对方听见（仅发送到虚拟麦克风，本机不回放）",
                "Only sent to your virtual mic (muted on local speakers)",
            ),
        }
    }

    pub fn menu_label(self, s: Strings) -> &'static str {
        match self {
            Self::SpeakersAndMic => s.t("扬声器和麦克风", "Speakers & Mic"),
            Self::Speakers => s.t("仅扬声器", "Speakers Only"),
            Self::Mic => s.t("仅麦克风", "Mic Only"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyConfig {
    /// Global hotkey to toggle voice changer (e.g. "Ctrl+Alt+M", empty = disabled)
    pub toggle_voice: String,
    /// Global hotkey to stop Soundpad playback (e.g. "Ctrl+Alt+0", empty = disabled)
    pub stop_sfx: String,
    /// Modifier prefix for Soundpad slots 1..9 (e.g. "Ctrl+Alt", "Ctrl+Shift", "Alt+Shift", empty = disabled)
    pub soundpad_modifier: String,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            toggle_voice: "Ctrl+Alt+M".into(),
            stop_sfx: "Ctrl+Alt+0".into(),
            soundpad_modifier: "Ctrl+Alt".into(),
        }
    }
}

impl HotkeyConfig {
    pub fn soundpad_slot_label(&self, slot: usize) -> Option<String> {
        let m = self.soundpad_modifier.trim();
        if m.is_empty() || slot >= 9 {
            return None;
        }
        Some(format!("{m}+{}", slot + 1))
    }
}

/// Per-model settings persisted right inside the model's folder as `<model_stem>.easyrvc.json`
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ModelSidecarConfig {
    pub pitch: i32,
}

impl ModelSidecarConfig {
    pub fn sidecar_path_for(pth_path: &Path) -> PathBuf {
        let stem = pth_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("model");
        pth_path.with_file_name(format!("{stem}.easyrvc.json"))
    }

    pub fn load_for(pth_path: &Path) -> Option<Self> {
        let path = Self::sidecar_path_for(pth_path);
        let text = fs::read_to_string(path).ok()?;
        serde_json::from_str::<Self>(&text).ok()
    }

    pub fn save_for(&self, pth_path: &Path) {
        let _ = write_json(&Self::sidecar_path_for(pth_path), self);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub models_dir: String,
    pub soundpad_dir: String,
    pub selected_model_path: Option<String>,
    /// Fallback pitch cache if a model directory is read-only
    pub model_pitches: HashMap<String, i32>,
    #[serde(default)]
    pub model_index_rates: HashMap<String, f32>,
    #[serde(default)]
    pub favorite_models: Vec<String>,
    pub latency_mode: LatencyMode,
    pub f0_method: F0Method,
    pub index_rate: f32,
    pub threshold_db: f32,
    pub vad_enabled: bool,
    pub monitor_enabled: bool,
    pub sfx_volume: f32,
    pub sfx_monitor: bool,
    #[serde(default)]
    pub soundpad_clip_volumes: HashMap<String, f32>,
    #[serde(default)]
    pub soundpad_output: SoundpadOutput,
    #[serde(default)]
    pub soundpad_hotkeys: [Option<String>; 9],
    #[serde(default)]
    pub hotkeys: HotkeyConfig,
    pub preferred_input_device: Option<String>,
    /// Last usable desktop input, independent of an explicit mic lock and cable backup.
    pub last_desktop_mic: Option<String>,
    pub close_action: CloseAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    saved_original_mic_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mic_route_backup: Option<MicRouteBackup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    app_output_backup: Option<AppOutputBackup>,
    pub theme_mode: ThemeMode,
    #[serde(default)]
    pub color_scheme: ColorScheme,
    pub language: LanguageSetting,
    #[serde(default)]
    pub download_mirror: DownloadMirror,
}

/// Candidate root directories ordered from the executable's location upward (up to 4 levels),
/// followed by the current working directory. This keeps portable builds working even when
/// launched from `target/release/easy-rvc.exe` or a desktop shortcut with a different CWD.
pub fn candidate_app_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent();
        for _ in 0..4 {
            if let Some(dir) = cur {
                let pb = dir.to_path_buf();
                if !roots.contains(&pb) {
                    roots.push(pb);
                }
                cur = dir.parent();
            } else {
                break;
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if !roots.contains(&cwd) {
            roots.push(cwd);
        }
    }
    roots
}

/// Resolves the Easy-RVC application root directory by locating `engine/server.py`,
/// `models/`, `sounds/`, or `drivers/` starting from the executable directory upward.
pub fn app_root_dir() -> PathBuf {
    let roots = candidate_app_roots();
    for root in &roots {
        if root.join("engine").join("server.py").is_file() {
            return root.clone();
        }
    }
    for root in &roots {
        if root.join("models").is_dir()
            || root.join("sounds").is_dir()
            || root.join("drivers").is_dir()
        {
            return root.clone();
        }
    }
    roots.into_iter().next().unwrap_or_else(|| PathBuf::from("."))
}

/// Writable per-user data directory (`%LOCALAPPDATA%\EasyRVC`) so installations inside
/// read-only `Program Files\Easy-RVC` can safely store Python runtimes, caches, models, and sounds.
pub fn user_data_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        if !local.trim().is_empty() {
            return PathBuf::from(local).join("EasyRVC");
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.trim().is_empty() {
            return PathBuf::from(appdata).join("EasyRVC");
        }
    }
    app_root_dir()
}

pub fn managed_runtime_dir() -> PathBuf {
    user_data_dir().join("runtime")
}

pub fn managed_venv_python() -> PathBuf {
    managed_runtime_dir()
        .join(".venv")
        .join("Scripts")
        .join("python.exe")
}

pub fn assets_cache_dir() -> PathBuf {
    user_data_dir().join("assets")
}

fn dir_is_writable(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".easyrvc-write-probe-{}", std::process::id()));
    let ok = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&probe)
        .is_ok();
    let _ = fs::remove_file(&probe);
    ok
}

fn default_models_and_sounds_base() -> PathBuf {
    let app_root = app_root_dir();
    if app_root.join("models").is_dir() && dir_is_writable(&app_root.join("models")) {
        return app_root;
    }
    if dir_is_writable(&app_root) {
        return app_root;
    }
    user_data_dir()
}

impl Default for AppConfig {
    fn default() -> Self {
        let base = default_models_and_sounds_base();
        let app_root = app_root_dir();
        let sounds_dir = if base == app_root {
            app_root.join("sounds")
        } else {
            let user_sounds = base.join("sounds");
            if !user_sounds.exists() && app_root.join("sounds").is_dir() {
                app_root.join("sounds")
            } else {
                user_sounds
            }
        };
        Self {
            models_dir: base.join("models").to_string_lossy().to_string(),
            soundpad_dir: sounds_dir.to_string_lossy().to_string(),
            selected_model_path: None,
            model_pitches: HashMap::new(),
            model_index_rates: HashMap::new(),
            favorite_models: Vec::new(),
            latency_mode: LatencyMode::Balanced,
            f0_method: F0Method::Fcpe,
            index_rate: 0.5,
            threshold_db: -45.0,
            vad_enabled: true,
            monitor_enabled: false,
            sfx_volume: 0.85,
            sfx_monitor: true,
            soundpad_clip_volumes: HashMap::new(),
            soundpad_output: SoundpadOutput::Speakers,
            soundpad_hotkeys: std::array::from_fn(|_| None),
            hotkeys: HotkeyConfig::default(),
            preferred_input_device: None,
            last_desktop_mic: None,
            close_action: CloseAction::Ask,
            saved_original_mic_id: None,
            mic_route_backup: None,
            app_output_backup: None,
            theme_mode: ThemeMode::System,
            color_scheme: ColorScheme::Terracotta,
            language: LanguageSetting::Auto,
            download_mirror: DownloadMirror::Auto,
        }
    }
}

impl AppConfig {
    pub fn config_file_path() -> PathBuf {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let dir = PathBuf::from(appdata).join("EasyRVC");
            let _ = fs::create_dir_all(&dir);
            return dir.join("config.json");
        }
        app_root_dir().join("easy-rvc-config.json")
    }

    fn heal_relocated_dirs(&mut self, base: &Path) -> bool {
        let mut changed = false;
        let fallback_models = base.join("models");
        let user_models = user_data_dir().join("models");
        if self.models_dir.trim().is_empty() || !Path::new(&self.models_dir).is_dir() {
            if fallback_models.is_dir() {
                self.models_dir = fallback_models.to_string_lossy().to_string();
                changed = true;
            } else if user_models.is_dir() {
                self.models_dir = user_models.to_string_lossy().to_string();
                changed = true;
            }
        }
        let fallback_sounds = base.join("sounds");
        let user_sounds = user_data_dir().join("sounds");
        if self.soundpad_dir.trim().is_empty() || !Path::new(&self.soundpad_dir).is_dir() {
            if fallback_sounds.is_dir() {
                self.soundpad_dir = fallback_sounds.to_string_lossy().to_string();
                changed = true;
            } else if user_sounds.is_dir() {
                self.soundpad_dir = user_sounds.to_string_lossy().to_string();
                changed = true;
            }
        }
        changed
    }

    pub fn load() -> Self {
        let path = Self::config_file_path();
        if let Ok(content) = fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&content) {
                if cfg.heal_relocated_dirs(&app_root_dir()) {
                    cfg.save();
                }
                return cfg;
            }
        }
        let cfg = Self::default();
        let _ = fs::create_dir_all(&cfg.models_dir);
        let _ = fs::create_dir_all(&cfg.soundpad_dir);
        cfg
    }

    pub fn save(&self) {
        let _ = self.save_checked();
    }

    pub fn save_checked(&self) -> io::Result<()> {
        write_json(&Self::config_file_path(), self)
    }

    pub fn redirect_app_output(&mut self, pid: u32, endpoint: &str) -> Result<(), String> {
        self.restore_app_output()?;
        let backup = app_audio::capture_output_route(pid, endpoint)?;
        self.app_output_backup = Some(backup.clone());
        if let Err(error) = self.save_checked() {
            self.app_output_backup = None;
            return Err(format!("无法保存应用输出恢复记录：{error}"));
        }
        if let Err(error) = app_audio::apply_output_route(&backup) {
            return match self.restore_app_output() {
                Ok(()) => Err(error),
                Err(restore_error) => Err(format!("{error}。{restore_error}")),
            };
        }
        Ok(())
    }

    pub fn has_app_output_backup(&self) -> bool {
        self.app_output_backup.is_some()
    }

    pub fn has_app_output_backup_for_process(&self, pid: u32, endpoint_id: &str) -> bool {
        let Some(backup) = self.app_output_backup.as_ref() else {
            return false;
        };
        let Ok(executable) = app_audio::process_executable(pid) else {
            return false;
        };
        backup.matches_target_process(pid, &executable, endpoint_id)
    }

    pub fn reapply_app_output(&self) -> Result<(), String> {
        let Some(backup) = self.app_output_backup.as_ref() else {
            return Err("找不到应用输出恢复记录。".into());
        };
        app_audio::reapply_output_route(backup)
    }

    /// Switches an application's render endpoint without storing a restore backup,
    /// clearing an existing backup ONLY when it belongs to the same process (and
    /// rescued endpoint, if provided) so an unrelated exited app's backup is preserved.
    pub fn switch_app_output_without_backup(
        &mut self,
        pid: u32,
        endpoint: &str,
        rescued_from_endpoint: Option<&str>,
    ) -> Result<(), String> {
        let route = app_audio::capture_output_route(pid, endpoint)?;
        app_audio::apply_output_route(&route)?;
        let should_clear = self.app_output_backup.as_ref().is_some_and(|backup| {
            should_clear_app_output_backup(backup, pid, route.executable(), rescued_from_endpoint)
        });
        if should_clear {
            let previous_backup = self.app_output_backup.take();
            if let Err(error) = self.save_checked() {
                self.app_output_backup = previous_backup;
                return Err(format!("应用输出已切换，但无法更新恢复记录：{error}"));
            }
        }
        Ok(())
    }

    pub fn restore_app_output(&mut self) -> Result<(), String> {
        let Some(backup) = self.app_output_backup.as_ref() else { return Ok(()) };
        app_audio::restore_output_route(backup)?;
        let restored = self.app_output_backup.take();
        if let Err(error) = self.save_checked() {
            self.app_output_backup = restored;
            return Err(format!("应用输出已恢复，但无法更新恢复记录：{error}"));
        }
        Ok(())
    }

    pub fn restore_recording_route(&mut self) -> Result<(), String> {
        let backup = self.mic_route_backup.clone().or_else(|| {
            let original = self.saved_original_mic_id.as_deref()?;
            let cable = win_audio::inspect_audio_environment().vbcable_capture?;
            Some(MicRouteBackup::from_legacy(cable.id, original))
        });
        let Some(backup) = backup else { return Ok(()) };
        // Also runs on startup after an unclean exit. Re-evaluate only roles
        // that belonged to a streaming client; the OS write checks cable ownership.
        let env = win_audio::inspect_audio_environment();
        let targets = backup.restore_targets(&env, self.last_desktop_mic.as_deref());
        win_audio::restore_recording_route(&targets)?;

        let route = self.mic_route_backup.take();
        let legacy = self.saved_original_mic_id.take();
        if let Err(error) = self.save_checked() {
            self.mic_route_backup = route;
            self.saved_original_mic_id = legacy;
            return Err(format!("麦克风已恢复，但无法更新恢复记录：{error}"));
        }
        Ok(())
    }

    /// Hydrates cached pitches from `<model_stem>.easyrvc.json` sidecars once after scanning
    /// so UI rendering never performs synchronous disk I/O per card.
    pub fn hydrate_model_sidecars(&mut self, models: &[crate::scanner::VoiceModel]) {
        for m in models {
            let key = m.pth_path.to_string_lossy().to_string();
            if let Some(sidecar) = ModelSidecarConfig::load_for(&m.pth_path) {
                self.model_pitches
                    .insert(key, sidecar.pitch.clamp(-24, 24));
            }
        }
    }

    /// Reads pitch from the in-memory model map (O(1), zero disk I/O during UI render).
    pub fn pitch_for_model(&self, model_path: Option<&str>) -> i32 {
        let Some(p) = model_path else {
            return 0;
        };
        self.model_pitches.get(p).copied().unwrap_or(0).clamp(-24, 24)
    }

    /// Saves pitch both into `<model_stem>.easyrvc.json` inside the model's directory
    /// and into the in-memory map.
    pub fn set_pitch_for_model(&mut self, model_path: Option<&str>, pitch: i32) {
        let clamped = pitch.clamp(-24, 24);
        if let Some(p) = model_path {
            self.model_pitches.insert(p.to_string(), clamped);
            ModelSidecarConfig { pitch: clamped }.save_for(Path::new(p));
        }
    }

    pub fn index_rate_for_model(&self, model_path: Option<&str>) -> f32 {
        model_path
            .and_then(|p| self.model_index_rates.get(p).copied())
            .unwrap_or(self.index_rate)
            .clamp(0.0, 1.0)
    }

    pub fn set_index_rate_for_model(&mut self, model_path: Option<&str>, rate: f32) {
        let clamped = rate.clamp(0.0, 1.0);
        if let Some(p) = model_path {
            self.model_index_rates.insert(p.to_string(), clamped);
        } else {
            self.index_rate = clamped;
        }
    }

    pub fn is_favorite_model(&self, pth_path: &str) -> bool {
        self.favorite_models
            .iter()
            .any(|p| p.eq_ignore_ascii_case(pth_path))
    }

    pub fn toggle_favorite_model(&mut self, pth_path: &str) -> bool {
        if let Some(pos) = self
            .favorite_models
            .iter()
            .position(|p| p.eq_ignore_ascii_case(pth_path))
        {
            self.favorite_models.remove(pos);
            false
        } else {
            self.favorite_models.push(pth_path.to_string());
            true
        }
    }

    pub fn clip_volume_for(&self, clip_path: &str) -> f32 {
        self.soundpad_clip_volumes
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(clip_path))
            .map(|(_, &v)| v.clamp(0.2, 2.0))
            .unwrap_or(1.0)
    }

    pub fn set_clip_volume_for(&mut self, clip_path: &str, gain: f32) {
        let clamped = gain.clamp(0.2, 2.0);
        self.soundpad_clip_volumes
            .retain(|k, _| !k.eq_ignore_ascii_case(clip_path));
        if (clamped - 1.0).abs() > 0.01 {
            self.soundpad_clip_volumes
                .insert(clip_path.to_string(), clamped);
        }
    }

    /// Ensures the currently selected model's sidecar config is flushed before exit.
    pub fn flush_selected_model_sidecar(&self) {
        if let Some(p) = self.selected_model_path.as_deref() {
            let pitch = self.pitch_for_model(Some(p));
            ModelSidecarConfig { pitch }.save_for(Path::new(p));
        }
    }

    /// Keeps existing Ctrl+Alt+1..9 hotkey bindings pinned to their audio files across rescans.
    /// Removes bindings whose files no longer exist in `clips`, and only fills empty slots.
    pub fn sync_soundpad_hotkeys(&mut self, clips: &[SoundClip]) -> bool {
        let clip_paths: Vec<String> = clips
            .iter()
            .map(|c| c.path.to_string_lossy().to_string())
            .collect();
        let original = self.soundpad_hotkeys.clone();

        // Keep valid existing bindings (deduplicating case-insensitively on Windows).
        let mut seen: Vec<String> = Vec::new();
        for slot in &mut self.soundpad_hotkeys {
            let keep = slot.as_deref().and_then(|bound| {
                clip_paths
                    .iter()
                    .find(|p| p.eq_ignore_ascii_case(bound))
                    .cloned()
            });
            match keep {
                Some(canonical) if !seen.iter().any(|s| s.eq_ignore_ascii_case(&canonical)) => {
                    seen.push(canonical.clone());
                    *slot = Some(canonical);
                }
                _ => {
                    *slot = None;
                }
            }
        }

        // Fill only empty slots with unbound clips in scan order.
        for path in &clip_paths {
            if seen.iter().any(|s| s.eq_ignore_ascii_case(path)) {
                continue;
            }
            if let Some(empty_slot) = self.soundpad_hotkeys.iter_mut().find(|s| s.is_none()) {
                *empty_slot = Some(path.clone());
                seen.push(path.clone());
            } else {
                break;
            }
        }

        self.soundpad_hotkeys != original
    }

    pub fn soundpad_hotkey_slot(&self, clip_path: &str) -> Option<usize> {
        self.soundpad_hotkeys
            .iter()
            .position(|slot| slot.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(clip_path)))
    }

    pub fn reset_engine_defaults(&mut self) {
        self.f0_method = F0Method::Fcpe;
        self.latency_mode = LatencyMode::Balanced;
        self.index_rate = 0.5;
        if let Some(selected) = self.selected_model_path.as_deref() {
            self.model_index_rates.remove(selected);
        }
        self.threshold_db = -45.0;
        self.vad_enabled = true;
    }
}
