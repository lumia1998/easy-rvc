use crate::app_audio::{self, AudioApp};
use crate::config::SoundpadOutput;
use crate::engine_bridge::StartEngineParams;
use crate::ui::app_view::EasyRvcApp;
use crate::ui::state::{
    BannerAction, BannerNotice, PendingAudioStart, SettingsSection, SoundpadPlayback,
    SoundpadSource, model_load_label,
};
use crate::win_audio::{inspect_audio_environment, set_vbcable_render_visible};
use gpui_kit::Context;
use std::time::{Duration, Instant};

impl EasyRvcApp {
    pub(super) fn retry_voice_start(&mut self, cx: &mut Context<Self>) {
        self.engine.clear_model_failure();
        if self.enabled {
            self.enabled = false;
        }
        self.toggle_master_switch(cx);
    }

    pub fn toggle_master_switch(&mut self, cx: &mut Context<Self>) {
        let s = self.strings();
        if self.enabled {
            self.config.flush_selected_model_sidecar();
            if self.soundpad_app.is_some()
                && self.soundpad_app_output.is_some_and(|o| o.sends_to_mic())
            {
                if !self.start_voice_pipeline(false, cx) {
                    let existing_err = self
                        .banner_notice
                        .as_ref()
                        .filter(|n| n.is_error)
                        .map(|n| n.message.clone());
                    let restore = self.cleanup_audio_and_restore_mic();
                    self.enabled = false;
                    if let Err(restore_error) = restore {
                        let merged = match existing_err {
                            Some(err) if !err.contains(&restore_error) => {
                                format!("{err}。{restore_error}")
                            }
                            _ => restore_error,
                        };
                        self.banner_notice = Some(BannerNotice::error(merged));
                    }
                    cx.notify();
                }
                return;
            }
            let preserved_speakers_app = (self.soundpad_app_output == Some(SoundpadOutput::Speakers))
                .then(|| self.soundpad_app.clone())
                .flatten();
            let restore = self.cleanup_audio_and_restore_mic();
            if let Some(app) = preserved_speakers_app {
                self.soundpad_app = Some(app);
                self.soundpad_app_output = Some(SoundpadOutput::Speakers);
                self.bump_app_audio_generation();
            }
            self.enabled = false;
            self.telemetry = self.engine.snapshot();
            self.tray
                .set_model_status(model_load_label(self.telemetry.model_load, s));
            self.banner_notice = Some(match restore {
                Ok(()) => BannerNotice::info(s.t("已关闭变声。", "Voice changer stopped.")),
                Err(error) => BannerNotice::error(error),
            });
            cx.notify();
        } else {
            self.start_voice_pipeline(true, cx);
        }
    }

    pub fn start_local_voice_preview(&mut self, cx: &mut Context<Self>) {
        if self.enabled {
            self.toggle_master_switch(cx);
            return;
        }
        self.start_audio_pipeline_inner(true, false, None, cx);
    }

    /// Restarts the currently running voice pipeline while preserving driverless local preview mode.
    pub(super) fn restart_active_voice(&mut self, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        if self.preview_only {
            self.start_audio_pipeline_inner(true, false, None, cx);
        } else {
            self.start_voice_pipeline(true, cx);
        }
    }

    pub(super) fn start_voice_pipeline(&mut self, enable_rvc: bool, cx: &mut Context<Self>) -> bool {
        let playback = self
            .pending_audio_start
            .as_ref()
            .and_then(|start| start.soundpad_source.clone())
            .or_else(|| {
                self.soundpad_app
                    .clone()
                    .zip(self.soundpad_app_output)
                    .map(|(app, output)| SoundpadPlayback {
                        source: SoundpadSource::App(app),
                        output,
                    })
            });
        self.start_audio_pipeline(enable_rvc, playback, cx)
    }

    fn start_audio_pipeline(
        &mut self,
        enable_rvc: bool,
        playback: Option<SoundpadPlayback>,
        cx: &mut Context<Self>,
    ) -> bool {
        let use_virtual_output = enable_rvc
            || playback
                .as_ref()
                .is_some_and(|playback| playback.output.sends_to_mic());
        self.start_audio_pipeline_inner(enable_rvc, use_virtual_output, playback, cx)
    }

