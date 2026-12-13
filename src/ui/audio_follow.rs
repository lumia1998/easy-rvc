use super::app_view::EasyRvcApp;
use super::state::{BannerAction, BannerNotice, SettingsSection};
use crate::engine_bridge::{EngineTelemetry, ModelLoadState, RebindState};
use crate::win_audio::{
    AudioEndpoint, AudioEnvironment, RoleDefaults, apply_recording_route, capture_recording_route,
    inspect_audio_environment,
};
use gpui_kit::Context;
use std::time::{Duration, Instant};

#[derive(PartialEq, Eq)]
struct Selection {
    input: Option<String>,
    monitor: Option<String>,
    reclaim: RoleDefaults,
    steamvr: bool,
    lost: bool,
}

struct PendingSwitch {
    request: u64,
    kind: &'static str,
    target: Option<AudioEndpoint>,
    since: Instant,
}

#[derive(Default)]
pub(super) struct MicFollow {
    pending: Option<PendingSwitch>,
    restart: bool,
    desktop: Option<String>,
    vr: Option<String>,
    // A streaming client can seize the mic just before SteamVR appears.
    pending_vr: Option<(String, Instant)>,
    pub(super) initial_roles: RoleDefaults,
    steamvr: bool,
    missing_since: Option<Instant>,
    active: Option<String>,
    monitor: Option<String>,
    failed_monitor: Option<(String, u8)>,
    candidate: Option<Selection>,
    next_check: Option<Instant>,
    checking: bool,
    last_retry: Option<Instant>,
}

impl MicFollow {
    pub(super) fn from_desktop(desktop: Option<String>) -> Self {
        Self { desktop, ..Default::default() }
    }

    pub(super) fn reset_session(&mut self) {
        self.active = None;
        self.vr = None;
        self.pending_vr = None;
        self.initial_roles = RoleDefaults::default();
        self.steamvr = false;
        self.missing_since = None;
        self.last_retry = None;
        self.pending = None;
        self.restart = false;
        self.failed_monitor = None;
        self.request_refresh();
    }

    pub(super) fn remember_desktop(&mut self, env: &AudioEnvironment) {
        if self.active.is_none() && !env.steamvr_running {
            if let Some(mic) = env.default_physical_mic().filter(|m| m.is_default && !m.is_vr_mic()) {
                self.desktop = Some(mic.id.clone());
            }
        }
    }

    fn recent_vr(&self) -> Option<&String> {
        self.vr.as_ref().or_else(|| {
            self.pending_vr.as_ref().filter(|(_, seen)| seen.elapsed() < Duration::from_secs(6))
                .map(|(id, _)| id)
        })
    }

    pub(super) fn request_refresh(&mut self) {
        self.candidate = None;
        self.next_check = None;
    }

