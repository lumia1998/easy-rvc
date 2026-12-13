use crate::i18n::Strings;
use crate::ui::app_view::EasyRvcApp;
use crate::ui::spectrum::{
    ActionTone, PillTone, Spectrum, StatusTone, action_button, hairline, pill_button,
    radio_semantics, status_badge, studio_vu_meter, surface_card,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    Context, Div, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Role,
    StatefulInteractiveElement, Styled, div, px,
};

impl EasyRvcApp {
    pub(super) fn render_vbcable_and_mic_card(
        &self,
        s: Strings,
        sp: Spectrum,
        wide: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let vb_ok = self.audio_env.has_vbcable();
        let vb_unavailable = self.audio_env.vbcable_installed_but_unavailable();
        let mics = self.audio_env.physical_mics();
        let selected_pref = self
            .config
            .preferred_input_device
            .as_deref()
            .and_then(|key| self.audio_env.select_mic(Some(key), None, None))
            .map(|d| d.id.clone())
            .or_else(|| self.config.preferred_input_device.clone());
        let resolved_auto_name = self.mic_follow
            .selected(&self.audio_env, None)
            .map(|d| d.name.clone());
        let effective_mic_name = self
            .effective_input_mic()
            .map(|d| d.name.clone())
            .unwrap_or_else(|| s.t("未检测到可用麦克风", "No microphone detected").into());
        let virtual_output_name = self
            .audio_env
            .vbcable_capture
            .as_ref()
            .map(|d| d.name.clone())
            .unwrap_or_else(|| {
                if vb_unavailable {
                    s.t("VB-CABLE 已安装但当前不可用", "VB-CABLE Installed (Inactive)").into()
                } else {
                    s.t("尚未安装 VB-CABLE", "VB-CABLE not installed").into()
                }
            });
        let virtual_mic_hint = self
            .audio_env
            .vbcable_capture
            .as_ref()
            .map(|d| d.name.as_str())
            .unwrap_or("CABLE Output");

        let testing = self.mic_test_snap.active;
        let live_db = if self.telemetry.running {
            self.telemetry.rms_db
        } else if testing {
            self.mic_test_snap.rms_db
        } else {
            -90.0
        };

        // Build unified mic choices: Auto + detected physical mics
        let auto_label = match &resolved_auto_name {
            Some(name) if s.is_zh() => format!("自动选麦（跟随 SteamVR，当前：{name}）"),
            Some(name) if s.is_ja() => format!("マイク自動選択（SteamVR 連動、現在：{name}）"),
            Some(name) => format!("Auto-select mic with SteamVR (Current: {name})"),
            None => s
                .t("自动跟随系统默认麦克风", "Auto-follow System Default")
                .into(),
        };
        let mut mic_choices: Vec<(Option<String>, String)> = vec![(None, auto_label)];
        for dev in mics {
            mic_choices.push((Some(dev.id.clone()), dev.name.clone()));
        }

        // Use a single aligned column so long and short device names stay visually level.
        let _ = wide;
        let mic_cols: usize = 1;
        let mut mic_grid = v_flex()
            .id("settings-mic-radio-group")
            .role(Role::RadioGroup)
            .aria_label(s.t("选择输入物理麦克风", "Select Physical Input Microphone"))
            .w_full()
            .gap(px(8.0));
        let indexed_mics: Vec<(usize, (Option<String>, String))> =
            mic_choices.into_iter().enumerate().collect();

        for chunk in indexed_mics.chunks(mic_cols) {
            let mut row = h_flex().w_full().gap(px(8.0));
            for (idx, (val, label)) in chunk {
                let is_active = selected_pref == *val;
                let val_click = val.clone();
                let val_key = val.clone();
                let bg = if is_active {
                    sp.accent_soft
                } else {
                    sp.layer_1
                };
                let hover_bg = if is_active {
                    sp.accent_soft_hover
                } else {
                    sp.control_bg
                };

                let mut item = h_flex()
                    .id(("mic-option", *idx))
                    .flex_1()
                    .min_w_0()
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(9.0))
                    .bg(bg)
                    .hover(move |st| st.bg(hover_bg))
                    .cursor_pointer()
                    .items_center()
                    .gap(px(10.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_input_microphone(val_click.clone(), cx);
                    }))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                            this.select_input_microphone(val_key.clone(), cx);
                        }
                    }));

                item = if is_active {
                    item.border(px(0.5)).border_color(sp.accent)
                } else {
                    item.border(px(0.5)).border_color(sp.border_subtle)
                };

                let radio = div()
                    .size(px(15.0))
                    .rounded_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border(px(0.5))
                    .border_color(if is_active {
                        sp.accent
                    } else {
                        sp.border_strong
                    })
                    .children(is_active.then(|| {
                        div().size(px(7.0)).rounded_full().bg(sp.accent)
                    }));

                row = row.child(
                    radio_semantics(item, sp, label.clone(), is_active)
                        .child(radio)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.0))
                                .font_weight(if is_active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if is_active {
                                    sp.accent_text
                                } else {
                                    sp.text_primary
                                })
                                .child(label.clone()),
                        ),
                );
            }
            for _ in chunk.len()..mic_cols {
                row = row.child(div().flex_1().min_w_0());
            }
            mic_grid = mic_grid.child(row);
        }

        surface_card(sp)
            .gap(px(16.0))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .flex_wrap()
                    .child(
                        v_flex()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(sp.text_primary)
                                    .child(s.t("麦克风与 VB-CABLE", "Microphone & VB-CABLE")),
                            )
                            .child(status_badge(
                                sp,
                                if vb_ok {
                                    StatusTone::Positive
                                } else {
                                    StatusTone::Notice
                                },
                                true,
                                if vb_ok {
                                    s.t("虚拟输出（VB-CABLE）已就绪", "Virtual Output Ready")
                                } else if vb_unavailable {
                                    s.t("VB-CABLE 已安装但未启用", "VB-CABLE Installed · Inactive")
                                } else {
                                    s.t("尚未安装 VB-CABLE", "VB-CABLE Not Installed")
                                },
                            )),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(8.0))
                            .child(if testing {
                                pill_button(
                                    "btn-test-microphone",
                                    sp,
                                    PillTone::Negative,
                                    Some(IconName::Square),
                                    s.t("停止测试", "Stop Test"),
                                    false,
                                    cx.listener(|this, _, _, cx| {
                                        this.toggle_mic_test(cx);
                                    }),
                                )
                                .into_any_element()
                            } else {
                                action_button(
                                    "btn-test-microphone",
                                    sp,
                                    ActionTone::Soft,
                                    Some(IconName::Mic),
                                    s.t("测试麦克风", "Test Microphone"),
                                    false,
                                    cx.listener(|this, _, _, cx| {
                                        this.toggle_mic_test(cx);
                                    }),
                                )
                                .into_any_element()
                            })
                            .child(action_button(
                                "btn-refresh-audio",
                                sp,
                                ActionTone::Soft,
                                Some(IconName::RefreshCw),
                                s.t("刷新", "Refresh"),
                                false,
                                cx.listener(|this, _, _, cx| {
                                    this.refresh_devices(cx);
                                }),
                            ))
                            .when(!vb_ok && !vb_unavailable, |row| {
                                row.child(pill_button(
                                    "btn-install-vbcable-header",
                                    sp,
                                    PillTone::Accent,
                                    Some(IconName::Download),
                                    if self.vbcable_installing {
                                        s.t("安装中…", "Installing…")
                                    } else {
                                        s.t("一键安装 VB-CABLE", "Install VB-CABLE")
                                    },
                                    false,
                                    cx.listener(|this, _, _, cx| {
                                        this.trigger_vbcable_install(cx);
                                    }),
                                ))
                            }),
                    ),
            )
            // Clear role mapping: Actual Input -> Virtual Output + live input level meter
            .child(
                v_flex()
                    .w_full()
                    .p(px(12.0))
                    .rounded(px(10.0))
                    .bg(sp.layer_1)
                    .border(px(0.5))
                    .border_color(sp.border_subtle)
                    .gap(px(10.0))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .flex_wrap()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w(px(180.0))
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(sp.text_muted)
                                            .child(s.t(
                                                "实际输入设备（采集你的声音）",
                                                "Actual Input (Captures Your Voice)",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(14.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(sp.text_primary)
                                            .child(effective_mic_name),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w(px(180.0))
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(sp.text_muted)
                                            .child(s.t(
                                                "虚拟输出设备（虚拟麦克风）",
                                                "Virtual Output (Virtual Microphone)",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(14.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if vb_ok {
                                                sp.positive
                                            } else {
                                                sp.notice
                                            })
                                            .child(virtual_output_name),
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .gap(px(5.0))
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .text_size(px(12.0))
                                    .child(
                                        div()
                                            .text_color(sp.text_secondary)
                                            .child(if testing {
                                                s.t("输入电平（测试中）", "Input level (Testing)")
                                            } else if self.telemetry.running {
                                                s.t("输入电平（实时）", "Input level (Live)")
                                            } else {
                                                s.t("输入电平", "Input level")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if testing || self.telemetry.running {
                                                sp.text_primary
                                            } else {
                                                sp.text_muted
                                            })
                                            .child(if testing || self.telemetry.running {
                                                format!("{live_db:.0} dB")
                                            } else {
                                                "-- dB".into()
                                            }),
                                    ),
                            )
                            .child(studio_vu_meter(
                                sp,
                                live_db,
                                None,
                                testing || self.telemetry.running,
                                false,
                            )),
                    )
                    .children(self.mic_test_snap.error.as_ref().map(|err| {
                        div()
                            .text_size(px(12.0))
                            .text_color(sp.negative)
                            .child(err.clone())
                    })),
            )
            .children(self.vbcable_installing.then(|| {
                div()
                    .text_size(px(12.0))
                    .text_color(sp.text_secondary)
                    .child(s.t(
                        "正在下载官方驱动包，请留意管理员权限弹窗，并在弹出的安装窗口中点击「Install Driver」。",
                        "Downloading the official driver. Approve the UAC prompt, then click 'Install Driver' in the popup.",
                    ))
            }))
            .children(
                self.vbcable_install_notice
                    .as_ref()
                    .map(|(message, is_error)| {
                        div()
                            .text_size(px(12.0))
                            .text_color(if *is_error {
                                sp.negative
                            } else {
                                sp.text_secondary
                            })
                            .child(message.clone())
                    }),
            )
            .child(
                v_flex()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(sp.text_secondary)
                            .child(s.t("选择输入物理麦克风", "Select Physical Input Microphone")),
                    )
                    .child(mic_grid),
            )
            .child(
                v_flex()
                    .w_full()
                    .p(px(12.0))
                    .rounded(px(9.0))
                    .bg(sp.layer_1)
                    .border(px(0.5))
                    .border_color(sp.border_subtle)
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(sp.text_primary)
                            .child(s.t("使用说明", "Quick Routing Tip")),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(sp.text_secondary)
                            .child(s.t(
                                "1. 开启变声后会自动接管系统默认麦克风，大多数游戏与语音软件可直接生效。",
                                "1. Starting voice changing automatically sets the Windows default microphone.",
                            )),
                    )
                    .children(vb_unavailable.then(|| {
                        div()
                            .text_size(px(12.0))
                            .text_color(sp.notice)
                            .child(s.t(
                                "检测到本机已安装 VB-CABLE 驱动，但当前未发现可用录制端点（可能被系统禁用、正处于远程桌面音频重定向模式，或刚安装后尚未重启电脑）。请在「系统声音设置 → 录制」中启用或重启电脑后点「刷新」（无需重装驱动）。",
                                "VB-CABLE driver is installed, but no active recording endpoint is visible (disabled in Windows Sound, redirected by Remote Desktop, or pending reboot). Enable it or reboot, then click Refresh.",
                            ))
                    }))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(sp.text_secondary)
                            .child(if s.is_zh() {
                                format!(
                                    "2. 若软件内对方听到的仍是原声，请在该软件语音设置里把「输入设备」改为 {virtual_mic_hint}（不要改系统扬声器）。"
                                )
                            } else if s.is_ja() {
                                format!(
                                    "2. 相手に地声のまま聞こえる場合は、通話アプリの音声設定で「入力デバイス」を {virtual_mic_hint} に変更してください（出力スピーカーは変更しないでください）。"
                                )
                            } else {
                                format!(
                                    "2. If an app still uses your raw mic, pick {virtual_mic_hint} as its input device (never as your system speakers)."
                                )
                            }),
                    ),
            )
            .child(hairline(sp))
            // Collapsible Driver Maintenance entry (keeps Clean Up Names & Reinstall out of primary row)
            .child(
                v_flex()
                    .w_full()
                    .gap(px(10.0))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(sp.text_muted)
                                    .child(s.t(
                                        "虚拟声卡驱动由 VB-Audio Software (vb-audio.com) 提供。",
                                        "Virtual driver provided by VB-Audio Software (vb-audio.com).",
                                    )),
                            )
                            .child(action_button(
                                "btn-toggle-driver-maint",
                                sp,
                                ActionTone::Quiet,
                                Some(if self.show_driver_maintenance {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                }),
                                s.t("驱动维护", "Driver Maintenance"),
                                true,
                                cx.listener(|this, _, _, cx| {
                                    this.show_driver_maintenance = !this.show_driver_maintenance;
                                    cx.notify();
                                }),
                            )),
                    )
                    .children(self.show_driver_maintenance.then(|| {
                        h_flex()
                            .w_full()
                            .p(px(12.0))
                            .rounded(px(9.0))
                            .bg(sp.layer_1)
                            .border(px(0.5))
                            .border_color(sp.border_subtle)
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .flex_wrap()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(200.0))
                                    .text_size(px(12.0))
                                    .text_color(sp.text_secondary)
                                    .child(s.t(
                                        "异常时可重装虚拟声卡，或隐藏多余的 16ch 通道并优化设备显示名称。",
                                        "Reinstall the virtual driver or clean up extra 16ch endpoints if routing misbehaves.",
                                    )),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .when(vb_ok, |row| {
                                        row.child(action_button(
                                            "btn-organize-vbcable",
                                            sp,
                                            ActionTone::Soft,
                                            Some(IconName::Wrench),
                                            s.t("优化命名 / 隐藏 16ch", "Clean Up Names"),
                                            true,
                                            cx.listener(|this, _, _, cx| {
                                                this.trigger_vbcable_organize(cx);
                                            }),
                                        ))
                                    })
                                    .child(action_button(
                                        "btn-install-vbcable",
                                        sp,
                                        ActionTone::Soft,
                                        Some(IconName::Download),
                                        if self.vbcable_installing {
                                            s.t("安装中…", "Installing…")
                                        } else if vb_ok {
                                            s.t("重装驱动", "Reinstall Driver")
                                        } else {
                                            s.t("安装 VB-CABLE", "Install VB-CABLE")
                                        },
                                        true,
                                        cx.listener(|this, _, _, cx| {
                                            this.trigger_vbcable_install(cx);
                                        }),
                                    )),
                            )
                    })),
            )
    }
}