    pub(super) fn start_audio_pipeline_inner(
        &mut self,
        enable_rvc: bool,
        use_virtual_output: bool,
        playback: Option<SoundpadPlayback>,
        cx: &mut Context<Self>,
    ) -> bool {
        let s = self.strings();
        self.mic_tester.stop();
        self.mic_test_snap = self.mic_tester.snapshot();

        if !self.runtime_ready {
            self.banner_notice = Some(BannerNotice::error_with_action(
                if self.runtime_setup.phase.is_probing() {
                    s.t(
                        "正在扫描本地 CUDA / ROCm 环境，请稍候。",
                        "Scanning local directories and disks for CUDA / ROCm PyTorch. Please wait.",
                    )
                } else if self.runtime_setup.phase.is_installing() {
                    s.t(
                        "正在安装变声推理依赖，请稍候。",
                        "Installing voice inference dependencies. Please wait.",
                    )
                } else {
                    s.t(
                        "未检测到本地 CUDA / ROCm PyTorch 依赖，请前往「设置 → 运行环境」点击安装。",
                        "No local CUDA / ROCm PyTorch found. Open Settings → Runtime to install dependencies.",
                    )
                },
                BannerAction::OpenSettings(SettingsSection::Runtime),
            ));
            cx.notify();
            return false;
        }
        if enable_rvc && self.selected_model().is_none() {
            self.banner_notice = Some(BannerNotice::error_with_action(
                s.t(
                    "当前没有可用的声音模型，请先导入或选择一个模型再开启实时变声。",
                    "No voice model selected. Add and select a model before starting the voice changer.",
                ),
                BannerAction::OpenSettings(SettingsSection::Folders),
            ));
            cx.notify();
            return false;
        }
        let restarting_voice = enable_rvc && self.enabled;
        let preserve_mic_route = use_virtual_output
            && self.mic_route_active
            && self.config.mic_route_backup.is_some()
            && (restarting_voice || playback.as_ref().is_some_and(|pb| {
                matches!(pb.source, SoundpadSource::App(_)) && pb.output == SoundpadOutput::Mic
            }));
        // Restore any previously hijacked Windows default mic BEFORE probing endpoints so
        // auto-selection sees the user's real default physical microphone instead of Easy-RVC.
        if !preserve_mic_route {
            self.mic_route_active = false;
            if let Err(error) = self.config.restore_recording_route() {
                self.banner_notice = Some(BannerNotice::error(error));
                cx.notify();
                return false;
            }
        }
        if !enable_rvc {
            self.mic_follow.reset_session();
        } else if !restarting_voice {
            // Keep the last desktop snapshot if a client takes over before
            // the start probe. A model switch is not a new device session.
            self.mic_follow.remember_desktop(&self.audio_env);
        }
        self.audio_env = inspect_audio_environment();

        let preview_only = enable_rvc && !use_virtual_output;
        let vb_render = self
            .audio_env
            .vbcable_render
            .clone()
            .filter(|_| use_virtual_output);
        let vb_capture = self
            .audio_env
            .vbcable_capture
            .clone()
            .filter(|_| use_virtual_output);
        if use_virtual_output && vb_render.is_none() {
            self.banner_notice = Some(BannerNotice::error_with_action(
                s.t(
                    "请先安装虚拟麦克风驱动（VB-CABLE），才能将声音发送到虚拟麦克风。",
                    "Install VB-CABLE first to route audio to the virtual microphone.",
                ),
                BannerAction::OpenSettings(SettingsSection::Microphone),
            ));
            cx.notify();
            return false;
        };
        if use_virtual_output && vb_capture.is_none() {
            self.banner_notice = Some(BannerNotice::error_with_action(
                s.t(
                    "未检测到虚拟麦克风 (CABLE Output)，请检查 VB-CABLE 驱动状态。",
                    "CABLE Output not found. Check virtual audio driver settings.",
                ),
                BannerAction::OpenSettings(SettingsSection::Microphone),
            ));
            cx.notify();
            return false;
        };

        let chosen_mic = self.effective_input_mic().cloned();

        if enable_rvc && chosen_mic.is_none() {
            self.banner_notice = Some(BannerNotice::error_with_action(
                s.t(
                    "未找到可用的物理麦克风，请检查设备连接。",
                    "No physical microphone found.",
                ),
                BannerAction::OpenSettings(SettingsSection::Microphone),
            ));
            cx.notify();
            return false;
        }
        if use_virtual_output {
            self.pending_hide_vbcable_stop_id = None;
        }
        let mut enabled_vbcable_here = false;
        if vb_render.as_ref().is_some_and(|cable| {
            !self
                .audio_env
                .render_devices
                .iter()
                .any(|endpoint| endpoint.id == cable.id)
        }) {
            if let Err(error) = set_vbcable_render_visible(true) {
                self.banner_notice = Some(BannerNotice::error(error));
                cx.notify();
                return false;
            }
            enabled_vbcable_here = true;
        }
        let monitor_endpoint = self.audio_env.default_physical_speaker().cloned();
        let monitor_dev = monitor_endpoint.as_ref().map(|d| d.name.clone());
        let monitor_dev_id = monitor_endpoint.as_ref().map(|d| d.id.clone());
        if preview_only && monitor_dev.is_none() {
            self.banner_notice = Some(BannerNotice::error(s.t(
                "未找到可用的本机耳机或扬声器，无法进行本机试听。",
                "No headphones or speakers detected for local voice preview.",
            )));
            cx.notify();
            return false;
        }

        let (model_path, index_path) = if enable_rvc {
            if let Some(m) = self.selected_model() {
                (
                    m.pth_path.to_string_lossy().to_string(),
                    m.index_path
                        .as_ref()
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_default(),
                )
            } else {
                (String::new(), String::new())
            }
        } else {
            (String::new(), String::new())
        };

        let wait_for_model = !model_path.is_empty();
        let params = StartEngineParams {
            model_path,
            index_path,
            input_device: chosen_mic.as_ref().filter(|_| enable_rvc).map(|mic| mic.name.clone()),
            input_device_id: chosen_mic.as_ref().filter(|_| enable_rvc).map(|mic| mic.id.clone()),
            output_device: vb_render.as_ref().map(|device| device.name.clone()),
            output_device_id: vb_render.as_ref().map(|device| device.id.clone()),
            virtual_output: use_virtual_output,
            monitor_device: monitor_dev,
            monitor_device_id: monitor_dev_id,
            pitch: self.current_pitch(),
            f0_method: self.config.f0_method.as_str().to_string(),
            index_rate: self.current_index_rate(),
            latency_mode: self.config.latency_mode.as_str().to_string(),
            threshold_db: self.config.threshold_db,
            vad_enabled: self.config.vad_enabled,
            monitor_enabled: preview_only || self.config.monitor_enabled,
            voice_enabled: enable_rvc,
            sfx_volume: self.config.sfx_volume,
            sfx_monitor: self.config.sfx_monitor,
            hf_endpoint: self.config.download_mirror.hf_endpoint().to_string(),
        };

        let started = self.engine.start_stream(params);
        self.telemetry = self.engine.snapshot();
        self.tray
            .set_model_status(model_load_label(self.telemetry.model_load, s));
        let Ok(request_id) = started else {
            self.pending_audio_start = None;
            self.enabled = false;
            let mut msg = started.err().unwrap_or_default();
            if enabled_vbcable_here {
                if let Err(hide_err) = set_vbcable_render_visible(false) {
                    if !msg.is_empty() {
                        msg.push('。');
                    }
                    msg.push_str(&hide_err);
                }
            }
            if !msg.is_empty() {
                self.banner_notice = Some(if !self.runtime_ready {
                    BannerNotice::error_with_action(
                        msg,
                        BannerAction::OpenSettings(SettingsSection::Runtime),
                    )
                } else {
                    BannerNotice::error(msg)
                });
            }
            cx.notify();
            return false;
        };

        self.pending_soundpad_cleanup = None;
        if use_virtual_output {
            self.pending_hide_vbcable_stop_id = None;
        }
        self.banner_notice = self
            .telemetry
            .model_error
            .clone()
            .map(BannerNotice::error);
        self.pending_audio_start = Some(PendingAudioStart {
            request_id,
            cable_capture_id: vb_capture.map(|device| device.id),
            wait_for_model,
            soundpad_source: playback,
        });
        self.standalone_soundpad_mic = use_virtual_output;
        if let Some(mic) = chosen_mic.filter(|_| enable_rvc) {
            self.mic_follow.started(&mic, &self.audio_env, self.config.preferred_input_device.is_none());
            self.persist_desktop_mic();
        }
        self.enabled = enable_rvc;
        self.preview_only = preview_only;
        self.bump_app_audio_generation();
        cx.notify();
        true
    }

