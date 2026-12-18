use crate::config::{CloseAction, DownloadMirror, F0Method, HotkeyConfig, LatencyMode};
use crate::engine_bridge::{EngineBridge, ModelLoadState};
use crate::i18n::LanguageSetting;
use crate::model_import::import_paths_into_models_dir;
use crate::runtime_setup::{available_gib, normalize_runtime_root, SetupPhase};
use crate::update_check::{ReleaseUpdate, UpdateErrorStage, UpdateStatus, launch_installer};
use crate::preset_sounds::{PresetDownloadReport, download_preset_sounds};
use crate::scanner::{VoiceModel, scan_models, scan_sounds};
use crate::ui::app_view::{
    ActiveTab, EasyRvcApp, HotkeyCaptureTarget, SettingsSection, SoundpadOutput, SoundpadSource,
    model_load_label,
};
use crate::ui::hotkeys::format_captured_keystroke;
use crate::ui::state::{BannerAction, BannerNotice};
use crate::ui::theme::{self, ColorScheme, ThemeMode};
use crate::win_audio::{
    AudioEndpoint, hide_window, inspect_audio_environment, launch_vbcable_installer,
    launch_vbcable_organizer, open_folder, open_url, set_vbcable_render_visible,
};
use gpui_kit::{ClipboardItem, Context, Keystroke, Window};
use serde_json::json;
use std::path::{Path, PathBuf};