    pub(super) fn selected<'a>(&self, env: &'a AudioEnvironment, manual: Option<&str>) -> Option<&'a AudioEndpoint> {
        if manual.is_none() && env.steamvr_running {
            // After reclaim, the Windows defaults all say CABLE and the speaker
            // can still belong to the *other* client. Keep the verified input ID.
            if let Some(mic) = env.vr_input(&env.capture_defaults).or_else(|| {
                env.capture_devices.iter().find(|d| {
                    self.recent_vr() == Some(&d.id) && d.is_vr_mic() && !d.is_virtual_cable
                })
            }) {
                return Some(mic);
            }
        }
        env.select_mic(manual, self.desktop.as_deref(), self.active.as_deref())
    }

    pub(super) fn observe_roles(&mut self, env: &AudioEnvironment, roles: &RoleDefaults) {
        let captured = env.vr_input(roles).map(|mic| mic.id.clone());
        if env.steamvr_running {
            self.vr = captured.or_else(|| self.recent_vr().cloned());
            self.pending_vr = None;
        } else {
            if self.steamvr {
                self.pending_vr = None;
            } else if let Some(id) = captured {
                self.pending_vr = Some((id, Instant::now()));
            }
            self.vr = None;
        }
        self.steamvr = env.steamvr_running;
    }

    pub(super) fn started(&mut self, mic: &AudioEndpoint, env: &AudioEnvironment, auto: bool) {
        if self.active.is_none() {
            self.initial_roles = env.capture_defaults.clone();
        }
        self.observe_roles(env, &env.capture_defaults);
        self.missing_since = None;
        if auto && !mic.is_vr_mic() && (!env.steamvr_running || self.desktop.is_none()) {
            self.desktop = Some(mic.id.clone());
        }
        self.active = Some(mic.id.clone());
        self.monitor = env.default_physical_speaker().map(|d| d.id.clone());
        self.failed_monitor = None;
        self.request_refresh();
    }

    fn record_monitor_failure(&mut self, target_id: Option<&str>, refresh: bool) -> bool {
        let Some(id) = target_id else {
            return false;
        };
        if refresh {
            self.failed_monitor = Some((id.to_owned(), 2));
            return true;
        }
        let count = match &self.failed_monitor {
            Some((prev, n)) if prev == id => n.saturating_add(1),
            _ => 1,
        };
        self.failed_monitor = Some((id.to_owned(), count));
        count >= 2
    }

    fn sync_monitor_failure_target(&mut self, target_id: Option<&str>) -> bool {
        if self.failed_monitor.as_ref().is_some_and(|(id, _)| Some(id.as_str()) != target_id) {
            self.failed_monitor = None;
        }
        self.failed_monitor.as_ref().is_some_and(|(id, count)| Some(id.as_str()) == target_id && *count >= 2)
    }

    // Require two matching snapshots. SteamVR and the streaming client change
    // their endpoints independently, often a second apart.
    fn confirm(&mut self, next: Selection, monitor_enabled: bool) -> bool {
        if !next.lost && next.reclaim.iter().all(Option::is_none)
            && next.steamvr == self.steamvr && self.active == next.input
            && (!monitor_enabled || self.monitor == next.monitor)
        {
            self.candidate = None;
            return false;
        }
        if self.candidate.as_ref() == Some(&next) {
            self.candidate = None;
            return true;
        }
        self.candidate = Some(next);
        false
    }
}

impl EasyRvcApp {
    pub(super) fn persist_desktop_mic(&mut self) {
        if let Some(id) = self.mic_follow.desktop.as_ref() {
            if self.config.last_desktop_mic.as_ref() != Some(id) {
                self.config.last_desktop_mic = Some(id.clone());
                self.config.save();
            }
        }
    }

    fn finish_rebind(&mut self, snap: &EngineTelemetry, cx: &mut Context<Self>) -> bool {
        let Some(pending) = self.mic_follow.pending.take() else { return false };
        if pending.request != snap.request_id() || !self.enabled || !snap.connected {
            return false;
        }
        match snap.rebind {
            RebindState::Pending if pending.since.elapsed() < Duration::from_secs(5) => {
                self.mic_follow.pending = Some(pending);
                return true;
            }
            RebindState::Bound => {
                if pending.kind == "input" {
                    if let Some(mic) = pending.target {
                        let monitor = self.mic_follow.monitor.take();
                        let failed_monitor = self.mic_follow.failed_monitor.take();
                        self.mic_follow.started(&mic, &self.audio_env, self.config.preferred_input_device.is_none());
                        self.mic_follow.monitor = monitor;
                        self.mic_follow.failed_monitor = failed_monitor;
                        self.persist_desktop_mic();
                    }
                } else if pending.kind == "monitor" {
                    self.mic_follow.monitor = pending.target.map(|d| d.id);
                    self.mic_follow.failed_monitor = None;
                }
                self.mic_follow.request_refresh();
            }
            status => {
                if matches!(status, RebindState::Pending) {
                    self.engine.cancel_pending_rebind(pending.request);
                }
                // A stale PortAudio device table requires full re-enumeration.
                // Never tear down a working cable because only monitoring failed.
                self.mic_follow.restart = (pending.kind != "monitor" || self.preview_only)
                    && (!snap.running || matches!(status, RebindState::Failed { refresh: true } | RebindState::Pending));
                if self.mic_follow.restart {
                    self.mic_follow.request_refresh();
                } else if pending.kind == "monitor" && !self.preview_only && snap.running {
                    let refresh = matches!(status, RebindState::Failed { refresh: true });
                    let suppressed = self.mic_follow.record_monitor_failure(
                        pending.target.as_ref().map(|d| d.id.as_str()),
                        refresh,
                    );
                    if !suppressed {
                        self.mic_follow.next_check = Some(Instant::now() + Duration::from_secs(5));
                    }
                } else {
                    self.mic_follow.next_check = Some(Instant::now() + Duration::from_secs(3));
                }
            }
        }
        cx.notify();
        false
    }