    pub fn play_soundpad_clip(&mut self, path: &str, cx: &mut Context<Self>) {
        self.play_soundpad_clip_to(path, self.soundpad_output, cx);
    }

    pub fn play_soundpad_clip_to(
        &mut self,
        path: &str,
        output: SoundpadOutput,
        cx: &mut Context<Self>,
    ) {
        // Native Windows local preview: plays directly to physical speakers without needing the Python/GPU runtime!
        if output == SoundpadOutput::Speakers {
            // Stop any active app-audio or standalone virtual-mic route so call apps don't keep receiving previous audio.
            self.stop_soundpad(cx);
            let speaker_id = self
                .audio_env
                .default_physical_speaker()
                .map(|d| d.id.clone());
            let clip_gain = self.config.clip_volume_for(path);
            self.local_sfx.set_volume(self.config.sfx_volume * clip_gain);
            self.local_sfx.play(path.to_owned(), speaker_id);
            self.local_sfx_snap = self.local_sfx.snapshot();
            cx.notify();
            return;
        }
        self.local_sfx.stop();
        self.local_sfx_snap = self.local_sfx.snapshot();
        if !self.runtime_ready {
            let s = self.strings();
            self.banner_notice = Some(BannerNotice::error_with_action(
                s.t(
                    "发送到麦克风需要先安装显卡推理依赖；若只想自己试听，请切回「仅扬声器」。",
                    "Sending clips to the virtual microphone requires GPU runtime setup. Switch to Speakers Only for local preview.",
                ),
                BannerAction::OpenSettings(SettingsSection::Runtime),
            ));
            cx.notify();
            return;
        }
        let source = SoundpadSource::File(path.to_owned());
        self.play_soundpad_source(SoundpadPlayback { source, output }, cx);
    }

