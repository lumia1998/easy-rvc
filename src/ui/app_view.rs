use crate::app_audio::AudioApp;
pub use crate::config::SoundpadOutput;
use crate::config::{AppConfig, CloseAction};
use crate::engine_bridge::{EngineBridge, EngineTelemetry, ModelLoadState, StopOutcome};
use crate::gpu_monitor::{GpuMonitor, GpuStats};
use crate::i18n::Strings;
use crate::local_audio::{LocalMicTester, LocalSfxPlayer, LocalSfxSnapshot, MicTestSnapshot};
use crate::runtime_setup::{
    DetectedGpuPlan, RuntimeManager, RuntimeSetupSnapshot, SetupPhase, available_gib,
    detect_gpu_plan, preferred_runtime_root,
};
use crate::scanner::{SoundClip, VoiceModel, scan_models, scan_sounds};
use crate::update_check::{UpdateManager, UpdateStatus};
use crate::ui::hotkeys::{GlobalHotkeyListener, HotkeyAction};
use crate::ui::spectrum::{
    ActionTone, STATUS_BAR_HEIGHT, Spectrum, action_button, icon_button,
};
pub(super) use crate::ui::state::{
    HotkeyCaptureTarget, PendingAudioStart, SoundpadSource, can_hide_vbcable_now,
    has_unhandled_error, model_load_label, should_handle_sfx_finish,
};
pub use crate::ui::state::{ActiveTab, BannerAction, BannerNotice, SettingsSection};
use crate::ui::theme;
use crate::ui::tray::{TrayAction, TrayController};
use crate::win_audio::{
    AudioEnvironment, apply_recording_route, apply_window_icon, capture_recording_route,
    inspect_audio_environment, set_vbcable_render_visible, show_window,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::slider::{SliderEvent, SliderState};
use gpui_kit::component::{ActiveTheme, Icon, h_flex, v_flex};
use gpui_kit::{
    AppContext, Context, Entity, FocusHandle, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, Role, StatefulInteractiveElement, Subscription, Styled, Window, div, px,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct EasyRvcApp {
    pub config: AppConfig,
    pub active_tab: ActiveTab,
    pub models: Vec<VoiceModel>,
    pub sounds: Vec<SoundClip>,
    pub soundpad_apps: Option<Vec<AudioApp>>,
    pub soundpad_app: Option<AudioApp>,
    pub soundpad_output: SoundpadOutput,
    pub soundpad_app_output: Option<SoundpadOutput>,
    pub(super) standalone_soundpad_mic: bool,
    pub(super) next_app_output_check: Instant,
    pub(super) direct_app_check_in_flight: bool,
    pub(super) app_audio_generation: u64,
    handled_sfx_finish_id: u64,
    handled_error_seq: u64,
    pub(super) pending_hide_vbcable_stop_id: Option<u64>,
    pub audio_env: AudioEnvironment,
    pub(super) mic_follow: super::audio_follow::MicFollow,
    pub engine: Arc<EngineBridge>,
    pub telemetry: EngineTelemetry,
    pub local_sfx: LocalSfxPlayer,
    pub local_sfx_snap: LocalSfxSnapshot,
    handled_local_sfx_error_seq: u64,
    pub mic_tester: LocalMicTester,
    pub mic_test_snap: MicTestSnapshot,
    pub gpu_monitor: GpuMonitor,
    pub gpu_stats: GpuStats,
    pub gpu_plan: DetectedGpuPlan,
    pub runtime_manager: RuntimeManager,
    pub runtime_setup: RuntimeSetupSnapshot,
    pub runtime_ready: bool,
    pub runtime_root: PathBuf,
    pub runtime_free_gib: Option<u64>,
    pub runtime_prompted_install: bool,
    pub vbcable_installing: bool,
    pub vbcable_install_notice: Option<(String, bool)>,
    pub show_setup_wizard: bool,
    pub(super) pending_focus_setup_wizard: bool,
    pub show_driver_maintenance: bool,
    pub show_engine_logs_dialog: bool,
    pub active_settings_section: SettingsSection,
    pub tray: TrayController,
    pub hotkeys: GlobalHotkeyListener,
    pub hotkey_capture: Option<HotkeyCaptureTarget>,
    pub(super) hotkey_capture_focus: FocusHandle,

    pub enabled: bool,
    pub preview_only: bool,
    pub mic_route_active: bool,
    pub update_manager: UpdateManager,
    pub update_status: UpdateStatus,
    pub(super) pending_audio_start: Option<PendingAudioStart>,
    pub(super) pending_soundpad_cleanup: Option<Instant>,
    pub(super) folder_picker_open: bool,
    pub(super) preset_download: Option<std::sync::mpsc::Receiver<(usize, usize)>>,
    pub(super) preset_progress: (usize, usize),
    pub(super) preset_model_download: Option<std::sync::mpsc::Receiver<(usize, usize)>>,
    pub(super) preset_model_progress: (usize, usize),
    pub hwnd_raw: isize,
    pub minimized_to_tray: bool,
    pub show_close_dialog: bool,
    pub close_dialog_remember: bool,
    pub(super) close_dialog_focus: FocusHandle,
    pub(super) setup_wizard_focus: FocusHandle,
    pub(super) engine_logs_focus: FocusHandle,
    pub(super) close_return_focus: Option<FocusHandle>,
    pub(super) overlay_return_focus: Option<FocusHandle>,
    pub allow_real_close: bool,
    pub banner_notice: Option<BannerNotice>,

    // Interactive component & layout states
    pub model_search_input: Entity<InputState>,
    pub model_search_query: String,
    pub selected_model_category: Option<String>,
    pub model_grid_view: bool,
    pub sidebar_collapsed: Option<bool>,
    pub pitch_slider: Entity<SliderState>,
    pub gate_slider: Entity<SliderState>,
    pub sfx_vol_slider: Entity<SliderState>,
    pub index_rate_slider: Entity<SliderState>,
    pub pitch_focus: FocusHandle,
    pub gate_focus: FocusHandle,
    pub sfx_vol_focus: FocusHandle,
    pub index_rate_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EasyRvcApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut config = AppConfig::load();
        let app_recovery = config.restore_app_output().err();
        let recovery_error = config.restore_recording_route().err().or(app_recovery);

        // Parallelize cold-start disk scanning, audio endpoint probing, and DXGI GPU detection.
        let models_dir = PathBuf::from(&config.models_dir);
        let soundpad_dir = PathBuf::from(&config.soundpad_dir);
        let (models, sounds, audio_env, gpu_plan) = std::thread::scope(|s| {
            let h_models = s.spawn(|| scan_models(&models_dir));
            let h_sounds = s.spawn(|| scan_sounds(&soundpad_dir));
            let h_audio = s.spawn(inspect_audio_environment);
            let h_gpu = s.spawn(detect_gpu_plan);
            (
                h_models.join().unwrap_or_default(),
                h_sounds.join().unwrap_or_default(),
                h_audio.join().unwrap_or_default(),
                h_gpu.join().unwrap_or_else(|_| detect_gpu_plan()),
            )
        });
        config.hydrate_model_sidecars(&models);
        let mut config_dirty = config.sync_soundpad_hotkeys(&sounds);
        if let Some(key) = config.preferred_input_device.as_deref() {
            if let Some(mic) = audio_env.select_mic(Some(key), None, None) {
                if key != mic.id {
                    config.preferred_input_device = Some(mic.id.clone());
                    config_dirty = true;
                }
            }
        }

        let valid_selected = config
            .selected_model_path
            .as_deref()
            .map(|p| models.iter().any(|m| m.pth_path.to_string_lossy() == p))
            .unwrap_or(false);
        if !valid_selected {
            config.selected_model_path = models
                .first()
                .map(|m| m.pth_path.to_string_lossy().to_string());
            config_dirty = true;
        }
        let mut mic_follow = super::audio_follow::MicFollow::from_desktop(config.last_desktop_mic.clone());
        if !audio_env.steamvr_running {
            if let Some(mic) = audio_env.default_physical_mic().filter(|m| m.is_default && !m.is_vr_mic()) {
                config_dirty |= config.last_desktop_mic.as_ref() != Some(&mic.id);
                config.last_desktop_mic = Some(mic.id.clone());
                mic_follow.remember_desktop(&audio_env);
            }
        }
        if config_dirty {
            config.save();
        }

        theme::apply_theme(config.theme_mode, config.color_scheme, Some(window), cx);

        if audio_env.has_vbcable() {
            let _ = set_vbcable_render_visible(false);
        }
        let engine = Arc::new(EngineBridge::new());
        engine.set_hf_endpoint(config.download_mirror.hf_endpoint());
        let local_sfx = LocalSfxPlayer::new(config.sfx_volume);
        let mic_tester = LocalMicTester::new();
        let gpu_monitor = GpuMonitor::start();
        let gpu_stats = gpu_monitor.snapshot();
        let update_manager = UpdateManager::new();
        update_manager.start_background_check(env!("CARGO_PKG_VERSION"));
        let runtime_manager = RuntimeManager::new();
        let runtime_root = preferred_runtime_root();
        let runtime_free_gib = available_gib(&runtime_root);
        let show_setup_wizard = !audio_env.has_vbcable();
        let mut extra_probe_roots = vec![runtime_root.clone()];
        if let Some(parent) = Path::new(&config.models_dir).parent() {
            extra_probe_roots.push(parent.to_path_buf());
        }
        if let Some(parent) = Path::new(&config.soundpad_dir).parent() {
            extra_probe_roots.push(parent.to_path_buf());
        }
        runtime_manager.start_discovery(
            gpu_plan.recommended,
            runtime_root.clone(),
            EngineBridge::resolve_server_script(),
            extra_probe_roots,
            config.download_mirror.use_china_mirrors(),
            None,
        );
        let initial_strings = Strings::new(config.language.resolve());
        let tray = TrayController::new(initial_strings);
        let hotkeys = GlobalHotkeyListener::start(&config.hotkeys);
        let hwnd_raw = Self::extract_hwnd(window);
        apply_window_icon(hwnd_raw);

        let initial_soundpad_output = config.soundpad_output;
        let initial_pitch = config.pitch_for_model(config.selected_model_path.as_deref()) as f32;
        let initial_threshold = config.threshold_db;
        let initial_sfx_vol = (config.sfx_volume * 100.0).round();
        let initial_index_rate =
            (config.index_rate_for_model(config.selected_model_path.as_deref()) * 100.0).round();

        let model_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(initial_strings.t(
                "搜索声音模型名称...",
                "Search voice models...",
            ))
        });

        let pitch_slider = cx.new(|_| {
            SliderState::new()
                .min(-24.0)
                .max(24.0)
                .step(1.0)
                .default_value(initial_pitch)
        });
        let gate_slider = cx.new(|_| {
            SliderState::new()
                .min(-75.0)
                .max(0.0)
                .step(1.0)
                .default_value(initial_threshold)
        });
        let sfx_vol_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(100.0)
                .step(1.0)
                .default_value(initial_sfx_vol)
        });
        let index_rate_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(100.0)
                .step(5.0)
                .default_value(initial_index_rate)
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe(
            &model_search_input,
            |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.model_search_query = input.read(cx).value().to_string();
                    cx.notify();
                }
            },
        ));
        subscriptions.push(cx.subscribe(
            &pitch_slider,
            |this, _, event: &SliderEvent, cx| match event {
                SliderEvent::Change(val) => {
                    this.set_pitch_internal(val.end().round() as i32, false, cx);
                }
                SliderEvent::Release(val) => {
                    this.set_pitch_internal(val.end().round() as i32, true, cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe(
            &gate_slider,
            |this, _, event: &SliderEvent, cx| match event {
                SliderEvent::Change(val) => {
                    this.set_threshold_db_internal(val.end().round(), false, cx);
                }
                SliderEvent::Release(val) => {
                    this.set_threshold_db_internal(val.end().round(), true, cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe(
            &sfx_vol_slider,
            |this, _, event: &SliderEvent, cx| match event {
                SliderEvent::Change(val) => {
                    this.set_sfx_volume_internal(val.end() / 100.0, false, cx);
                }
                SliderEvent::Release(val) => {
                    this.set_sfx_volume_internal(val.end() / 100.0, true, cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe(
            &index_rate_slider,
            |this, _, event: &SliderEvent, cx| match event {
                SliderEvent::Change(val) => {
                    this.set_index_rate_internal(val.end() / 100.0, false, cx);
                }
                SliderEvent::Release(val) => {
                    this.set_index_rate_internal(val.end() / 100.0, true, cx);
                }
            },
        ));

        let view_entity = cx.entity().clone();
        window.on_window_should_close(cx, move |window, cx| {
            view_entity.update(cx, |this, cx| this.handle_window_close_request(window, cx))
        });

        cx.spawn(async move |weak_view, cx| loop {
            let sleep_ms = weak_view
                .update(cx, |this, cx| {
                    this.poll_tray_and_telemetry(cx);
                    if this.minimized_to_tray && !this.enabled && !this.runtime_setup.phase.is_busy() {
                        400
                    } else if this.enabled
                        || this.telemetry.running
                        || this.telemetry.model_load.is_loading()
                        || this.mic_test_snap.active
                        || this.local_sfx_snap.playing
                        || this.runtime_setup.phase.is_busy()
                        || matches!(
                            this.update_status,
                            UpdateStatus::Checking
                                | UpdateStatus::Downloading { .. }
                                | UpdateStatus::Verifying { .. }
                        )
                    {
                        80
                    } else {
                        220
                    }
                })
                .ok();
            let Some(ms) = sleep_ms else {
                break;
            };
            cx.background_executor()
                .timer(Duration::from_millis(ms))
                .await;
        })
        .detach();

        Self {
            config,
            active_tab: ActiveTab::Home,
            models,
            sounds,
            soundpad_apps: None,
            soundpad_app: None,
            soundpad_output: initial_soundpad_output,
            soundpad_app_output: None,
            standalone_soundpad_mic: false,
            mic_follow,
            next_app_output_check: Instant::now(),
            direct_app_check_in_flight: false,
            app_audio_generation: 0,
            handled_sfx_finish_id: 0,
            handled_error_seq: 0,
            pending_hide_vbcable_stop_id: None,
            audio_env,
            engine,
            telemetry: EngineTelemetry::default(),
            local_sfx,
            local_sfx_snap: LocalSfxSnapshot::default(),
            handled_local_sfx_error_seq: 0,
            mic_tester,
            mic_test_snap: MicTestSnapshot::default(),
            gpu_monitor,
            gpu_stats,
            gpu_plan,
            runtime_setup: runtime_manager.snapshot(),
            runtime_manager,
            runtime_ready: false,
            runtime_root,
            runtime_free_gib,
            runtime_prompted_install: false,
            vbcable_installing: false,
            vbcable_install_notice: None,
            show_setup_wizard,
            pending_focus_setup_wizard: false,
            show_driver_maintenance: false,
            show_engine_logs_dialog: false,
            active_settings_section: SettingsSection::Folders,
            tray,
            hotkeys,
            hotkey_capture: None,
            hotkey_capture_focus: cx.focus_handle(),
            enabled: false,
            preview_only: false,
            mic_route_active: false,
            update_manager,
            update_status: UpdateStatus::Idle,
            pending_audio_start: None,
            pending_soundpad_cleanup: None,
            folder_picker_open: false,
            preset_download: None,
            preset_progress: (0, 0),
            preset_model_download: None,
            preset_model_progress: (0, 0),
            hwnd_raw,
            minimized_to_tray: false,
            show_close_dialog: false,
            close_dialog_remember: false,
            close_dialog_focus: cx.focus_handle(),
            setup_wizard_focus: {
                let handle = cx.focus_handle();
                if show_setup_wizard {
                    handle.focus(window, cx);
                }
                handle
            },
            engine_logs_focus: cx.focus_handle(),
            close_return_focus: None,
            overlay_return_focus: None,
            allow_real_close: false,
            banner_notice: recovery_error.map(BannerNotice::error),
            model_search_input,
            model_search_query: String::new(),
            selected_model_category: None,
            model_grid_view: true,
            sidebar_collapsed: None,
            pitch_slider,
            gate_slider,
            sfx_vol_slider,
            index_rate_slider,
            pitch_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            gate_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            sfx_vol_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            index_rate_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            _subscriptions: subscriptions,
        }
    }

    pub fn strings(&self) -> Strings {
        Strings::new(self.config.language.resolve())
    }

    pub(super) fn checking_local_runtime(&self) -> bool {
        self.runtime_setup.phase.is_probing()
    }

    fn extract_hwnd(window: &Window) -> isize {
        if let Ok(handle) = HasWindowHandle::window_handle(window) {
            if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                return win32.hwnd.get();
            }
        }
        0
    }

    pub(super) fn bump_app_audio_generation(&mut self) {
        self.app_audio_generation = self.app_audio_generation.wrapping_add(1);
    }

    fn record_tick_error(&mut self, error: String, has_tick_error: &mut bool) {
        if *has_tick_error {
            if let Some(existing) = &mut self.banner_notice {
                if existing.is_error {
                    if !existing.message.contains(&error) {
                        existing.message.push('。');
                        existing.message.push_str(&error);
                    }
                    return;
                }
            }
        }
        self.banner_notice = Some(BannerNotice::error(error));
        *has_tick_error = true;
    }

    pub(super) fn finish_hide_vbcable_after_stop(
        &mut self,
        stop_req_id: u64,
        outcome: StopOutcome,
    ) {
        match outcome {
            StopOutcome::Confirmed | StopOutcome::ProcessExited | StopOutcome::NoProcess => {
                let _ = set_vbcable_render_visible(false);
                self.pending_hide_vbcable_stop_id = None;
            }
            StopOutcome::TimedOut | StopOutcome::WriteFailed => {
                self.pending_hide_vbcable_stop_id = Some(stop_req_id);
            }
        }
    }

    fn maybe_finish_pending_hide_vbcable(&mut self, telemetry: &EngineTelemetry) {
        if let Some(stop_id) = self.pending_hide_vbcable_stop_id {
            if can_hide_vbcable_now(
                stop_id,
                self.enabled,
                self.pending_audio_start.is_some(),
                telemetry,
                self.engine.is_child_alive(),
            ) {
                let _ = set_vbcable_render_visible(false);
                self.pending_hide_vbcable_stop_id = None;
            }
        }
    }

    fn poll_tray_and_telemetry(&mut self, cx: &mut Context<Self>) {
        for action in self.tray.poll_actions() {
            match action {
                TrayAction::ShowWindow => {
                    self.minimized_to_tray = false;
                    self.gpu_monitor.set_paused(false);
                    show_window(self.hwnd_raw);
                    cx.notify();
                }
                TrayAction::ToggleVoice => {
                    self.toggle_master_switch(cx);
                }
                TrayAction::Quit => {
                    self.perform_clean_exit(cx);
                    return;
                }
            }
        }

        for hk in self.hotkeys.poll_actions() {
            if self.hotkey_capture.is_some() {
                continue;
            }
            match hk {
                HotkeyAction::ToggleVoice => self.toggle_master_switch(cx),
                HotkeyAction::StopSfx => self.stop_soundpad(cx),
                HotkeyAction::PlaySfxIndex(idx) => {
                    if let Some(path) = self
                        .config
                        .soundpad_hotkeys
                        .get(idx)
                        .and_then(|slot| slot.clone())
                    {
                        self.play_soundpad_clip(&path, cx);
                    }
                }
            }
        }

        self.check_direct_app_output(cx);
        if let Some(progress) = self.preset_download.as_ref().and_then(|rx| rx.try_iter().last()) {
            self.preset_progress = progress;
            cx.notify();
        }
        if let Some(progress) = self
            .preset_model_download
            .as_ref()
            .and_then(|rx| rx.try_iter().last())
        {
            self.preset_model_progress = progress;
            cx.notify();
        }
        let snap = self.engine.snapshot();
        self.poll_audio_devices(&snap, cx);
        let mut has_tick_error = false;
        let model_changed = snap.model_load != self.telemetry.model_load
            || snap.model_error != self.telemetry.model_error
            || snap.model_stage_detail != self.telemetry.model_stage_detail;
        if model_changed {
            let s = self.strings();
            let label = model_load_label(snap.model_load, s);
            self.tray.set_model_status(label);
            if snap.model_load == ModelLoadState::Failed {
                let file = self.selected_model().and_then(|model| model.pth_path.file_name());
                let target = file.map(|name| format!(" {}", name.to_string_lossy())).unwrap_or_default();
                let mut message = if s.is_zh() {
                    format!("无法加载模型{target}。请重新下载该文件，或选择其他模型。")
                } else if s.is_ja() {
                    format!("モデル{target} を読み込めませんでした。再ダウンロードするか、別のモデルを選択してください。")
                } else {
                    format!("Could not load model{target}. Download it again or choose another model.")
                };
                if let Some(detail) = snap.model_error.as_deref() {
                    message.push(' ');
                    message.push_str(detail);
                }
                self.record_tick_error(message, &mut has_tick_error);
            } else if snap.model_load == ModelLoadState::Ready && self.active_tab != ActiveTab::Home
            {
                self.banner_notice = Some(BannerNotice::info(label));
            }
        }
        if has_unhandled_error(&snap, self.handled_error_seq) {
            self.handled_error_seq = snap.error_seq;
            if let Some(error) = &snap.last_error {
                self.record_tick_error(error.clone(), &mut has_tick_error);
            }
        }
        let audio_route_changed = self.update_audio_route(&snap, &mut has_tick_error);
        let snap = if audio_route_changed {
            let updated = self.engine.snapshot();
            if updated.model_load != snap.model_load {
                self.tray
                    .set_model_status(model_load_label(updated.model_load, self.strings()));
            }
            if has_unhandled_error(&updated, self.handled_error_seq) {
                self.handled_error_seq = updated.error_seq;
                if let Some(error) = &updated.last_error {
                    self.record_tick_error(error.clone(), &mut has_tick_error);
                }
            }
            updated
        } else {
            snap
        };
        self.maybe_finish_pending_hide_vbcable(&snap);
        let mut rt_snap = self.runtime_manager.snapshot();
        let prev_phase = self.runtime_setup.phase;
        let mut rt_changed = rt_snap.phase != prev_phase
            || rt_snap.candidates.len() != self.runtime_setup.candidates.len()
            || rt_snap.error != self.runtime_setup.error
            || rt_snap.elapsed_secs != self.runtime_setup.elapsed_secs
            || rt_snap.last_log != self.runtime_setup.last_log
            || rt_snap.scan_drive_index != self.runtime_setup.scan_drive_index
            || rt_snap.scan_drive_total != self.runtime_setup.scan_drive_total
            || rt_snap.scan_dirs_visited != self.runtime_setup.scan_dirs_visited
            || rt_snap.scan_current_path != self.runtime_setup.scan_current_path;
        if prev_phase.is_probing() && !rt_snap.phase.is_probing() {
            // Refresh VB-CABLE status alongside the initial PyTorch discovery check.
            self.audio_env = inspect_audio_environment();
            rt_changed = true;
        }
        if !self.runtime_ready {
            if let Some(runtime) = rt_snap.verified_runtime.clone() {
                if self.engine.verified_runtime().is_some() {
                    // Drop the idle child: its process still uses the old Python.
                    self.engine.shutdown();
                }
                self.engine.set_runtime(runtime);
                self.runtime_ready = true;
                self.runtime_free_gib = available_gib(&self.runtime_root);
                rt_changed = true;
            } else if !rt_snap.phase.is_busy() && self.engine.verified_runtime().is_some() {
                self.runtime_ready = true;
                if let Some(error) = rt_snap.error.clone() {
                    self.banner_notice = Some(BannerNotice::error(error));
                }
                self.runtime_manager.clear_transient_probe_state();
                rt_snap.error = None;
                rt_snap.reuse_details = None;
                rt_changed = true;
            }
        }
        if prev_phase != SetupPhase::NeedsInstall
            && rt_snap.phase == SetupPhase::NeedsInstall
            && !self.runtime_ready
            && !self.runtime_prompted_install
        {
            self.runtime_prompted_install = true;
            self.runtime_free_gib = available_gib(&self.runtime_root);
            if !self.show_close_dialog && !self.show_engine_logs_dialog {
                self.show_setup_wizard = true;
                self.pending_focus_setup_wizard = true;
            }
            rt_changed = true;
        }
        self.runtime_setup = rt_snap;

        if !self.minimized_to_tray {
            let g_snap = self.gpu_monitor.snapshot();
            let local_sfx_snap = self.local_sfx.snapshot();
            let mic_test_snap = self.mic_tester.snapshot();

            let local_sfx_changed = local_sfx_snap.playing != self.local_sfx_snap.playing
                || local_sfx_snap.path != self.local_sfx_snap.path
                || local_sfx_snap.error_seq != self.local_sfx_snap.error_seq;
            if local_sfx_snap.error_seq != self.handled_local_sfx_error_seq {
                self.handled_local_sfx_error_seq = local_sfx_snap.error_seq;
                if let Some(err) = &local_sfx_snap.last_error {
                    self.banner_notice = Some(BannerNotice::error(err.clone()));
                }
            }
            let mic_test_changed = mic_test_snap.active != self.mic_test_snap.active
                || (mic_test_snap.rms_db - self.mic_test_snap.rms_db).abs() > 0.3
                || mic_test_snap.error != self.mic_test_snap.error;
            if mic_test_snap.error != self.mic_test_snap.error {
                if let Some(err) = &mic_test_snap.error {
                    self.banner_notice = Some(BannerNotice::error_with_action(
                        err.clone(),
                        BannerAction::OpenSettings(SettingsSection::Microphone),
                    ));
                }
            }

            let engine_changed = (snap.rms_db - self.telemetry.rms_db).abs() > 0.3
                || snap.gated != self.telemetry.gated
                || snap.running != self.telemetry.running
                || snap.input_device != self.telemetry.input_device
                || snap.monitor_device != self.telemetry.monitor_device
                || model_changed
                || snap.model_load.is_loading()
                || audio_route_changed
                || snap.sfx_playing != self.telemetry.sfx_playing
                || snap.status != self.telemetry.status
                || snap.engine_crashed != self.telemetry.engine_crashed
                || snap.last_error != self.telemetry.last_error
                || snap.error_seq != self.telemetry.error_seq
                || (snap.latency_ms - self.telemetry.latency_ms).abs() > 0.5
                || (snap.model_vram_mb - self.telemetry.model_vram_mb).abs() > 1.0;

            let gpu_changed = (g_snap.gpu_util_pct - self.gpu_stats.gpu_util_pct).abs() > 0.5
                || (g_snap.vram_pct - self.gpu_stats.vram_pct).abs() > 0.1
                || g_snap.gpu_name != self.gpu_stats.gpu_name;

            self.gpu_stats = g_snap;
            self.local_sfx_snap = local_sfx_snap;
            self.mic_test_snap = mic_test_snap;

            let banner_expired = self
                .banner_notice
                .as_ref()
                .is_some_and(|n| !n.is_error && n.created_at.elapsed() >= Duration::from_secs(4));
            if banner_expired {
                self.banner_notice = None;
            }

            let next_update = self.update_manager.snapshot();
            let update_changed = next_update != self.update_status;
            if update_changed {
                if let UpdateStatus::ReadyToInstall {
                    installer_path, ..
                } = &next_update
                {
                    let path = installer_path.clone();
                    self.update_manager.clear_ready();
                    self.update_status = UpdateStatus::Idle;
                    self.launch_downloaded_update(path, cx);
                    return;
                }
                self.update_status = next_update;
            }

            if engine_changed
                || gpu_changed
                || rt_changed
                || local_sfx_changed
                || mic_test_changed
                || banner_expired
                || update_changed
            {
                cx.notify();
            }
        }
        self.telemetry = snap;
    }

    fn update_audio_route(
        &mut self,
        telemetry: &EngineTelemetry,
        has_tick_error: &mut bool,
    ) -> bool {
        if telemetry.lost_device.is_some() {
            // Never route a broken startup or process stale soundpad completion events.
            return false;
        }
        let start_failed = self.pending_audio_start.as_ref().is_some_and(|start| {
            start.request_id == telemetry.request_id()
                && !telemetry.running
                && telemetry.last_error.is_some()
        });
        let model_failed = self.enabled && telemetry.model_load == ModelLoadState::Failed;
        let disconnected = (self.telemetry.running || self.telemetry.lost_device.is_some())
            && !telemetry.connected && !telemetry.running;
        if start_failed || model_failed || disconnected {
            self.mic_follow.reset_session();
            self.enabled = false;
            self.preview_only = false;
            self.mic_route_active = false;
            self.pending_audio_start = None;
            self.pending_soundpad_cleanup = None;
            let had_app = self.soundpad_app.take().is_some();
            self.soundpad_app_output = None;
            if had_app {
                self.bump_app_audio_generation();
            }
            let stop_result = if disconnected {
                None
            } else if model_failed {
                Some(
                    self.engine
                        .stop_failed_stream_and_wait(Duration::from_millis(350)),
                )
            } else {
                Some(self.engine.stop_stream_and_wait(Duration::from_millis(350)))
            };
            if let Err(error) = self.config.restore_app_output() {
                self.record_tick_error(error, has_tick_error);
            }
            if let Err(error) = self.config.restore_recording_route() {
                self.record_tick_error(error, has_tick_error);
            }
            if let Some((stop_req_id, outcome)) = stop_result {
                self.finish_hide_vbcable_after_stop(stop_req_id, outcome);
            } else {
                let _ = set_vbcable_render_visible(false);
                self.pending_hide_vbcable_stop_id = None;
            }
            if !*has_tick_error && (model_failed || disconnected || telemetry.engine_crashed) {
                let s = self.strings();
                let msg = telemetry
                    .model_error
                    .clone()
                    .or_else(|| telemetry.last_error.clone())
                    .unwrap_or_else(|| {
                        s.t("音频引擎意外退出，请查看日志定位原因。", "Audio engine exited unexpectedly.")
                            .to_string()
                    });
                self.banner_notice =
                    Some(BannerNotice::error_with_action(msg, BannerAction::ShowEngineLogs));
                *has_tick_error = true;
            }
            return true;
        }

        let sound_finished = should_handle_sfx_finish(telemetry, self.handled_sfx_finish_id);
        if sound_finished && self.pending_audio_start.is_none() {
            self.handled_sfx_finish_id = telemetry.sfx_playback_id;
            let had_app = self.soundpad_app.take().is_some();
            self.soundpad_app_output = None;
            if had_app {
                self.bump_app_audio_generation();
            }
            if let Err(error) = self.config.restore_app_output() {
                self.record_tick_error(error, has_tick_error);
            }
            if self.enabled {
                if had_app {
                    self.engine.stop_sfx();
                }
            } else {
                self.pending_soundpad_cleanup = Some(Instant::now() + Duration::from_millis(160));
            }
            return true;
        }

        if let Some(deadline) = self.pending_soundpad_cleanup {
            if Instant::now() >= deadline {
                self.pending_soundpad_cleanup = None;
                if !self.enabled && self.pending_audio_start.is_none() {
                    if let Err(error) = self.cleanup_audio_and_restore_mic() {
                        self.record_tick_error(error, has_tick_error);
                    }
                }
                return true;
            }
        }

        if self
            .pending_audio_start
            .as_ref()
            .is_some_and(|start| start.can_route(telemetry))
        {
            let start = self.pending_audio_start.take().expect("pending audio start");
            if let Some(cable) = start.cable_capture_id {
                if (start.wait_for_model || start.soundpad_source.is_some())
                    && !self.mic_route_active
                {
                    if let Err(error) = self.route_microphone(cable) {
                        let cleanup_err = self.cleanup_audio_and_restore_mic().err();
                        if start.wait_for_model {
                            self.enabled = false;
                        }
                        self.record_tick_error(error, has_tick_error);
                        if let Some(restore_error) = cleanup_err {
                            self.record_tick_error(restore_error, has_tick_error);
                        }
                        return true;
                    }
                }
            }
            if let Some(source) = start.soundpad_source {
                if !self.send_soundpad_source(source) && !self.enabled {
                    if self
                        .banner_notice
                        .as_ref()
                        .is_some_and(|notice| notice.is_error)
                    {
                        *has_tick_error = true;
                    }
                    if let Err(error) = self.cleanup_audio_and_restore_mic() {
                        self.record_tick_error(error, has_tick_error);
                    }
                }
            }
            return true;
        }

        false
    }

    pub(super) fn route_microphone(&mut self, cable_capture_id: String) -> Result<(), String> {
        self.config.restore_recording_route()?;
        let backup = capture_recording_route(cable_capture_id)?;
        self.audio_env = inspect_audio_environment();
        self.config.mic_route_backup = Some(backup.for_restore(
            &self.mic_follow.initial_roles, &self.audio_env,
        ));
        if let Err(error) = self.config.save_checked() {
            self.config.mic_route_backup = None;
            return Err(format!("无法保存麦克风恢复记录，默认设备未切换：{error}"));
        }
        if let Err(error) = apply_recording_route(&backup) {
            return match self.config.restore_recording_route() {
                Ok(()) => Err(error),
                Err(restore_error) => Err(format!("{error}。{restore_error}")),
            };
        }
        // The client can take only eCommunications during model warm-up,
        // between start selection and routing. The backup is the last snapshot
        // before VB-CABLE masks those roles.
        if self.enabled {
            self.mic_follow.observe_roles(&self.audio_env, backup.previous());
        }
        self.mic_route_active = true;
        Ok(())
    }

    fn handle_window_close_request(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.allow_real_close {
            return true;
        }

        match self.config.close_action {
            CloseAction::Ask => {
                if !self.show_close_dialog {
                    self.show_close_dialog = true;
                    self.close_return_focus = window.focused(cx);
                    self.close_dialog_focus.focus(window, cx);
                    cx.notify();
                }
                false
            }
            CloseAction::MinimizeToTray => {
                self.minimize_to_tray(cx);
                false
            }
            CloseAction::Exit => {
                self.perform_clean_exit(cx);
                true
            }
        }
    }

    pub(super) fn cancel_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_close_dialog = false;
        self.close_dialog_remember = false;
        if let Some(focus) = self.close_return_focus.take() {
            focus.focus(window, cx);
        } else {
            window.blur(cx);
        }
        cx.notify();
    }
}

impl Render for EasyRvcApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.pending_focus_setup_wizard && self.show_setup_wizard {
            self.pending_focus_setup_wizard = false;
            self.setup_wizard_focus.focus(window, cx);
        }
        let s = self.strings();
        let sp = Spectrum::of(cx.theme().is_dark(), self.config.color_scheme);
        let viewport = window.viewport_size();
        let vw: f32 = viewport.width.into();
        let vh: f32 = viewport.height.into();

        let sidebar_collapsed = self.sidebar_collapsed.unwrap_or(vw < 1040.0);
        let sidebar_w = if sidebar_collapsed { 64.0 } else { 204.0 };
        let content_w = (vw - sidebar_w).max(320.0);
        let content_h = (vh - STATUS_BAR_HEIGHT).max(320.0);

        let mut right_pane = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .bg(sp.layer_1);

        if let Some(notice) = &self.banner_notice {
            let (bg, fg, icon) = if notice.is_error {
                (sp.negative_soft, sp.negative, IconName::CircleAlert)
            } else {
                (sp.positive_soft, sp.positive, IconName::CircleCheck)
            };
            let action_btn = notice.action.map(|action| {
                let label = match action {
                    BannerAction::OpenSettings(SettingsSection::Runtime) => {
                        s.t("配置运行环境", "Set Up Runtime")
                    }
                    BannerAction::OpenSettings(SettingsSection::Microphone) => {
                        s.t("检查 VB-CABLE", "Check VB-CABLE")
                    }
                    BannerAction::OpenSettings(SettingsSection::Folders) => {
                        s.t("前往目录设置", "Open Folder Settings")
                    }
                    BannerAction::OpenSettings(_) => s.t("前往设置", "Open Settings"),
                    BannerAction::ShowEngineLogs => s.t("查看日志", "View Logs"),
                };
                action_button(
                    "banner-action-btn",
                    sp,
                    ActionTone::Selected,
                    Some(IconName::ArrowRight),
                    label,
                    true,
                    cx.listener(move |this, _, window, cx| match action {
                        BannerAction::OpenSettings(section) => {
                            this.open_settings_section(section, cx);
                        }
                        BannerAction::ShowEngineLogs => {
                            this.open_engine_logs(window, cx);
                        }
                    }),
                )
            });

            right_pane = right_pane.child(
                h_flex()
                    .id("app-notice")
                    .role(if notice.is_error { Role::Alert } else { Role::Status })
                    .aria_label(notice.message.clone())
                    .w_full()
                    .flex_shrink_0()
                    .px(px(16.0))
                    .py(px(8.0))
                    .bg(bg)
                    .border_b(px(0.5))
                    .border_color(sp.border_subtle)
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.0))
                            .child(Icon::new(icon).size(px(14.0)).text_color(fg))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(sp.text_primary)
                                    .child(notice.message.clone()),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(6.0))
                            .children(action_btn)
                            .child(icon_button(
                                "banner-close-btn",
                                sp,
                                s.t("关闭提示", "Dismiss Notice"),
                                false,
                                true,
                                24.0,
                                Icon::new(IconName::X)
                                    .size(px(13.0))
                                    .text_color(sp.text_secondary),
                                cx.listener(|this, _, _, cx| {
                                    this.banner_notice = None;
                                    cx.notify();
                                }),
                            )),
                    ),
            );
        }

        let body = match self.active_tab {
            ActiveTab::Home => self
                .render_home_tab(s, sp, content_w, content_h, cx)
                .into_any_element(),
            ActiveTab::Soundpad => div()
                .id("soundpad-scroll-body")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scrollbar()
                .child(
                    div()
                        .w_full()
                        .px(px(24.0))
                        .py(px(20.0))
                        .child(self.render_soundpad_tab(s, sp, content_w - 48.0, cx)),
                )
                .into_any_element(),
            ActiveTab::Settings => v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(self.render_settings_tab_bar(s, sp, cx))
                .child(
                    div()
                        .id(("settings-scroll-body", self.active_settings_section.index()))
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_y_scrollbar()
                        .child(
                            v_flex()
                                .w_full()
                                .px(px(24.0))
                                .pt(px(16.0))
                                .pb(px(24.0))
                                .items_center()
                                .child(
                                    div()
                                        .w_full()
                                        .max_w(px(920.0))
                                        .child(self.render_active_settings_section(
                                            s,
                                            sp,
                                            content_w - 48.0,
                                            cx,
                                        )),
                                ),
                        ),
                )
                .into_any_element(),
        };

        right_pane = right_pane
            .child(body)
            .child(self.render_telemetry_bar(s, sp, content_w, cx));

        let mut root = h_flex()
            .relative()
            .size_full()
            .font_family(cx.theme().font_family.clone())
            .bg(sp.layer_1)
            .text_color(sp.text_primary)
            .child(self.render_sidebar(s, sp, sidebar_collapsed, cx))
            .child(right_pane);

        if self.show_close_dialog {
            root = root.child(self.render_close_dialog(s, sp, cx));
        } else if self.show_engine_logs_dialog {
            root = root.child(self.render_engine_logs_dialog(s, sp, cx));
        } else if self.show_setup_wizard {
            root = root.child(self.render_setup_wizard_dialog(s, sp, cx));
        }

        root
    }
}