impl EasyRvcApp {
    fn restore_overlay_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(focus) = self.overlay_return_focus.take() {
            focus.focus(window, cx);
        } else {
            window.blur(cx);
        }
    }

    pub(super) fn dismiss_setup_wizard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_setup_wizard = false;
        self.runtime_prompted_install = true;
        self.restore_overlay_focus(window, cx);
        cx.notify();
    }

    pub(super) fn open_engine_logs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.show_engine_logs_dialog {
            self.overlay_return_focus = window.focused(cx);
            self.show_engine_logs_dialog = true;
        }
        self.engine_logs_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn dismiss_engine_logs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_engine_logs_dialog = false;
        self.restore_overlay_focus(window, cx);
        cx.notify();
    }

    pub fn minimize_to_tray(&mut self, cx: &mut Context<Self>) {
        self.show_close_dialog = false;
        self.close_return_focus = None;
        self.mic_tester.stop();
        self.mic_test_snap = self.mic_tester.snapshot();
        self.minimized_to_tray = true;
        self.gpu_monitor.set_paused(true);
        hide_window(self.hwnd_raw);
        cx.notify();
    }

    pub fn perform_clean_exit(&mut self, cx: &mut Context<Self>) {
        self.show_close_dialog = false;
        self.allow_real_close = true;
        self.local_sfx.stop();
        self.mic_tester.stop();
        self.runtime_manager.cancel();
        self.config.flush_selected_model_sidecar();
        self.config.save();
        let _ = self.cleanup_audio_and_restore_mic();
        if self.pending_hide_vbcable_stop_id.take().is_some() {
            self.engine.shutdown();
            let _ = set_vbcable_render_visible(false);
        }
        cx.quit();
    }

    pub fn confirm_close_minimize(&mut self, cx: &mut Context<Self>) {
        if self.close_dialog_remember {
            self.config.close_action = CloseAction::MinimizeToTray;
            self.config.save();
        }
        self.minimize_to_tray(cx);
    }

    pub fn confirm_close_exit(&mut self, cx: &mut Context<Self>) {
        if self.close_dialog_remember {
            self.config.close_action = CloseAction::Exit;
            self.config.save();
        }
        self.perform_clean_exit(cx);
    }

    pub fn set_theme_mode(&mut self, mode: ThemeMode, window: &mut Window, cx: &mut Context<Self>) {
        self.config.theme_mode = mode;
        self.config.save();
        theme::apply_theme(mode, self.config.color_scheme, Some(window), cx);
        cx.notify();
    }

    pub fn set_color_scheme(
        &mut self,
        scheme: ColorScheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.config.color_scheme == scheme {
            return;
        }
        self.config.color_scheme = scheme;
        self.config.save();
        theme::apply_theme(self.config.theme_mode, scheme, Some(window), cx);
        cx.notify();
    }

    pub fn effective_input_mic(&self) -> Option<&AudioEndpoint> {
        self.mic_follow.selected(&self.audio_env, self.config.preferred_input_device.as_deref())
    }

    pub fn select_input_microphone(&mut self, device: Option<String>, cx: &mut Context<Self>) {
        if self.config.preferred_input_device == device {
            return;
        }
        self.config.preferred_input_device = device;
        self.config.save();
        if self.enabled {
            self.mic_follow.request_refresh();
        } else if self.mic_tester.is_active() {
            // Only restart mic test if the user explicitly started testing beforehand.
            self.mic_tester.stop();
            self.start_mic_test_inner(cx);
        }
        cx.notify();
    }

    pub fn toggle_mic_test(&mut self, cx: &mut Context<Self>) {
        if self.mic_tester.is_active() {
            self.mic_tester.stop();
            self.mic_test_snap = self.mic_tester.snapshot();
            cx.notify();
            return;
        }
        self.start_mic_test_inner(cx);
        cx.notify();
    }

    fn start_mic_test_inner(&mut self, cx: &mut Context<Self>) {
        let s = self.strings();
        if self.enabled {
            self.banner_notice = Some(BannerNotice::info(s.t(
                "实时变声运行中，请先停止变声再进行本机麦克风测试。",
                "Stop voice changing before running the local microphone test.",
            )));
            cx.notify();
            return;
        }
        self.audio_env = inspect_audio_environment();
        let Some(mic) = self.effective_input_mic().cloned() else {
            self.banner_notice = Some(BannerNotice::error(s.t(
                "未检测到可用的物理麦克风，请检查设备连接。",
                "No physical microphone detected. Check your device connection.",
            )));
            return;
        };
        let speaker_id = self
            .audio_env
            .default_physical_speaker()
            .map(|d| d.id.clone());
        self.mic_tester.start(mic.id, speaker_id, true);
        self.mic_test_snap = self.mic_tester.snapshot();
    }

    pub fn set_language(
        &mut self,
        lang: LanguageSetting,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.config.language = lang;
        self.config.save();
        let s = self.strings();
        self.tray.set_language(s);
        let placeholder = s.t("搜索声音模型名称...", "Search voice models...");
        self.model_search_input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
        });
        cx.notify();
    }

    pub fn open_external_link(&self, url: &str) {
        let _ = open_url(url);
    }

    pub fn selected_model(&self) -> Option<&VoiceModel> {
        let target = self.config.selected_model_path.as_deref()?;
        self.models
            .iter()
            .find(|m| m.pth_path.to_string_lossy() == target)
    }

    pub fn current_pitch(&self) -> i32 {
        self.config
            .pitch_for_model(self.config.selected_model_path.as_deref())
    }

    pub fn current_index_rate(&self) -> f32 {
        self.config
            .index_rate_for_model(self.config.selected_model_path.as_deref())
    }

    pub fn toggle_favorite_model(&mut self, pth_path: String, cx: &mut Context<Self>) {
        self.config.toggle_favorite_model(&pth_path);
        self.config.save();
        cx.notify();
    }

    pub fn set_clip_volume(&mut self, clip_path: String, gain: f32, cx: &mut Context<Self>) {
        self.config.set_clip_volume_for(&clip_path, gain);
        self.config.save();
        // If this clip is currently playing locally, update gain immediately.
        if self.local_sfx_snap.playing
            && self
                .local_sfx_snap
                .path
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(&clip_path))
        {
            let eff = self.config.sfx_volume * self.config.clip_volume_for(&clip_path);
            self.local_sfx.set_volume(eff);
        }
        cx.notify();
    }

    pub fn import_model_paths(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let s = self.strings();
        let models_dir = PathBuf::from(&self.config.models_dir);
        match import_paths_into_models_dir(&paths, &models_dir) {
            Ok(summary) => {
                if summary.total_imported() == 0 {
                    self.banner_notice = Some(BannerNotice::error(s.t(
                        "未在拖入的文件中找到 .pth / .index 模型或包含模型的 .zip 压缩包。",
                        "No .pth / .index model files or model .zip archives were found in the dropped items.",
                    )));
                    cx.notify();
                    return;
                }
                self.models = scan_models(&models_dir);
                self.config.hydrate_model_sidecars(&self.models);
                if let Some(first_pth) = summary.imported_pth.first() {
                    let target = first_pth.to_string_lossy().to_string();
                    if let Some(found) = self
                        .models
                        .iter()
                        .find(|m| m.pth_path.to_string_lossy().eq_ignore_ascii_case(&target))
                    {
                        let p = found.pth_path.to_string_lossy().to_string();
                        self.select_model(p, window, cx);
                    }
                }
                let pth_n = summary.imported_pth.len();
                let idx_n = summary.imported_index;
                self.banner_notice = Some(BannerNotice::info(if s.is_zh() {
                    if idx_n > 0 {
                        format!("已导入 {pth_n} 个模型和 {idx_n} 个索引文件")
                    } else {
                        format!("已导入 {pth_n} 个声音模型")
                    }
                } else if s.is_ja() {
                    if idx_n > 0 {
                        format!("{pth_n} 件のモデルと {idx_n} 件のインデックスをインポートしました")
                    } else {
                        format!("{pth_n} 件の音声モデルをインポートしました")
                    }
                } else if idx_n > 0 {
                    format!("Imported {pth_n} model(s) and {idx_n} index file(s)")
                } else {
                    format!("Imported {pth_n} voice model(s)")
                }));
                cx.notify();
            }
            Err(err) => {
                self.banner_notice = Some(BannerNotice::error(err));
                cx.notify();
            }
        }
    }

    pub fn open_import_models_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.folder_picker_open {
            return;
        }
        self.folder_picker_open = true;
        let s = self.strings();
        let title = s
            .t("选择模型文件 (.pth / .zip / .index)", "Select Model Files (.pth / .zip / .index)")
            .to_string();
        let filter_label = s
            .t("RVC 模型或压缩包", "RVC Models or ZIP")
            .to_string();
        let picked = std::thread::spawn(move || {
            rfd::FileDialog::new()
                .set_title(title)
                .add_filter(filter_label, &["pth", "zip", "index"])
                .pick_files()
        })
        .join()
        .ok()
        .flatten();
        self.folder_picker_open = false;
        if let Some(files) = picked {
            self.import_model_paths(files, window, cx);
        }
    }

    pub fn build_diagnostics_report(&self) -> String {
        let mut lines = Vec::new();
        lines.push(format!("=== Easy-RVC Diagnostics (v{}) ===", env!("CARGO_PKG_VERSION")));
        lines.push(format!("OS: {} ({})", std::env::consts::OS, std::env::consts::ARCH));
        lines.push(format!("Language: {:?} (active: {:?})", self.config.language, self.strings().lang));
        lines.push(format!(
            "GPU Plan: {} | Recommended: {:?} | ROCm gfx: {:?}",
            self.gpu_plan.primary_gpu, self.gpu_plan.recommended, self.gpu_plan.rocm_gfx
        ));
        if self.gpu_stats.vram_total_gb > 0.1 {
            lines.push(format!(
                "GPU Live: {:.0}% util | VRAM {:.1}/{:.1} GiB ({:.0}%) | Model {:.0} MB",
                self.gpu_stats.gpu_util_pct,
                self.gpu_stats.vram_used_gb,
                self.gpu_stats.vram_total_gb,
                self.gpu_stats.vram_pct,
                self.telemetry.model_vram_mb,
            ));
        }
        lines.push(format!(
            "Runtime: ready={} | phase={:?} | root={} | free={:?} GiB",
            self.runtime_ready,
            self.runtime_setup.phase,
            self.runtime_root.display(),
            self.runtime_free_gib,
        ));
        if let Some(rt) = self.engine.verified_runtime() {
            lines.push(format!("Runtime Python: {} ({})", rt.python.display(), rt.summary));
        }
        lines.push(format!(
            "Download Mirror: {:?} (china={}, hf={})",
            self.config.download_mirror,
            self.config.download_mirror.use_china_mirrors(),
            self.config.download_mirror.hf_endpoint(),
        ));
        if let Some(err) = &self.runtime_setup.error {
            lines.push(format!("Runtime Error: {err}"));
        }
        lines.push(format!(
            "VB-CABLE: ready={} | driver_installed={} | capture={:?} | render={:?}",
            self.audio_env.has_vbcable(),
            self.audio_env.vbcable_driver_installed,
            self.audio_env.vbcable_capture.as_ref().map(|d| &d.name),
            self.audio_env.vbcable_render.as_ref().map(|d| &d.name),
        ));
        lines.push(format!(
            "Input Mic: {:?} | Monitor Speaker: {:?}",
            self.effective_input_mic().map(|d| &d.name),
            self.audio_env.default_physical_speaker().map(|d| &d.name),
        ));
        lines.push(format!(
            "Engine: running={} | enabled={} | preview_only={} | model_load={:?} | latency={:.1}ms | f0={} | preset={} | index={:.2}",
            self.telemetry.running,
            self.enabled,
            self.preview_only,
            self.telemetry.model_load,
            self.telemetry.latency_ms,
            self.config.f0_method.as_str(),
            self.config.latency_mode.as_str(),
            self.current_index_rate(),
        ));
        if let Some(err) = &self.telemetry.model_error {
            lines.push(format!("Model Error: {err}"));
        }
        if let Some(err) = &self.telemetry.last_error {
            lines.push(format!("Last Engine Error: {err}"));
        }
        let recent = self.engine.recent_logs();
        if !recent.is_empty() {
            lines.push("--- Recent Engine Logs ---".to_string());
            for entry in recent.iter().rev().take(30).rev() {
                lines.push(entry.clone());
            }
        }
        lines.join("\n")
    }

    pub fn copy_diagnostics_report(&mut self, cx: &mut Context<Self>) {
        let report = self.build_diagnostics_report();
        cx.write_to_clipboard(ClipboardItem::new_string(report));
        let s = self.strings();
        self.banner_notice = Some(BannerNotice::info(s.t(
            "已复制诊断信息到剪贴板，可直接粘贴用于反馈问题。",
            "Diagnostic report copied to clipboard.",
        )));
        cx.notify();
    }

    pub fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        self.update_manager.check_now(env!("CARGO_PKG_VERSION"));
        self.update_status = self.update_manager.snapshot();
        cx.notify();
    }

    pub fn dismiss_update_notice(&mut self, cx: &mut Context<Self>) {
        self.update_manager.dismiss_notice();
        self.update_status = self.update_manager.snapshot();
        cx.notify();
    }

    pub fn start_update_download(&mut self, update: ReleaseUpdate, cx: &mut Context<Self>) {
        self.update_manager
            .start_download(update, env!("CARGO_PKG_VERSION"));
        self.update_status = self.update_manager.snapshot();
        cx.notify();
    }

    pub(super) fn launch_downloaded_update(&mut self, installer_path: PathBuf, cx: &mut Context<Self>) {
        let _ = self.cleanup_audio_and_restore_mic();
        self.config.flush_selected_model_sidecar();
        self.config.save();
        self.engine.shutdown();
        match launch_installer(&installer_path) {
            Ok(()) => {
                self.allow_real_close = true;
                cx.quit();
            }
            Err(err) => {
                self.update_status = UpdateStatus::Error {
                    stage: UpdateErrorStage::Update,
                    message: err,
                    fallback_url: "https://github.com/lumia1998/easy-rvc/releases".into(),
                };
                cx.notify();
            }
        }
    }

    pub(super) fn set_pitch_internal(&mut self, pitch: i32, persist: bool, cx: &mut Context<Self>) {
        let clamped = pitch.clamp(-24, 24);
        let key = self.config.selected_model_path.clone();
        self.config.set_pitch_for_model(key.as_deref(), clamped);
        if persist {
            self.config.save();
        }
        if self.enabled {
            self.engine.update_live(json!({ "pitch": clamped }));
        }
        cx.notify();
    }

    pub fn set_pitch(&mut self, pitch: i32, window: &mut Window, cx: &mut Context<Self>) {
        let clamped = pitch.clamp(-24, 24);
        self.set_pitch_internal(clamped, true, cx);
        self.pitch_slider.update(cx, |slider, cx| {
            slider.set_value(clamped as f32, window, cx);
        });
    }

    pub fn select_model(&mut self, pth_path: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.config.selected_model_path.as_deref() == Some(&pth_path) {
            return;
        }
        let restart = self.enabled;
        let was_preview_only = self.preview_only;
        let preserved_app_playback = restart
            .then(|| {
                self.soundpad_app
                    .clone()
                    .zip(self.soundpad_app_output)
                    .or_else(|| {
                        self.pending_audio_start.as_ref().and_then(|start| {
                            start
                                .soundpad_source
                                .as_ref()
                                .and_then(|pb| match &pb.source {
                                    SoundpadSource::App(app) => Some((app.clone(), pb.output)),
                                    SoundpadSource::File(_) => None,
                                })
                        })
                    })
            })
            .flatten();
        let keep_mic_app_route = preserved_app_playback
            .as_ref()
            .is_some_and(|(_, output)| *output == SoundpadOutput::Mic)
            && self.mic_route_active
            && self.config.mic_route_backup.is_some();
        if restart {
            self.enabled = false;
            self.preview_only = false;
            self.pending_audio_start = None;
            self.pending_soundpad_cleanup = None;
            self.engine.stop_stream_keep_cache();
            let restored = if keep_mic_app_route {
                Ok(())
            } else {
                self.mic_route_active = false;
                let app_restore = self.config.restore_app_output();
                let mic_restore = self.config.restore_recording_route();
                match (app_restore, mic_restore) {
                    (Ok(()), Ok(())) => Ok(()),
                    (Err(e), Ok(())) | (Ok(()), Err(e)) => Err(e),
                    (Err(e1), Err(e2)) => Err(format!("{e1}。{e2}")),
                }
            };
            self.telemetry = self.engine.snapshot();
            self.tray
                .set_model_status(model_load_label(self.telemetry.model_load, self.strings()));
            if let Err(error) = restored {
                if !keep_mic_app_route {
                    if self.soundpad_app.take().is_some() {
                        self.bump_app_audio_generation();
                    }
                    self.soundpad_app_output = None;
                }
                self.banner_notice = Some(BannerNotice::error(error));
                cx.notify();
                return;
            }
        }
        self.config.flush_selected_model_sidecar();
        self.config.selected_model_path = Some(pth_path);
        self.config.save();
        if self.telemetry.model_load == ModelLoadState::Failed {
            self.engine.clear_model_failure();
            self.telemetry = self.engine.snapshot();
            self.tray
                .set_model_status(model_load_label(self.telemetry.model_load, self.strings()));
            self.banner_notice = None;
        }
        let pitch = self.current_pitch() as f32;
        self.pitch_slider.update(cx, |slider, cx| {
            slider.set_value(pitch, window, cx);
        });
        let index_pct = (self.current_index_rate() * 100.0).round();
        self.index_rate_slider.update(cx, |slider, cx| {
            slider.set_value(index_pct, window, cx);
        });
        if restart {
            if was_preview_only {
                self.start_local_voice_preview(cx);
            } else {
                if let Some((app, output)) = preserved_app_playback {
                    self.soundpad_app = Some(app);
                    self.soundpad_app_output = Some(output);
                    self.bump_app_audio_generation();
                }
                if !self.start_voice_pipeline(true, cx) {
                    let existing_err = self
                        .banner_notice
                        .as_ref()
                        .filter(|n| n.is_error)
                        .map(|n| n.message.clone());
                    if let Err(restore_error) = self.cleanup_audio_and_restore_mic() {
                        let merged = match existing_err {
                            Some(err) if !err.contains(&restore_error) => {
                                format!("{err}。{restore_error}")
                            }
                            _ => restore_error,
                        };
                        self.banner_notice = Some(BannerNotice::error(merged));
                    }
                }
            }
        }
        cx.notify();
    }

    pub fn set_f0_method(&mut self, method: F0Method, cx: &mut Context<Self>) {
        if self.config.f0_method == method {
            return;
        }
        self.config.f0_method = method;
        self.config.save();
        if self.enabled {
            self.restart_active_voice(cx);
        }
        cx.notify();
    }

    pub(super) fn set_index_rate_internal(
        &mut self,
        rate: f32,
        persist: bool,
        cx: &mut Context<Self>,
    ) {
        let clamped = rate.clamp(0.0, 1.0);
        let key = self.config.selected_model_path.clone();
        self.config.set_index_rate_for_model(key.as_deref(), clamped);
        if persist {
            self.config.save();
        }
        if self.enabled {
            self.engine.update_live(json!({ "index_rate": clamped }));
        }
        cx.notify();
    }

    pub fn set_index_rate(&mut self, rate: f32, window: &mut Window, cx: &mut Context<Self>) {
        let clamped = rate.clamp(0.0, 1.0);
        self.set_index_rate_internal(clamped, true, cx);
        self.index_rate_slider.update(cx, |slider, cx| {
            slider.set_value((clamped * 100.0).round(), window, cx);
        });
    }

    pub fn set_latency_mode(&mut self, mode: LatencyMode, cx: &mut Context<Self>) {
        if self.config.latency_mode == mode {
            return;
        }
        self.config.latency_mode = mode;
        self.config.save();
        if self.enabled {
            self.restart_active_voice(cx);
        }
        cx.notify();
    }

    pub fn reset_engine_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = self.strings();
        self.config.reset_engine_defaults();
        self.config.save();
        let rate_pct = (self.current_index_rate() * 100.0).round();
        self.index_rate_slider.update(cx, |slider, cx| {
            slider.set_value(rate_pct, window, cx);
        });
        let threshold = self.config.threshold_db;
        self.gate_slider.update(cx, |slider, cx| {
            slider.set_value(threshold, window, cx);
        });
        if self.enabled {
            self.restart_active_voice(cx);
        }
        self.banner_notice = Some(BannerNotice::info(
            s.t("已恢复默认配置。", "Restored default settings."),
        ));
        cx.notify();
    }

    pub(super) fn set_threshold_db_internal(
        &mut self,
        db: f32,
        persist: bool,
        cx: &mut Context<Self>,
    ) {
        let clamped = db.clamp(-75.0, 0.0);
        self.config.threshold_db = clamped;
        if persist {
            self.config.save();
        }
        if self.enabled || self.telemetry.running {
            self.engine.update_live(json!({ "threshold_db": clamped }));
        }
        cx.notify();
    }

    pub fn set_threshold_db(&mut self, db: f32, window: &mut Window, cx: &mut Context<Self>) {
        let clamped = db.clamp(-75.0, 0.0);
        self.set_threshold_db_internal(clamped, true, cx);
        self.gate_slider.update(cx, |slider, cx| {
            slider.set_value(clamped, window, cx);
        });
    }

    pub fn set_vad_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.config.vad_enabled = enabled;
        self.config.save();
        if self.enabled || self.telemetry.running {
            self.engine
                .update_live(json!({ "vad_enabled": self.config.vad_enabled }));
        }
        cx.notify();
    }

    pub fn set_monitor_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.config.monitor_enabled = enabled;
        self.config.save();
        if self.enabled || self.telemetry.running {
            let effective_monitor = self.preview_only || self.config.monitor_enabled;
            self.engine
                .update_live(json!({ "monitor_enabled": effective_monitor }));
        }
        cx.notify();
    }

    pub(super) fn set_sfx_volume_internal(
        &mut self,
        vol: f32,
        persist: bool,
        cx: &mut Context<Self>,
    ) {
        let clamped = vol.clamp(0.0, 1.0);
        self.config.sfx_volume = clamped;
        let active_clip_gain = self
            .local_sfx_snap
            .path
            .as_deref()
            .map(|p| self.config.clip_volume_for(p))
            .unwrap_or(1.0);
        self.local_sfx.set_volume(clamped * active_clip_gain);
        if persist {
            self.config.save();
        }
        if self.enabled || self.telemetry.running {
            self.engine.update_live(json!({ "sfx_volume": clamped }));
        }
        cx.notify();
    }

    pub fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        let s = self.strings();
        self.audio_env = inspect_audio_environment();
        let has_mic = !self.audio_env.physical_mics().is_empty();
        self.banner_notice = Some(if !self.audio_env.has_vbcable() {
            if self.audio_env.vbcable_installed_but_unavailable() {
                BannerNotice::error(s.t(
                    "检测到本机已安装 VB-CABLE 驱动，但当前未发现可用录制端点（可能被禁用、处于远程桌面模式或尚未重启），启用或重启后再点「刷新」。",
                    "VB-CABLE driver is installed, but no active capture endpoint is visible (disabled, Remote Desktop audio, or pending reboot). Enable or reboot and click Refresh.",
                ))
            } else {
                BannerNotice::error_with_action(
                    s.t(
                        "尚未检测到虚拟麦克风（VB-CABLE），请先安装 VB-CABLE 驱动。",
                        "VB-CABLE not detected. Install the virtual audio driver first.",
                    ),
                    BannerAction::OpenSettings(SettingsSection::Microphone),
                )
            }
        } else if !has_mic {
            BannerNotice::error(s.t(
                "VB-CABLE 已就绪，但未检测到可用的物理麦克风，请插入或启用麦克风后重试。",
                "VB-CABLE is ready, but no physical microphone was detected. Connect or enable a microphone and refresh.",
            ))
        } else {
            BannerNotice::info(s.t(
                "物理麦克风与 VB-CABLE 均已就绪，回到首页点击开启即可使用。",
                "Microphone and VB-CABLE are both ready. Go to Voice Changer and click Start.",
            ))
        });
        cx.notify();
    }

    fn handle_removed_selected_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = self.strings();
        self.config.selected_model_path = None;
        self.selected_model_category = None;
        let was_enabled = self.enabled;
        let restore_error = if was_enabled {
            let result = self.cleanup_audio_and_restore_mic();
            self.enabled = false;
            result.err()
        } else {
            self.engine.clear_model_failure();
            None
        };
        self.telemetry = self.engine.snapshot();
        self.tray
            .set_model_status(model_load_label(self.telemetry.model_load, s));
        self.config.save();
        self.pitch_slider
            .update(cx, |slider, cx| slider.set_value(0.0, window, cx));
        self.banner_notice = Some(BannerNotice::error(restore_error.unwrap_or_else(|| {
            if was_enabled {
                s.t(
                    "找不到当前模型文件，已停止变声。请重新选择音色。",
                    "Voice changing stopped because the active model file is missing. Select another voice to continue.",
                )
            } else {
                s.t(
                    "当前目录中找不到上次选择的音色，请重新选择模型。",
                    "The previously selected voice is missing. Select a model to continue.",
                )
            }
            .into()
        })));
        cx.notify();
    }

    pub fn rescan_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = self.strings();
        let previous = self.config.selected_model_path.clone();
        self.models = scan_models(Path::new(&self.config.models_dir));
        self.config.hydrate_model_sidecars(&self.models);
        if previous.is_some() && self.selected_model().is_none() {
            self.handle_removed_selected_model(window, cx);
            return;
        }
        if previous.is_none() && !self.models.is_empty() {
            let path = self.models[0].pth_path.to_string_lossy().into_owned();
            self.select_model(path, window, cx);
        }
        self.banner_notice = Some(if self.models.is_empty() {
            let has_archive = std::fs::read_dir(&self.config.models_dir)
                .ok()
                .is_some_and(|entries| {
                    entries.flatten().any(|entry| {
                        entry
                            .path()
                            .extension()
                            .and_then(|ext| ext.to_str())
                            .is_some_and(|ext| {
                                ext.eq_ignore_ascii_case("zip")
                                    || ext.eq_ignore_ascii_case("7z")
                                    || ext.eq_ignore_ascii_case("rar")
                            })
                    })
                });
            BannerNotice::error_with_action(
                if has_archive {
                    s.t(
                        "未找到 .pth 模型，但检测到目录中有压缩包（.zip/.7z/.rar），请先解压出 .pth 文件后再刷新。",
                        "No .pth models found, but archive files (.zip/.7z/.rar) were detected. Extract the .pth files first, then click Refresh.",
                    )
                } else {
                    s.t(
                        "这个文件夹里没有找到 .pth 模型，请放入解压后的 .pth 文件或更换模型文件夹。",
                        "No .pth models were found in this folder. Place extracted .pth files here or choose another folder.",
                    )
                },
                BannerAction::OpenSettings(SettingsSection::Folders),
            )
        } else {
            BannerNotice::info(if s.is_zh() {
                format!("已扫描到 {} 个声音模型", self.models.len())
            } else if s.is_ja() {
                format!("{} 個の音声モデルが見つかりました", self.models.len())
            } else {
                format!("Found {} voice model(s)", self.models.len())
            })
        });
        cx.notify();
    }

    pub(super) fn silent_rescan_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = self.config.selected_model_path.clone();
        let scanned = scan_models(Path::new(&self.config.models_dir));
        let changed = scanned.len() != self.models.len()
            || scanned
                .iter()
                .zip(self.models.iter())
                .any(|(a, b)| a.pth_path != b.pth_path || a.index_path != b.index_path);
        if !changed {
            return;
        }
        self.models = scanned;
        self.config.hydrate_model_sidecars(&self.models);
        if previous.is_some() && self.selected_model().is_none() {
            self.handle_removed_selected_model(window, cx);
            return;
        }
        if previous.is_none() && !self.models.is_empty() {
            let path = self.models[0].pth_path.to_string_lossy().to_string();
            self.select_model(path, window, cx);
        }
        cx.notify();
    }

    pub(super) fn silent_rescan_sounds(&mut self, cx: &mut Context<Self>) {
        let scanned = scan_sounds(Path::new(&self.config.soundpad_dir));
        let changed = scanned.len() != self.sounds.len()
            || scanned
                .iter()
                .zip(self.sounds.iter())
                .any(|(a, b)| a.path != b.path);
        if !changed {
            return;
        }
        self.sounds = scanned;
        if self.config.sync_soundpad_hotkeys(&self.sounds) {
            self.config.save();
        }
        cx.notify();
    }

    pub fn rescan_sounds(&mut self, cx: &mut Context<Self>) {
        let s = self.strings();
        self.sounds = scan_sounds(Path::new(&self.config.soundpad_dir));
        if self.config.sync_soundpad_hotkeys(&self.sounds) {
            self.config.save();
        }
        self.banner_notice = Some(BannerNotice::info(if s.is_zh() {
            format!("已扫描到 {} 个本地音效", self.sounds.len())
        } else if s.is_ja() {
            format!("{} 個のサウンドクリップが見つかりました", self.sounds.len())
        } else {
            format!("Found {} sound clip(s)", self.sounds.len())
        }));
        cx.notify();
    }

    pub(super) fn preset_download_label(&self) -> String {
        let (done, total) = self.preset_progress;
        if total == 0 {
            self.strings().t("下载中", "Downloading").into()
        } else {
            format!("{done}/{total}")
        }
    }

    pub(super) fn preset_model_download_label(&self) -> String {
        let (done, total) = self.preset_model_progress;
        if total == 0 {
            self.strings().t("下载中", "Downloading").into()
        } else {
            format!("{done}/{total}")
        }
    }

    pub fn download_preset_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.preset_model_download.is_some() {
            return;
        }
        let dest = PathBuf::from(&self.config.models_dir);
        if dest.as_os_str().is_empty() {
            return;
        }
        let use_china_mirror = self.config.download_mirror.use_china_mirrors();
        let (tx, rx) = std::sync::mpsc::channel();
        self.preset_model_download = Some(rx);
        self.preset_model_progress = (0, 0);
        let s = self.strings();
        self.banner_notice = Some(BannerNotice::info(s.t(
            "正在下载内置模型（曼波、牢大）…",
            "Downloading built-in models (Manbo, Laoda)…",
        )));
        cx.notify();
        cx.spawn_in(window, async move |weak_view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    crate::preset_models::download_preset_models(&dest, use_china_mirror, |done, total| {
                        let _ = tx.send((done, total));
                    })
                })
                .await;
            let _ = weak_view.update_in(cx, |this, window, cx| {
                this.preset_model_download = None;
                let s = this.strings();
                this.banner_notice = Some(match result {
                    Ok(report) if report.failed.is_empty() => {
                        BannerNotice::info(preset_model_notice(s, report))
                    }
                    Ok(report) => {
                        let retry = s.t("再次点击内置模型可补下载。", "Click Built-in Models again to retry.");
                        BannerNotice::error(format!(
                            "{} · {retry}",
                            preset_model_notice(s, report)
                        ))
                    }
                    Err(error) => BannerNotice::error(format!(
                        "{} {error}",
                        s.t("内置模型下载失败。", "Could not download the built-in models.")
                    )),
                });
                this.silent_rescan_models(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn download_preset_sounds(&mut self, cx: &mut Context<Self>) {
        if self.preset_download.is_some() {
            return;
        }
        let dest = PathBuf::from(&self.config.soundpad_dir);
        if dest.as_os_str().is_empty() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.preset_download = Some(rx);
        self.preset_progress = (0, 0);
        let s = self.strings();
        self.banner_notice = Some(BannerNotice::info(s.t(
            "正在下载默认音效…",
            "Downloading default sound effects…",
        )));
        cx.notify();
        cx.spawn(async move |weak_view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    download_preset_sounds(&dest, |done, total| { let _ = tx.send((done, total)); })
                })
                .await;
            let _ = weak_view.update(cx, |this, cx| {
                this.preset_download = None;
                let s = this.strings();
                this.banner_notice = Some(match result {
                    Ok(report) if report.failed.is_empty() => BannerNotice::info(preset_download_notice(s, report)),
                    Ok(report) => {
                        let mut names = report.failed.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
                        if report.failed.len() > 3 {
                            names.push('…');
                        }
                        let retry = s.t("再次点击默认音效可补下载。", "Click Default Sounds again to retry.");
                        BannerNotice::error(format!("{} ({names}) · {retry}", preset_download_notice(s, report)))
                    }
                    Err(error) => BannerNotice::error(format!(
                        "{} {error}",
                        s.t("默认音效下载失败。", "Could not download the default sounds.")
                    )),
                });
                this.silent_rescan_sounds(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn open_models_folder(&self) {
        open_folder(&self.config.models_dir);
    }

    pub fn open_soundpad_folder(&self) {
        open_folder(&self.config.soundpad_dir);
    }

    fn pick_folder_blocking(title: String, initial_dir: std::path::PathBuf) -> Option<std::path::PathBuf> {
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title(title);
            if initial_dir.is_dir() {
                dialog = dialog.set_directory(&initial_dir);
            }
            dialog.pick_folder()
        })
        .join()
        .ok()
        .flatten()
    }

    pub fn pick_models_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.folder_picker_open {
            return;
        }
        self.folder_picker_open = true;
        let title = self.strings().t("选择声音模型目录", "Select Voice Models Folder").to_string();
        let initial_dir = std::path::PathBuf::from(&self.config.models_dir);
        cx.spawn_in(window, async move |weak_view, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move { Self::pick_folder_blocking(title, initial_dir) })
                .await;
            let _ = weak_view.update_in(cx, |this, window, cx| {
                this.folder_picker_open = false;
                if let Some(dir) = picked {
                    this.config.models_dir = dir.to_string_lossy().to_string();
                    this.config.save();
                    this.rescan_models(window, cx);
                }
            });
        })
        .detach();
    }

    fn pick_folder_async(
        &mut self,
        title: String,
        initial_dir: std::path::PathBuf,
        on_picked: impl FnOnce(&mut Self, std::path::PathBuf, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.folder_picker_open {
            return;
        }
        self.folder_picker_open = true;
        cx.spawn(async move |weak_view, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move { Self::pick_folder_blocking(title, initial_dir) })
                .await;
            let _ = weak_view.update(cx, |this, cx| {
                this.folder_picker_open = false;
                if let Some(dir) = picked {
                    on_picked(this, dir, cx);
                }
            });
        })
        .detach();
    }

    pub fn pick_soundpad_folder(&mut self, cx: &mut Context<Self>) {
        let title = self.strings().t("选择音效文件目录", "Select Soundpad Folder").to_string();
        let initial = std::path::PathBuf::from(&self.config.soundpad_dir);
        self.pick_folder_async(
            title,
            initial,
            |this, dir, cx| {
                this.config.soundpad_dir = dir.to_string_lossy().to_string();
                this.config.save();
                this.rescan_sounds(cx);
            },
            cx,
        );
    }

    fn collect_runtime_probe_roots(&self) -> Vec<std::path::PathBuf> {
        let mut roots = vec![self.runtime_root.clone()];
        if let Some(parent) = Path::new(&self.config.models_dir).parent() {
            roots.push(parent.to_path_buf());
        }
        if let Some(parent) = Path::new(&self.config.soundpad_dir).parent() {
            roots.push(parent.to_path_buf());
        }
        roots
    }

    pub fn rescan_runtime(&mut self, cx: &mut Context<Self>) {
        self.probe_runtime(None, cx);
    }

    pub(super) fn can_pick_runtime_python(&self) -> bool {
        !self.folder_picker_open && !self.runtime_setup.phase.is_busy()
            && !self.enabled && !self.telemetry.running
            && self.pending_audio_start.is_none() && self.pending_soundpad_cleanup.is_none()
            && !self.mic_route_active && self.pending_hide_vbcable_stop_id.is_none()
    }

    pub fn pick_runtime_python(&mut self, cx: &mut Context<Self>) {
        if !self.can_pick_runtime_python() {
            return;
        }
        let title = self.strings().t("选择已有的 python.exe", "Select an existing python.exe");
        self.folder_picker_open = true;
        cx.spawn(async move |view, cx| {
            let file = rfd::AsyncFileDialog::new()
                .set_title(title)
                .add_filter("Python", &["exe"])
                .pick_file().await;
            let _ = view.update(cx, |this, cx| {
                this.folder_picker_open = false;
                if let Some(file) = file {
                    this.probe_runtime(Some(file.path().to_path_buf()), cx);
                }
            });
        }).detach();
    }

    fn probe_runtime(&mut self, python: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.runtime_setup.phase.is_busy()
            || (python.is_some() && !self.can_pick_runtime_python())
            || (python.is_none() && self.runtime_ready)
        {
            return;
        }
        // Keep the last verified interpreter until the selected replacement
        // passes verification. Don't launch a stream midway through a swap.
        self.runtime_ready = false;
        self.audio_env = inspect_audio_environment();
        self.runtime_free_gib = available_gib(&self.runtime_root);
        self.runtime_manager.start_discovery(
            self.gpu_plan.recommended,
            self.runtime_root.clone(),
            EngineBridge::resolve_server_script(),
            self.collect_runtime_probe_roots(),
            self.config.download_mirror.use_china_mirrors(),
            python,
        );
        self.runtime_setup = self.runtime_manager.snapshot();
        cx.notify();
    }

    pub fn set_download_mirror(&mut self, mirror: DownloadMirror, cx: &mut Context<Self>) {
        if self.config.download_mirror == mirror {
            return;
        }
        self.config.download_mirror = mirror;
        self.config.save();
        self.engine.set_hf_endpoint(mirror.hf_endpoint());
        cx.notify();
    }

    pub(super) fn reuse_candidate(&mut self, python: PathBuf, cx: &mut Context<Self>) {
        if self.runtime_setup.phase.is_probing() {
            self.runtime_manager.reuse_during_scan(&python);
            cx.notify();
        } else if self.runtime_setup.phase == SetupPhase::NeedsInstall {
            // A skipped scan may have been idle for hours: recheck before reusing.
            self.probe_runtime(Some(python), cx);
        }
    }

    pub fn skip_runtime_scan(&mut self, cx: &mut Context<Self>) {
        self.runtime_manager.skip_scan();
        cx.notify();
    }

    pub fn start_runtime_install(&mut self, cx: &mut Context<Self>) {
        if self.runtime_ready || self.runtime_setup.phase.is_busy() {
            return;
        }
        self.runtime_free_gib = available_gib(&self.runtime_root);
        self.runtime_manager.start_install(
            self.gpu_plan.recommended,
            self.gpu_plan.rocm_gfx,
            self.runtime_root.clone(),
            EngineBridge::resolve_server_script(),
            self.config.download_mirror.use_china_mirrors(),
        );
        self.runtime_setup = self.runtime_manager.snapshot();
        cx.notify();
    }

    pub fn pick_runtime_folder(&mut self, cx: &mut Context<Self>) {
        if self.runtime_setup.phase.is_busy() {
            return;
        }
        let title = self
            .strings()
            .t("选择运行环境安装目录", "Select Runtime Storage Folder")
            .to_string();
        let initial = self.runtime_root.clone();
        self.pick_folder_async(
            title,
            initial,
            |this, dir, cx| {
                this.runtime_root = normalize_runtime_root(dir);
                this.runtime_free_gib = available_gib(&this.runtime_root);
                cx.notify();
            },
            cx,
        );
    }

    pub fn trigger_vbcable_install(&mut self, cx: &mut Context<Self>) {
        if self.vbcable_installing {
            return;
        }
        self.vbcable_installing = true;
        self.vbcable_install_notice = None;
        cx.notify();
        cx.spawn(async move |weak_view, cx| {
            let result = cx
                .background_executor()
                .spawn(async { launch_vbcable_installer() })
                .await;
            let _ = weak_view.update(cx, |this, cx| {
                this.vbcable_installing = false;
                this.audio_env = inspect_audio_environment();
                let s = this.strings();
                let notice = match result {
                    Ok(()) if this.audio_env.has_vbcable() => (
                        s.t(
                            "已检测到 VB-CABLE。若驱动安装程序提示重启，请先重启 Windows。",
                            "VB-CABLE detected. Restart Windows if the driver installer requested it.",
                        )
                        .into(),
                        false,
                    ),
                    Ok(()) => (
                        s.t(
                            "请按驱动安装程序提示重启 Windows，重新打开 Easy-RVC 会自动检测。",
                            "Follow the driver installer's restart prompt. Easy-RVC checks again on launch.",
                        )
                        .into(),
                        false,
                    ),
                    Err(error) => (
                        format!(
                            "{} {error}",
                            s.t("VB-CABLE 安装未完成。", "VB-CABLE setup did not finish.")
                        ),
                        true,
                    ),
                };
                this.vbcable_install_notice = Some(notice.clone());
                this.banner_notice = Some(if notice.1 {
                    BannerNotice::error(notice.0)
                } else {
                    BannerNotice::info(notice.0)
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub fn trigger_vbcable_organize(&mut self, cx: &mut Context<Self>) {
        match launch_vbcable_organizer() {
            Ok(msg) => {
                self.audio_env = inspect_audio_environment();
                self.banner_notice = Some(BannerNotice::info(msg));
            }
            Err(err) => self.banner_notice = Some(BannerNotice::error(err)),
        }
        cx.notify();
    }

    pub fn cancel_runtime_install(&mut self, cx: &mut Context<Self>) {
        self.runtime_manager.cancel();
        cx.notify();
    }

    pub fn recheck_vbcable(&mut self, cx: &mut Context<Self>) {
        self.audio_env = inspect_audio_environment();
        if self.audio_env.has_vbcable() {
            self.vbcable_install_notice = None;
        }
        cx.notify();
    }

    pub fn begin_hotkey_capture(
        &mut self,
        target: HotkeyCaptureTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hotkey_capture = Some(target);
        self.hotkey_capture_focus.focus(window, cx);
        cx.notify();
    }

    pub fn cancel_hotkey_capture(&mut self, cx: &mut Context<Self>) {
        if self.hotkey_capture.take().is_some() {
            cx.notify();
        }
    }

    pub fn handle_hotkey_capture_keystroke(
        &mut self,
        ks: &Keystroke,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.hotkey_capture else {
            return;
        };
        let key_low = ks.key.trim().to_ascii_lowercase();
        if key_low == "escape" {
            self.hotkey_capture = None;
            cx.notify();
            return;
        }
        if matches!(key_low.as_str(), "control" | "alt" | "shift" | "platform" | "meta") {
            return;
        }
        let s = self.strings();
        let Some(spec) = format_captured_keystroke(ks) else {
            self.banner_notice = Some(BannerNotice::error(s.t(
                "请使用组合键（如 Ctrl+Alt+M、Ctrl+Shift+V）或 F1–F12 功能键，避免影响日常打字。",
                "Use a modifier combo (e.g. Ctrl+Alt+M, Ctrl+Shift+V) or F1–F12 so normal typing isn't intercepted.",
            )));
            cx.notify();
            return;
        };
        let other = match target {
            HotkeyCaptureTarget::ToggleVoice => &self.config.hotkeys.stop_sfx,
            HotkeyCaptureTarget::StopSfx => &self.config.hotkeys.toggle_voice,
        };
        if !other.is_empty() && other.eq_ignore_ascii_case(&spec) {
            self.banner_notice = Some(BannerNotice::error(s.t(
                "该快捷键已分配给另一项功能，请换一个组合键。",
                "That shortcut is already assigned to the other action. Pick a different key.",
            )));
            cx.notify();
            return;
        }
        let conflicts_soundpad_slot = (0..9).any(|slot| {
            self.config
                .hotkeys
                .soundpad_slot_label(slot)
                .is_some_and(|label| label.eq_ignore_ascii_case(&spec))
        });
        if conflicts_soundpad_slot {
            self.banner_notice = Some(BannerNotice::error(s.t(
                "该快捷键与音效板 1–9 快捷播放前缀冲突，请换一个组合键或先更改下方音效板前缀。",
                "That shortcut conflicts with the Soundpad 1–9 modifier. Pick another combo or change the Soundpad modifier below.",
            )));
            cx.notify();
            return;
        }
        match target {
            HotkeyCaptureTarget::ToggleVoice => self.config.hotkeys.toggle_voice = spec.clone(),
            HotkeyCaptureTarget::StopSfx => self.config.hotkeys.stop_sfx = spec.clone(),
        }
        self.hotkey_capture = None;
        self.config.save();
        self.hotkeys.rebind(&self.config.hotkeys);
        let ok = match target {
            HotkeyCaptureTarget::ToggleVoice => self.hotkeys.voice_available,
            HotkeyCaptureTarget::StopSfx => self.hotkeys.stop_available,
        };
        self.banner_notice = Some(if ok {
            BannerNotice::info(if s.is_zh() {
                format!("已将快捷键设为 {spec}")
            } else if s.is_ja() {
                format!("ショートカットを {spec} に設定しました")
            } else {
                format!("Shortcut set to {spec}")
            })
        } else {
            BannerNotice::error(if s.is_zh() {
                format!("快捷键 {spec} 已被其他程序占用，请换一个组合键。")
            } else if s.is_ja() {
                format!("ショートカット {spec} は他のアプリで使用中です。別のキーをお試しください。")
            } else {
                format!("Shortcut {spec} is already in use by another app. Try another combo.")
            })
        });
        cx.notify();
    }

    pub fn clear_hotkey(&mut self, target: HotkeyCaptureTarget, cx: &mut Context<Self>) {
        self.hotkey_capture = None;
        match target {
            HotkeyCaptureTarget::ToggleVoice => self.config.hotkeys.toggle_voice.clear(),
            HotkeyCaptureTarget::StopSfx => self.config.hotkeys.stop_sfx.clear(),
        }
        self.config.save();
        self.hotkeys.rebind(&self.config.hotkeys);
        cx.notify();
    }

    pub fn set_soundpad_hotkey_modifier(&mut self, modifier: String, cx: &mut Context<Self>) {
        self.hotkey_capture = None;
        if self.config.hotkeys.soundpad_modifier == modifier {
            return;
        }
        self.config.hotkeys.soundpad_modifier = modifier;
        self.config.save();
        self.hotkeys.rebind(&self.config.hotkeys);
        cx.notify();
    }

    pub fn reset_hotkeys(&mut self, cx: &mut Context<Self>) {
        let s = self.strings();
        self.hotkey_capture = None;
        self.config.hotkeys = HotkeyConfig::default();
        self.config.save();
        self.hotkeys.rebind(&self.config.hotkeys);
        self.banner_notice = Some(BannerNotice::info(
            s.t("已恢复默认快捷键。", "Restored default shortcuts."),
        ));
        cx.notify();
    }

    pub fn open_tab(&mut self, tab: ActiveTab, window: &mut Window, cx: &mut Context<Self>) {
        self.hotkey_capture = None;
        let switched = self.active_tab != tab;
        if switched {
            if self.mic_tester.is_active() {
                self.mic_tester.stop();
                self.mic_test_snap = self.mic_tester.snapshot();
            }
            self.active_tab = tab;
            self.banner_notice = None;
        }
        match tab {
            ActiveTab::Home => self.silent_rescan_models(window, cx),
            ActiveTab::Soundpad => self.silent_rescan_sounds(cx),
            ActiveTab::Settings => {
                self.audio_env = inspect_audio_environment();
            }
        }
        if switched || tab == ActiveTab::Settings {
            cx.notify();
        }
    }

    pub fn open_settings_section(&mut self, section: SettingsSection, cx: &mut Context<Self>) {
        self.hotkey_capture = None;
        if self.active_tab != ActiveTab::Settings && self.mic_tester.is_active() {
            self.mic_tester.stop();
            self.mic_test_snap = self.mic_tester.snapshot();
        }
        self.active_tab = ActiveTab::Settings;
        self.active_settings_section = section;
        self.audio_env = inspect_audio_environment();
        self.banner_notice = None;
        cx.notify();
    }

    pub fn select_settings_section(&mut self, section: SettingsSection, cx: &mut Context<Self>) {
        if self.active_settings_section != section {
            self.hotkey_capture = None;
            if self.active_settings_section == SettingsSection::Microphone
                && self.mic_tester.is_active()
            {
                self.mic_tester.stop();
                self.mic_test_snap = self.mic_tester.snapshot();
            }
            self.active_settings_section = section;
            if self.banner_notice.as_ref().is_some_and(|n| !n.is_error) {
                self.banner_notice = None;
            }
            if section == SettingsSection::Microphone {
                self.audio_env = inspect_audio_environment();
            }
            cx.notify();
        }
    }
}

fn preset_download_notice(s: crate::i18n::Strings, report: PresetDownloadReport) -> String {
    if s.is_zh() {
        format!(
            "默认音效：新下载 {} 个，已存在 {} 个，失败 {} 个",
            report.downloaded, report.skipped, report.failed.len()
        )
    } else if s.is_ja() {
        format!(
            "既定効果音：新規 {} 件、既存 {} 件、失敗 {} 件",
            report.downloaded, report.skipped, report.failed.len()
        )
    } else {
        format!(
            "Default sounds: {} downloaded, {} already present, {} failed",
            report.downloaded, report.skipped, report.failed.len()
        )
    }
}

fn preset_model_notice(
    s: crate::i18n::Strings,
    report: crate::preset_models::PresetModelReport,
) -> String {
    if s.is_zh() {
        format!(
            "内置模型：新下载 {} 个，已存在 {} 个，失败 {} 个",
            report.downloaded, report.skipped, report.failed.len()
        )
    } else if s.is_ja() {
        format!(
            "内蔵モデル：新規 {} 件、既存 {} 件、失敗 {} 件",
            report.downloaded, report.skipped, report.failed.len()
        )
    } else {
        format!(
            "Built-in models: {} downloaded, {} already present, {} failed",
            report.downloaded, report.skipped, report.failed.len()
        )
    }
}