    pub fn refresh_soundpad_apps(&mut self, cx: &mut Context<Self>) {
        if self.soundpad_app.is_none() {
            if let Err(error) = self.config.restore_app_output() {
                self.banner_notice = Some(BannerNotice::error(error));
            }
        }
        match app_audio::audio_apps(self.engine.snapshot().audio_process_id()) {
            Ok(apps) => self.soundpad_apps = Some(apps),
            Err(error) => self.banner_notice = Some(BannerNotice::error(error)),
        }
        cx.notify();
    }

    pub fn play_soundpad_app(&mut self, app: AudioApp, cx: &mut Context<Self>) {
        // Respect the user's explicit output mode: never silently rewrite Speakers-only into
        // mic-broadcasting mode when clicking an application.
        if self.soundpad_output == SoundpadOutput::Speakers {
            let s = self.strings();
            self.banner_notice = Some(BannerNotice::error(s.t(
                "当前为「仅扬声器」模式，应用本身已有本机声音；如需把该应用声音发给队友，请先将上方播放去向切换为「扬声器和麦克风」或「仅麦克风」。",
                "Currently in Speakers Only mode. To route this app's audio to teammates, switch Play to above to Speakers & Mic or Mic Only first.",
            )));
            cx.notify();
            return;
        }
        self.play_soundpad_app_to(app, self.soundpad_output, cx);
    }