    pub(super) fn poll_audio_devices(&mut self, snap: &EngineTelemetry, cx: &mut Context<Self>) {
        if self.finish_rebind(snap, cx) {
            return;
        }
        let lost = snap.lost_device.is_some();
        if !lost && (!self.enabled || !snap.running || self.pending_audio_start.is_some()) {
            return;
        }
        let now = Instant::now();
        if self.mic_follow.checking || self.mic_follow.next_check.is_some_and(|next| now < next) {
            return;
        }
        self.mic_follow.checking = true;
        self.mic_follow.next_check = Some(now + Duration::from_millis(if lost { 500 } else { 1000 }));
        let request = snap.request_id();
        cx.spawn(async move |view, cx| {
            let env = cx.background_executor().spawn(async { inspect_audio_environment() }).await;
            let _ = view.update(cx, |this, cx| {
                this.mic_follow.checking = false;
                let live = this.engine.snapshot();
                if live.request_id() != request || live.lost_device.is_some() != lost {
                    return;
                }
                if !lost && (!this.enabled || !live.running) {
                    return;
                }
                this.follow_audio_devices(env, lost, cx);
            });
        }).detach();
    }

    fn follow_audio_devices(&mut self, env: AudioEnvironment, lost: bool, cx: &mut Context<Self>) {
        let mic = self.mic_follow.selected(&env, self.config.preferred_input_device.as_deref());
        let input = mic.map(|m| m.id.clone());
        let monitor = env.default_physical_speaker().map(|d| d.id.clone());
        // Only reclaim a default endpoint taken over by a recognized VR client.
        // Do not replace the pre-session restore record with that temporary device.
        let reclaim = if self.mic_route_active {
            env.vr_roles(&env.capture_defaults)
        } else {
            RoleDefaults::default()
        };
        let monitor_enabled = self.preview_only || self.config.monitor_enabled || self.config.sfx_monitor;
        let monitor_suppressed = !self.preview_only
            && self.mic_follow.sync_monitor_failure_target(monitor.as_deref());
        let snap = self.engine.snapshot();
        let stalled = monitor_enabled && !monitor_suppressed && snap.monitor_stalled;
        let input_changed = self.mic_follow.active != input;
        let monitor_changed = monitor_enabled && !monitor_suppressed && self.mic_follow.monitor != monitor;
        let changed = input_changed || stalled || monitor_changed;
        let can_start = self.enabled && input.is_some()
            && if self.preview_only { monitor.is_some() } else { env.has_vbcable() };
        let missing = self.mic_follow.active.as_ref().is_some_and(|id| {
            !env.capture_devices.iter().any(|d| d.id == *id)
        });
        let grace = if self.enabled && (!can_start || (missing && env.steamvr_running)) {
            self.mic_follow.missing_since.get_or_insert_with(Instant::now).elapsed()
                < Duration::from_secs(3)
        } else {
            self.mic_follow.missing_since = None;
            false
        };
        let selection_monitor = if !monitor_enabled {
            None
        } else if monitor_suppressed {
            self.mic_follow.monitor.clone()
        } else {
            monitor
        };
        let confirmed = self.mic_follow.restart || self.mic_follow.confirm(Selection {
            input,
            monitor: selection_monitor,
            reclaim: reclaim.clone(),
            steamvr: env.steamvr_running,
            lost: lost || stalled,
        }, monitor_enabled);
        if self.audio_env != env {
            self.audio_env = env;
            cx.notify();
        }
        if !confirmed || grace {
            return;
        }

        self.mic_follow.observe_roles(&self.audio_env, &self.audio_env.capture_defaults);
        if let Some(cable) = self.audio_env.vbcable_capture.as_ref()
            .filter(|_| reclaim.iter().any(Option::is_some))
        {
            let result = capture_recording_route(cable.id.clone()).and_then(|mut route| {
                route.restrict_to(&reclaim);
                apply_recording_route(&route)
            });
            if let Err(error) = result {
                self.banner_notice = Some(BannerNotice::error(error));
                cx.notify();
            }
        }
        if !lost && !changed {
            return;
        }

        if can_start {
            // Pace repeat losses instead of immediately disabling voice when
            // SteamVR flaps twice within ten seconds.
            if lost && self.mic_follow.last_retry.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
                return;
            }
            if lost {
                self.mic_follow.last_retry = Some(Instant::now());
            }
            let kind = match snap.lost_device.as_deref() {
                Some("output") => "output",
                Some("input") => "input",
                Some("monitor") => "monitor",
                _ if input_changed => "input",
                _ => "monitor",
            };
            let target = match kind {
                "input" => self.effective_input_mic(),
                "output" => self.audio_env.vbcable_render.as_ref(),
                _ => self.audio_env.default_physical_speaker(),
            }.cloned();
            if kind == "monitor" && !self.preview_only && snap.running && snap.model_load != ModelLoadState::Ready {
                return;
            }
            if !std::mem::take(&mut self.mic_follow.restart) && snap.model_load == ModelLoadState::Ready {
                if let Ok(request) = self.engine.rebind_audio(snap.request_id(), kind, target.as_ref()) {
                    if let Some(start) = self.pending_audio_start.as_mut() {
                        if start.request_id == snap.request_id() {
                            start.request_id = request;
                        }
                    }
                    self.mic_follow.pending = Some(PendingSwitch {
                        request, kind, target, since: Instant::now(),
                    });
                    return;
                }
                if kind == "monitor" && !self.preview_only && snap.running {
                    return;
                }
            }
            let started = if self.preview_only {
                self.start_audio_pipeline_inner(true, false, None, cx)
            } else {
                self.start_voice_pipeline(true, cx)
            };
            if started {
                return;
            }
        }