    pub fn play_soundpad_app_to(
        &mut self,
        app: AudioApp,
        output: SoundpadOutput,
        cx: &mut Context<Self>,
    ) {
        self.local_sfx.stop();
        self.local_sfx_snap = self.local_sfx.snapshot();
        self.soundpad_apps = None;
        self.play_soundpad_source(
            SoundpadPlayback {
                source: SoundpadSource::App(app),
                output,
            },
            cx,
        );
    }

    pub fn set_soundpad_output(&mut self, output: SoundpadOutput, cx: &mut Context<Self>) {
        if self.soundpad_output != output {
            self.stop_soundpad(cx);
            self.soundpad_output = output;
            self.config.soundpad_output = output;
            self.config.save();
            cx.notify();
        }
    }

    fn play_soundpad_source(&mut self, playback: SoundpadPlayback, cx: &mut Context<Self>) {
        if matches!(&playback.source, SoundpadSource::App(_))
            && playback.output == SoundpadOutput::Speakers
        {
            self.stop_soundpad(cx);
            if self.send_soundpad_source(playback) {
                self.pending_soundpad_cleanup = None;
            }
            cx.notify();
            return;
        }

        let needs_mic = playback.output.sends_to_mic();
        let running = self.engine.snapshot().running;
        if !self.enabled
            && ((!running && self.pending_audio_start.is_none())
                || self.standalone_soundpad_mic != needs_mic)
        {
            self.stop_soundpad(cx);
            let _ = self.start_audio_pipeline(false, Some(playback), cx);
            return;
        }
        if let Some(start) = &mut self.pending_audio_start {
            self.pending_soundpad_cleanup = None;
            start.soundpad_source = Some(playback);
            cx.notify();
            return;
        }
        if !running {
            return;
        }
        if needs_mic && !self.enabled && !self.mic_route_active {
            let route_result = match self.audio_env.vbcable_capture.as_ref().map(|c| c.id.clone()) {
                Some(cable) => self.route_microphone(cable),
                None => Err(self
                    .strings()
                    .t(
                        "未检测到虚拟麦克风 (CABLE Output)，请检查系统声音设置。",
                        "CABLE Output not found. Check Windows Sound settings.",
                    )
                    .into()),
            };
            if let Err(error) = route_result {
                let merged = match self.cleanup_audio_and_restore_mic() {
                    Ok(()) => error,
                    Err(restore_error) if !error.contains(&restore_error) => {
                        format!("{error}。{restore_error}")
                    }
                    Err(_) => error,
                };
                self.banner_notice = Some(BannerNotice::error(merged));
                cx.notify();
                return;
            }
        }
        if self.send_soundpad_source(playback) {
            self.pending_soundpad_cleanup = None;
        } else if !self.enabled {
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
        cx.notify();
    }

    pub(super) fn send_soundpad_source(&mut self, playback: SoundpadPlayback) -> bool {
        let keep_existing_mic_route = match (&playback.source, playback.output) {
            (SoundpadSource::App(app), SoundpadOutput::Mic) => self
                .audio_env
                .vbcable_render
                .as_ref()
                .is_some_and(|cable| {
                    self.config
                        .has_app_output_backup_for_process(app.pid, &cable.id)
                }),
            _ => false,
        };
        let was_active = self.soundpad_app.take().is_some();
        self.soundpad_app_output = None;
        if was_active {
            self.bump_app_audio_generation();
        }
        if !keep_existing_mic_route {
            if let Err(error) = self.config.restore_app_output() {
                if was_active && self.config.has_app_output_backup() {
                    self.banner_notice = Some(BannerNotice::error(error));
                    return false;
                }
            }
        }
        let output = playback.output;
        let result = match playback.source {
            SoundpadSource::File(path) => {
                let clip_gain = self.config.clip_volume_for(&path);
                self.engine.play_sfx(
                    &path,
                    !output.sends_to_mic(),
                    output.plays_locally(),
                    clip_gain,
                )
            }
            SoundpadSource::App(app) => self.connect_soundpad_app(app, output),
        };
        if let Err(error) = result {
            let error = match self.config.restore_app_output() {
                Ok(()) => error,
                Err(restore_error) => format!("{error}。{restore_error}"),
            };
            self.banner_notice = Some(BannerNotice::error(error));
            return false;
        }
        true
    }

    pub(super) fn check_direct_app_output(&mut self, cx: &mut Context<Self>) {
        if self.direct_app_check_in_flight || Instant::now() < self.next_app_output_check {
            return;
        }
        let Some((app, mode)) = self.soundpad_app.as_ref().zip(self.soundpad_app_output) else {
            if self.config.has_app_output_backup() {
                self.next_app_output_check = Instant::now() + Duration::from_secs(5);
                let _ = self.config.restore_app_output();
            }
            return;
        };
        if mode == SoundpadOutput::SpeakersAndMic {
            return;
        }
        self.next_app_output_check = Instant::now() + Duration::from_secs(1);
        self.direct_app_check_in_flight = true;
        let generation = self.app_audio_generation;
        let pid = app.pid;
        let engine_pid = self.engine.snapshot().audio_process_id();
        let cable_id = (mode == SoundpadOutput::Mic)
            .then(|| self.audio_env.vbcable_render.as_ref().map(|c| c.id.clone()))
            .flatten();

        cx.spawn(async move |weak_view, cx| {
            let (alive, still_audible) = cx
                .background_executor()
                .spawn(async move {
                    let alive = app_audio::is_process_alive(pid);
                    if !alive {
                        return (false, false);
                    }
                    let still_audible = if let Some(cable_id) = cable_id {
                        app_audio::audio_apps(engine_pid)
                            .ok()
                            .and_then(|apps| apps.into_iter().find(|a| a.pid == pid))
                            .is_some_and(|a| a.audible_output_ids.iter().any(|id| id != &cable_id))
                    } else {
                        false
                    };
                    (true, still_audible)
                })
                .await;

            let _ = weak_view.update(cx, |this, cx| {
                this.direct_app_check_in_flight = false;
                let still_same = this.app_audio_generation == generation
                    && this.soundpad_app.as_ref().map(|a| a.pid) == Some(pid)
                    && this.soundpad_app_output == Some(mode);
                if !still_same {
                    return;
                }
                if !alive {
                    this.stop_soundpad(cx);
                } else if still_audible {
                    this.stop_soundpad(cx);
                    let s = this.strings();
                    this.banner_notice = Some(BannerNotice::error(s.t(
                        "应用仍在扬声器上播放。请在应用内重新选择输出设备后再试。",
                        "The app kept playing on its speakers. Re-select its output device in the app and try again.",
                    )));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn connect_soundpad_app(&mut self, app: AudioApp, output: SoundpadOutput) -> Result<(), String> {
        if output == SoundpadOutput::Mic {
            self.engine.stop_sfx();
            let cable_id = self
                .audio_env
                .vbcable_render
                .as_ref()
                .ok_or("找不到虚拟声卡的播放设备。")?
                .id
                .clone();
            let has_backup = self
                .config
                .has_app_output_backup_for_process(app.pid, &cable_id);
            let routed_to_cable = match app_audio::is_routed_to(app.pid, &cable_id) {
                Ok(routed) => routed,
                Err(_) => app_audio::audio_apps(self.engine.snapshot().audio_process_id())?
                    .into_iter()
                    .find(|current| current.pid == app.pid)
                    .is_some_and(|current| {
                        !current.output_ids.is_empty()
                            && current.output_ids.iter().all(|id| id == &cable_id)
                    }),
            };
            if routed_to_cable {
                // Even if Windows per-role policy already points to VB-CABLE, an app can
                // override output internally and still emit audible sound to speakers.
                let audible_on_other =
                    app_audio::audio_apps(self.engine.snapshot().audio_process_id())
                        .ok()
                        .and_then(|apps| apps.into_iter().find(|current| current.pid == app.pid))
                        .is_some_and(|current| {
                            current.audible_output_ids.iter().any(|id| id != &cable_id)
                        });
                if audible_on_other {
                    return Err(
                        "应用仍在扬声器上播放。请在应用内重新选择输出设备后再试。".into(),
                    );
                }
                if !has_backup {
                    self.config.redirect_app_output(app.pid, &cable_id)?;
                }
            } else if has_backup {
                self.config.reapply_app_output()?;
            } else {
                self.config.redirect_app_output(app.pid, &cable_id)?;
            }
        } else {
            // An application already assigned to our cable needs a physical output
            // before its original audio can be heard, or before we capture a copy.
            let mut rescued_cable_id: Option<String> = None;
            if let Some(cable) = self.audio_env.vbcable_render.as_ref() {
                let on_cable = match app_audio::is_routed_to(app.pid, &cable.id) {
                    Ok(true) => true,
                    _ => {
                        if app.output_ids.contains(&cable.id) {
                            app_audio::audio_apps(self.engine.snapshot().audio_process_id())?
                                .into_iter()
                                .find(|current| current.pid == app.pid)
                                .is_some_and(|current| current.output_ids.contains(&cable.id))
                        } else {
                            false
                        }
                    }
                };
                if on_cable {
                    rescued_cable_id = Some(cable.id.clone());
                }
            }
            if let Some(cable_id) = rescued_cable_id {
                let speaker = self
                    .audio_env
                    .default_physical_speaker()
                    .ok_or("找不到本机扬声器。")?;
                self.config.switch_app_output_without_backup(
                    app.pid,
                    &speaker.id,
                    Some(&cable_id),
                )?;
            }
            if output == SoundpadOutput::SpeakersAndMic {
                self.engine.play_app_audio(&app)?;
            }
        }
        self.soundpad_app = Some(app);
        self.soundpad_app_output = Some(output);
        self.bump_app_audio_generation();
        self.next_app_output_check = Instant::now() + Duration::from_secs(2);
        Ok(())
    }

    pub fn stop_soundpad(&mut self, cx: &mut Context<Self>) {
        self.local_sfx.stop();
        self.local_sfx_snap = self.local_sfx.snapshot();
        let had_pending_cleanup = self.pending_soundpad_cleanup.take().is_some();
        let had_app = self.soundpad_app.take().is_some();
        self.soundpad_app_output = None;
        if had_app {
            self.bump_app_audio_generation();
        }
        if self.enabled {
            if let Some(start) = &mut self.pending_audio_start {
                start.soundpad_source = None;
            }
            self.engine.stop_sfx();
            if let Err(error) = self.config.restore_app_output() {
                self.banner_notice = Some(BannerNotice::error(error));
            }
        } else if had_app
            || had_pending_cleanup
            || self.pending_audio_start.is_some()
            || self.engine.snapshot().running
            || self.config.mic_route_backup.is_some()
            || self.config.has_app_output_backup()
        {
            if let Err(error) = self.cleanup_audio_and_restore_mic() {
                self.banner_notice = Some(BannerNotice::error(error));
            }
        }
        cx.notify();
    }

    pub fn cleanup_audio_and_restore_mic(&mut self) -> Result<(), String> {
        self.mic_follow.reset_session();
        self.preview_only = false;
        self.pending_audio_start = None;
        self.pending_soundpad_cleanup = None;
        let had_app = self.soundpad_app.take().is_some();
        self.soundpad_app_output = None;
        if had_app {
            self.bump_app_audio_generation();
        }
        let (stop_req_id, outcome) = self.engine.stop_stream_and_wait(Duration::from_millis(350));
        self.mic_route_active = false;
        let app_restore = self.config.restore_app_output();
        let mic_restore = self.config.restore_recording_route();
        self.finish_hide_vbcable_after_stop(stop_req_id, outcome);
        match (app_restore, mic_restore) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(e), Ok(())) | (Ok(()), Err(e)) => Err(e),
            (Err(e1), Err(e2)) => Err(format!("{e1}。{e2}")),
        }
    }
}