        self.enabled = false;
        let result = self.cleanup_audio_and_restore_mic();
        self.banner_notice = Some(BannerNotice::error_with_action(
            result.err().unwrap_or_else(|| self.strings().t(
                "音频设备已断开。请检查连接或重新选择麦克风。",
                "Audio device disconnected. Check the connection or select a microphone.",
            ).into()),
            BannerAction::OpenSettings(SettingsSection::Microphone),
        ));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, name: &str, is_default: bool) -> AudioEndpoint {
        AudioEndpoint { id: id.into(), name: name.into(), is_default, is_virtual_cable: false }
    }

    fn devices() -> AudioEnvironment {
        AudioEnvironment {
            capture_devices: vec![
                device("desk", "USB Mic", true),
                device("vd", "麦克风 (Virtual Desktop Audio)", false),
                device("loop", "麦克风阵列 (Pico Streaming Speaker)", false),
                device("pico", "麦克风 (PicoStreamingMicrophone)", false),
            ],
            render_devices: vec![device("speaker", "Virtual Desktop Audio", true)],
            ..Default::default()
        }
    }

    #[test]
    fn communications_takeover_survives_cable_reclaim_and_returns_to_desktop() {
        let mut env = devices();
        let mut follow = MicFollow::default();
        follow.started(&env.capture_devices[0], &env, true);
        env.steamvr_running = true;
        env.capture_defaults = [Some("cable".into()), Some("cable".into()), Some("pico".into())];
        assert_eq!(env.vr_roles(&env.capture_defaults), [None, None, Some("pico".into())]);
        assert_eq!(follow.selected(&env, None).unwrap().id, "pico");
        follow.observe_roles(&env, &env.capture_defaults);
        env.capture_defaults[2] = Some("cable".into());
        let mic = follow.selected(&env, None).unwrap();
        assert_eq!(mic.id, "pico");
        follow.started(mic, &env, true);
        env.steamvr_running = false;
        env.capture_devices[0].is_default = false;
        env.capture_devices[1].is_default = true;
        assert_eq!(follow.selected(&env, None).unwrap().id, "desk");
        follow.observe_roles(&env, &env.capture_defaults);
        assert!(follow.vr.is_none());
    }

    #[test]
    fn early_takeover_expires_if_steamvr_never_appears() {
        let mut env = devices();
        let mut follow = MicFollow::default();
        follow.observe_roles(&env, &[None, None, Some("pico".into())]);
        assert_eq!(follow.selected(&env, None).unwrap().id, "desk");
        env.steamvr_running = true;
        assert_eq!(follow.selected(&env, None).unwrap().id, "pico");
        follow.pending_vr.as_mut().unwrap().1 -= Duration::from_secs(7);
        assert_eq!(follow.selected(&env, None).unwrap().id, "vd");
    }

    #[test]
    fn manual_id_never_falls_back_to_duplicate_or_similar_label() {
        let mut env = devices();
        env.steamvr_running = true;
        env.capture_defaults[2] = Some("pico".into());
        env.capture_devices.push(device("other", "USB Mic", false));
        env.capture_devices.push(device("near", "USB Mic 2", false));
        let follow = MicFollow::default();
        assert_eq!(follow.selected(&env, Some("desk")).unwrap().id, "desk");
        assert!(follow.selected(&env, Some("USB Mic")).is_none());
        env.capture_devices.remove(0);
        assert!(follow.selected(&env, Some("desk")).is_none());
        assert!(follow.selected(&env, Some("USB")).is_none());
    }

    #[test]
    fn require_stable_exit_and_identical_role_evidence() {
        let mut follow = MicFollow { active: Some("pico".into()), steamvr: true, ..Default::default() };
        let sample = |steamvr, input: &str, role: Option<usize>| Selection {
            steamvr, input: Some(input.into()), monitor: None, lost: false,
            reclaim: std::array::from_fn(|i| (role == Some(i)).then(|| "pico".into())),
        };
        assert!(!follow.confirm(sample(false, "desk", None), false));
        assert!(!follow.confirm(sample(true, "pico", None), false));
        assert!(!follow.confirm(sample(true, "pico", Some(0)), false));
        assert!(!follow.confirm(sample(true, "pico", Some(2)), false));
        assert!(follow.confirm(sample(true, "pico", Some(2)), false));
        assert!(!follow.confirm(sample(false, "desk", None), false));
        assert!(follow.confirm(sample(false, "desk", None), false));
    }

    #[test]
    fn unseen_or_repeatedly_failing_monitor_is_suppressed_until_target_changes() {
        let mut follow = MicFollow { monitor: Some("spk-a".into()), ..Default::default() };
        assert!(follow.record_monitor_failure(Some("spk-b"), true));
        assert!(follow.sync_monitor_failure_target(Some("spk-b")));
        // Switching to a different speaker clears suppression.
        assert!(!follow.sync_monitor_failure_target(Some("spk-a")));
        assert!(follow.failed_monitor.is_none());
        // Non-refresh failures allow one retry before suppressing, without losing count across polls.
        assert!(!follow.record_monitor_failure(Some("spk-c"), false));
        assert!(!follow.sync_monitor_failure_target(Some("spk-c")));
        assert!(follow.record_monitor_failure(Some("spk-c"), false));
        assert!(follow.sync_monitor_failure_target(Some("spk-c")));
        follow.reset_session();
        assert!(!follow.sync_monitor_failure_target(Some("spk-c")));
    }
}
