use crate::i18n::Strings;
use crate::ui::app_view::{EasyRvcApp, SettingsSection, SoundpadOutput};
use crate::ui::spectrum::{
    ActionTone, PillTone, Spectrum, StatusTone, action_button, button_semantics, hairline,
    icon_button, kbd_chip, pill_button, segmented_picker, spectrum_slider,
    status_badge, surface_card,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::{
    Anchor, App, Context, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px,
};

fn clip_playback_menu(
    menu: PopupMenu,
    s: Strings,
    current_output: SoundpadOutput,
    current_gain: f32,
    play: impl Fn(SoundpadOutput, &mut App) + 'static,
    set_gain: impl Fn(f32, &mut App) + 'static,
) -> PopupMenu {
    let menu = playback_menu(menu, s, current_output, play).separator();
    let set_gain = std::rc::Rc::new(set_gain);
    let current_pct = (current_gain * 100.0).round() as i32;
    let presets: [(i32, f32); 6] = [
        (50, 0.5),
        (75, 0.75),
        (100, 1.0),
        (125, 1.25),
        (150, 1.5),
        (200, 2.0),
    ];
    presets.into_iter().fold(menu, |menu, (pct, gain)| {
        let set_gain = set_gain.clone();
        let label = format!("{} {pct}%", s.t("单曲音量", "Clip Volume"));
        menu.item(
            PopupMenuItem::new(label)
                .checked(current_pct == pct)
                .on_click(move |_, _, cx| {
                    set_gain(gain, cx);
                }),
        )
    })
}

fn playback_menu(
    menu: PopupMenu,
    s: Strings,
    current_output: SoundpadOutput,
    play: impl Fn(SoundpadOutput, &mut App) + 'static,
) -> PopupMenu {
    let play = std::rc::Rc::new(play);
    SoundpadOutput::ALL.into_iter().fold(menu, |menu, output| {
        let play = play.clone();
        menu.item(
            PopupMenuItem::new(output.menu_label(s))
                .checked(output == current_output)
                .on_click(move |_, _, cx| {
                    play(output, cx);
                }),
        )
    })
}

impl EasyRvcApp {
    pub fn render_soundpad_tab(
        &self,
        s: Strings,
        sp: Spectrum,
        inner_w: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let vol_pct = (self.config.sfx_volume * 100.0).round() as i32;
        let active_sfx = self
            .local_sfx_snap
            .path
            .clone()
            .or_else(|| self.telemetry.sfx_path.clone())
            .unwrap_or_default();
        let is_playing_any =
            self.local_sfx_snap.playing || self.telemetry.sfx_playing || self.soundpad_app.is_some();

        let has_slot_hotkey_conflict = !self.config.hotkeys.soundpad_modifier.trim().is_empty()
            && self
                .config
                .soundpad_hotkeys
                .iter()
                .enumerate()
                .any(|(slot, bound)| bound.is_some() && !self.hotkeys.sound_available[slot]);

        let header = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .flex_wrap()
            .child(
                h_flex()
                    .items_center()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(
                        div()
                            .text_size(px(20.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(sp.text_primary)
                            .child(s.t("音效板", "Soundpad")),
                    )
                    .children((!self.config.hotkeys.stop_sfx.trim().is_empty()).then(|| {
                        let hk = self.config.hotkeys.stop_sfx.clone();
                        if self.hotkeys.stop_available {
                            kbd_chip(sp, hk).into_any_element()
                        } else {
                            let label = if s.is_zh() {
                                format!("{hk} 被占用")
                            } else if s.is_ja() {
                                format!("{hk} 競合")
                            } else {
                                format!("{hk} In Use")
                            };
                            let tip: String = s
                                .t(
                                    "停止音效快捷键已被其他程序占用，点击前往修改",
                                    "Stop-playback shortcut is in use by another app. Click to change.",
                                )
                                .into();
                            action_button(
                                "sfx-stop-hotkey-conflict",
                                sp,
                                ActionTone::Soft,
                                None,
                                label,
                                true,
                                cx.listener(|this, _, _, cx| {
                                    this.open_settings_section(SettingsSection::Hotkeys, cx);
                                }),
                            )
                            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                            .into_any_element()
                        }
                    }))
                    .children(has_slot_hotkey_conflict.then(|| {
                        let label = s.t("音效快捷键被占用", "Slot Hotkeys In Use");
                        let tip: String = s
                            .t(
                                "部分音效 1–9 快捷键被其他程序占用，点击前往更换前缀",
                                "Some Soundpad 1–9 hotkeys are in use. Click to change modifier.",
                            )
                            .into();
                        action_button(
                            "sfx-slot-hotkey-conflict",
                            sp,
                            ActionTone::Soft,
                            None,
                            label,
                            true,
                            cx.listener(|this, _, _, cx| {
                                this.open_settings_section(SettingsSection::Hotkeys, cx);
                            }),
                        )
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    })),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.0))
                    .child({
                        let downloading = self.preset_download.is_some();
                        let mut btn = action_button(
                            "sfx-download-presets",
                            sp,
                            ActionTone::Soft,
                            Some(IconName::Download),
                            if downloading {
                                self.preset_download_label()
                            } else {
                                s.t("默认音效", "Default Sounds").to_string()
                            },
                            false,
                            cx.listener(move |this, _, _, cx| {
                                if !downloading {
                                    this.download_preset_sounds(cx);
                                }
                            }),
                        );
                        if downloading {
                            btn = btn.opacity(0.55).cursor_default();
                        }
                        btn
                    })
                    .child(action_button(
                        "sfx-open-dir",
                        sp,
                        ActionTone::Soft,
                        Some(IconName::FolderOpen),
                        s.t("打开目录", "Folder"),
                        false,
                        cx.listener(|this, _, _, _| {
                            this.open_soundpad_folder();
                        }),
                    ))
                    .child(action_button(
                        "sfx-rescan",
                        sp,
                        ActionTone::Soft,
                        Some(IconName::RefreshCw),
                        s.t("刷新", "Refresh"),
                        false,
                        cx.listener(|this, _, _, cx| {
                            this.rescan_sounds(cx);
                        }),
                    ))
                    .child(pill_button(
                        "sfx-stop-btn",
                        sp,
                        if is_playing_any {
                            PillTone::Negative
                        } else {
                            PillTone::Secondary
                        },
                        Some(IconName::Square),
                        s.t("停止播放", "Stop"),
                        false,
                        cx.listener(|this, _, _, cx| {
                            this.stop_soundpad(cx);
                        }),
                    )),
            );

        let controls = surface_card(sp)
            .gap(px(14.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(12.0))
                            .items_center()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(sp.text_secondary)
                                    .child(s.t("播放去向", "Play to")),
                            )
                            .child(
                                div().flex_1().min_w(px(280.0)).child(segmented_picker(
                                    "soundpad-output",
                                    sp,
                                    SoundpadOutput::ALL
                                        .into_iter()
                                        .map(|output| SharedString::from(output.label(s)))
                                        .collect(),
                                    SoundpadOutput::ALL
                                        .iter()
                                        .position(|output| *output == self.soundpad_output),
                                    true,
                                    cx.listener(|this, index: &usize, _, cx| {
                                        this.set_soundpad_output(SoundpadOutput::ALL[*index], cx)
                                    }),
                                )),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.0))
                                    .text_color(sp.text_secondary)
                                    .child(self.soundpad_output.audience_hint(s)),
                            )
                            .children(
                                (self.soundpad_output.sends_to_mic()
                                    && !self.checking_local_runtime()
                                    && !self.runtime_ready)
                                    .then(|| {
                                        action_button(
                                            "sfx-goto-runtime-setup",
                                            sp,
                                            ActionTone::Soft,
                                            Some(IconName::Settings),
                                            s.t("查看运行环境", "View Runtime"),
                                            true,
                                            cx.listener(|this, _, _, cx| {
                                                this.open_settings_section(
                                                    SettingsSection::Runtime,
                                                    cx,
                                                );
                                            }),
                                        )
                                    }),
                            ),
                    ),
            )
            .children((self.soundpad_output.sends_to_mic() && !self.enabled).then(|| {
                let target_mic = self
                    .audio_env
                    .vbcable_capture
                    .as_ref()
                    .map(|d| d.name.as_str())
                    .unwrap_or("VB-CABLE");
                div().text_size(px(12.0)).text_color(sp.text_muted).child(if s.is_zh() {
                    format!(
                        "单独发送音效时会临时将系统默认麦克风切到虚拟麦克风（{target_mic}），仅通过麦克风输出音效。"
                    )
                } else if s.is_ja() {
                    format!(
                        "効果音を単独送信すると、一時的に Windows 既定マイクが仮想マイク（{target_mic}）へ切り替わり、効果音のみがマイク出力されます。"
                    )
                } else {
                    format!(
                        "Temporarily routes Windows default mic to virtual mic ({target_mic}) so only the clip goes through the mic."
                    )
                })
            }))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(18.0))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(12.0))
                            .child(
                                Icon::new(if vol_pct == 0 {
                                    IconName::VolumeX
                                } else {
                                    IconName::Volume2
                                })
                                .size(px(16.0))
                                .text_color(sp.text_secondary),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(spectrum_slider(&self.sfx_vol_slider, &self.sfx_vol_focus, s.t("音效音量", "Soundpad Volume"), sp, true, cx)),
                            )
                            .child(
                                div()
                                    .min_w(px(44.0))
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .bg(sp.control_bg)
                                    .flex()
                                    .justify_center()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(sp.text_primary)
                                    .child(format!("{vol_pct}%")),
                            ),
                    ),
            )
            .children(
                (self.soundpad_app.is_some()
                    && self.soundpad_app_output == Some(SoundpadOutput::Mic))
                .then(|| {
                    div()
                        .text_size(px(12.0))
                        .text_color(sp.text_secondary)
                        .child(s.t(
                            "「仅麦克风」模式下应用音频直通虚拟麦克风，请在目标应用内直接调节音量。",
                            "In Microphone Only mode, app audio routes directly to the virtual mic. Adjust volume inside the target app.",
                        ))
                }),
            )
            .child(hairline(sp))
            .child(self.render_soundpad_app_source(s, sp, inner_w, cx));

        let cols = if inner_w >= 1100.0 {
            5
        } else if inner_w >= 860.0 {
            4
        } else if inner_w >= 620.0 {
            3
        } else if inner_w >= 390.0 {
            2
        } else {
            1
        };

        let list = if self.sounds.is_empty() {
            surface_card(sp)
                .py(px(40.0))
                .items_center()
                .gap(px(12.0))
                .child(
                    div()
                        .size(px(48.0))
                        .rounded(px(14.0))
                        .bg(sp.control_bg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(IconName::Music)
                                .size(px(22.0))
                                .text_color(sp.text_muted),
                        ),
                )
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(sp.text_primary)
                        .child(s.t("目录下暂无音频文件", "No Audio Clips Found")),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(sp.text_muted)
                        .child(s.t(
                            "支持 WAV、MP3、FLAC、OGG 和 M4A。把文件放进目录后切回本页会自动扫描，也可点击右上角「刷新」。",
                            "Supports WAV, MP3, FLAC, OGG, and M4A. Drop files in the folder and return, or click Refresh.",
                        )),
                )
                .child(
                    h_flex()
                        .gap(px(8.0))
                        .child({
                            let downloading = self.preset_download.is_some();
                            let mut btn = pill_button(
                                "sfx-download-presets-empty",
                                sp,
                                PillTone::Accent,
                                Some(IconName::Download),
                                if downloading {
                                    self.preset_download_label()
                                } else {
                                    s.t("拉取默认音效", "Get Default Sounds").to_string()
                                },
                                false,
                                cx.listener(move |this, _, _, cx| {
                                    if !downloading {
                                        this.download_preset_sounds(cx);
                                    }
                                }),
                            );
                            if downloading {
                                btn = btn.opacity(0.55).cursor_default();
                            }
                            btn
                        })
                        .child(pill_button(
                            "sfx-pick-folder-empty",
                            sp,
                            PillTone::Secondary,
                            Some(IconName::FolderOpen),
                            s.t("选择音效目录", "Choose Folder"),
                            false,
                            cx.listener(|this, _, _, cx| {
                                this.pick_soundpad_folder(cx);
                            }),
                        ))
                        .child(action_button(
                            "sfx-open-folder-empty",
                            sp,
                            ActionTone::Soft,
                            Some(IconName::FolderOpen),
                            s.t("打开当前目录", "Open Folder"),
                            false,
                            cx.listener(|this, _, _, _| {
                                this.open_soundpad_folder();
                            }),
                        )),
                )
                .into_any_element()
        } else {
            let indexed: Vec<(usize, &crate::scanner::SoundClip)> =
                self.sounds.iter().enumerate().collect();
            let total_rows = indexed.len().div_ceil(cols);
            let current_output = self.soundpad_output;
            let mut grid = v_flex().w_full().gap(px(10.0));

            for (row_idx, chunk) in indexed.chunks(cols).enumerate() {
                // Flip upward on the bottom row so the menu never overlaps lower cards or clips offscreen.
                let menu_anchor = if row_idx + 1 == total_rows {
                    Anchor::BottomRight
                } else {
                    Anchor::TopRight
                };
                let mut row = h_flex().w_full().gap(px(10.0));
                for &(idx, clip) in chunk {
                    let clip_path = clip.path.to_string_lossy().to_string();
                    let menu_path = clip_path.clone();
                    let btn_menu_path = clip_path.clone();
                    let app_view = cx.entity().downgrade();
                    let btn_app_view = cx.entity().downgrade();
                    let hotkey_slot = self.config.soundpad_hotkey_slot(&clip_path);
                    let playing = (self.local_sfx_snap.playing || self.telemetry.sfx_playing)
                        && !active_sfx.is_empty()
                        && active_sfx.eq_ignore_ascii_case(&clip_path);

                    let bg = if playing {
                        sp.accent_soft
                    } else {
                        sp.layer_2
                    };
                    let hover_bg = if playing {
                        sp.accent_soft_hover
                    } else {
                        sp.layer_2_hover
                    };

                    let clip_click = clip_path.clone();
                    let clip_key = clip_path;
                    let mut card = v_flex()
                        .id(("sfx-clip", idx))
                        .flex_1()
                        .min_w_0()
                        .p(px(13.0))
                        .rounded(px(11.0))
                        .cursor_pointer()
                        .bg(bg)
                        .hover(move |st| st.bg(hover_bg))
                        .gap(px(10.0))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.play_soundpad_clip(&clip_click, cx);
                        }))
                        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                cx.stop_propagation();
                                this.play_soundpad_clip(&clip_key, cx);
                            }
                        }));

                    card = if playing {
                        card.border(px(0.5)).border_color(sp.accent)
                    } else {
                        card.border(px(0.5)).border_color(sp.border_subtle)
                    };

                    card = button_semantics(card, sp, clip.display_name.clone())
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap(px(9.0))
                                .child(
                                    div()
                                        .size(px(28.0))
                                        .rounded(px(8.0))
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .bg(if playing {
                                            sp.accent
                                        } else {
                                            sp.control_bg
                                        })
                                        .child(
                                            Icon::new(IconName::Play)
                                                .size(px(12.0))
                                                .text_color(if playing {
                                                    sp.on_accent
                                                } else {
                                                    sp.text_secondary
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(14.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if playing {
                                            sp.accent_text
                                        } else {
                                            sp.text_primary
                                        })
                                        .child(clip.display_name.clone()),
                                )
                                .child(
                                    // `gpui_kit::component::menu::PopupMenu` handles Escape dismissal,
                                    // `.occlude()` backdrop isolation, and focus restoration natively.
                                    div()
                                        .id(("sfx-clip-more-wrap", idx))
                                        .flex_shrink_0()
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_mouse_up(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(|_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .child(
                                            Button::new(("sfx-clip-more", idx))
                                                .icon(
                                                    Icon::new(IconName::Ellipsis)
                                                        .size(px(14.0))
                                                        .text_color(sp.text_muted),
                                                )
                                                .ghost()
                                                .xsmall()
                                                .dropdown_menu_with_anchor(
                                                    menu_anchor,
                                                    {
                                                        let clip_gain = self.config.clip_volume_for(&btn_menu_path);
                                                        move |menu, _, _| {
                                                            let app_view = btn_app_view.clone();
                                                            let app_view_gain = btn_app_view.clone();
                                                            let path = btn_menu_path.clone();
                                                            let path_gain = btn_menu_path.clone();
                                                            clip_playback_menu(
                                                                menu,
                                                                s,
                                                                current_output,
                                                                clip_gain,
                                                                move |output, cx| {
                                                                    let _ = app_view.update(cx, |this, cx| {
                                                                        this.play_soundpad_clip_to(&path, output, cx)
                                                                    });
                                                                },
                                                                move |gain, cx| {
                                                                    let _ = app_view_gain.update(cx, |this, cx| {
                                                                        this.set_clip_volume(path_gain.clone(), gain, cx)
                                                                    });
                                                                },
                                                            )
                                                        }
                                                    },
                                                ),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.0))
                                        .text_color(if playing {
                                            sp.text_secondary
                                        } else {
                                            sp.text_muted
                                        })
                                        .child(if clip.group.is_empty() {
                                            s.t("默认目录", "Root").into()
                                        } else {
                                            clip.group.clone()
                                        }),
                                )
                                .children({
                                    let gain_pct = (self.config.clip_volume_for(&clip.path.to_string_lossy()) * 100.0).round() as i32;
                                    (gain_pct != 100).then(|| {
                                        status_badge(
                                            sp,
                                            StatusTone::Accent,
                                            false,
                                            format!("{gain_pct}%"),
                                        )
                                    })
                                })
                                .children(hotkey_slot.and_then(|slot| {
                                    let shortcut = self.config.hotkeys.soundpad_slot_label(slot)?;
                                    if self.hotkeys.sound_available[slot] {
                                        Some(kbd_chip(sp, shortcut))
                                    } else {
                                        let label = if s.is_zh() {
                                            format!("{shortcut} 占用")
                                        } else if s.is_ja() {
                                            format!("{shortcut} 競合")
                                        } else {
                                            format!("{shortcut} In Use")
                                        };
                                        Some(status_badge(sp, StatusTone::Notice, false, label))
                                    }
                                })),
                        );

                    row = row.child(card.context_menu({
                        let clip_gain = self.config.clip_volume_for(&menu_path);
                        move |menu, _, _| {
                            let app_view = app_view.clone();
                            let app_view_gain = app_view.clone();
                            let path = menu_path.clone();
                            let path_gain = menu_path.clone();
                            clip_playback_menu(
                                menu,
                                s,
                                current_output,
                                clip_gain,
                                move |output, cx| {
                                    let _ = app_view.update(cx, |this, cx| this.play_soundpad_clip_to(&path, output, cx));
                                },
                                move |gain, cx| {
                                    let _ = app_view_gain.update(cx, |this, cx| {
                                        this.set_clip_volume(path_gain.clone(), gain, cx)
                                    });
                                },
                            )
                        }
                    }));
                }
                for _ in chunk.len()..cols {
                    row = row.child(div().flex_1().min_w_0());
                }
                grid = grid.child(row);
            }

            grid.into_any_element()
        };

        let sparse_add_card = (!self.sounds.is_empty() && self.sounds.len() <= 3).then(|| {
            h_flex()
                .w_full()
                .px(px(16.0))
                .py(px(14.0))
                .rounded(px(12.0))
                .bg(sp.layer_2)
                .border(px(0.5))
                .border_color(sp.border_subtle)
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .flex_wrap()
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .size(px(32.0))
                                .rounded(px(8.0))
                                .bg(sp.control_bg)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    Icon::new(IconName::FolderOpen)
                                        .size(px(15.0))
                                        .text_color(sp.text_secondary),
                                ),
                        )
                        .child(
                            v_flex()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(14.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(sp.text_primary)
                                        .child(s.t("添加更多音效素材", "Add More Audio Clips")),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(sp.text_muted)
                                        .child(s.t(
                                            "支持 WAV / MP3 / FLAC / OGG / M4A，放入目录后自动识别",
                                            "Supports WAV, MP3, FLAC, OGG, and M4A",
                                        )),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(action_button(
                            "sfx-sparse-open-folder",
                            sp,
                            ActionTone::Soft,
                            Some(IconName::FolderOpen),
                            s.t("打开目录", "Open Folder"),
                            true,
                            cx.listener(|this, _, _, _| {
                                this.open_soundpad_folder();
                            }),
                        ))
                        .child(action_button(
                            "sfx-goto-settings",
                            sp,
                            ActionTone::Quiet,
                            Some(IconName::ArrowRight),
                            s.t("更改目录", "Change Folder"),
                            true,
                            cx.listener(|this, _, _, cx| {
                                this.open_settings_section(SettingsSection::Folders, cx);
                            }),
                        )),
                )
        });

        let footer_link = (self.sounds.len() > 3).then(|| {
            h_flex().w_full().justify_end().child(action_button(
                "sfx-goto-settings-more",
                sp,
                ActionTone::Quiet,
                Some(IconName::ArrowRight),
                s.t("在设置中管理音效目录", "Manage folder in Settings"),
                true,
                cx.listener(|this, _, _, cx| {
                    this.open_settings_section(SettingsSection::Folders, cx);
                }),
            ))
        });

        v_flex()
            .w_full()
            .gap(px(16.0))
            .child(header)
            .child(controls)
            .child(list)
            .children(sparse_add_card)
            .children(footer_link)
    }

    fn render_soundpad_app_source(
        &self,
        s: Strings,
        sp: Spectrum,
        inner_w: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active_pid = self.soundpad_app.as_ref().map(|a| a.pid);
        let list_open = self.soundpad_apps.is_some();
        let app_connected = self.soundpad_app.as_ref().is_some_and(|app| {
            self.soundpad_app_output != Some(SoundpadOutput::SpeakersAndMic)
                || (self.telemetry.sfx_playing && self.telemetry.sfx_path.as_deref() == Some(app.name.as_str()))
        });

        let app_cols: usize = if inner_w >= 860.0 {
            3
        } else if inner_w >= 520.0 {
            2
        } else {
            1
        };

        v_flex()
            .w_full()
            .gap(px(12.0))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.0))
                            .min_w_0()
                            .child(
                                Icon::new(IconName::AppWindow)
                                    .size(px(15.0))
                                    .text_color(sp.text_secondary),
                            )
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(sp.text_primary)
                                    .child(s.t("应用音源", "App Audio")),
                            )
                            .children(self.soundpad_apps.as_ref().map(|apps| {
                                status_badge(
                                    sp,
                                    StatusTone::Neutral,
                                    false,
                                    if s.is_zh() {
                                        format!("{} 个应用", apps.len())
                                    } else if s.is_ja() {
                                        format!("{} アプリ", apps.len())
                                    } else {
                                        format!("{} apps", apps.len())
                                    },
                                )
                            }))
                            .children(self.soundpad_app.as_ref().map(|app| {
                                status_badge(
                                    sp,
                                    StatusTone::Accent,
                                    true,
                                    format!(
                                        "{} ({})",
                                        app.name,
                                        if app_connected {
                                            s.t("已接入", "Connected")
                                        } else {
                                            s.t("正在接入", "Connecting")
                                        }
                                    ),
                                )
                            })),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(6.0))
                            .child(action_button(
                                "soundpad-apps-refresh",
                                sp,
                                ActionTone::Soft,
                                Some(IconName::RefreshCw),
                                if list_open {
                                    s.t("刷新应用", "Refresh Apps")
                                } else if self.soundpad_app.is_some() {
                                    s.t("切换应用", "Switch App")
                                } else {
                                    s.t("选择应用", "Choose App")
                                },
                                true,
                                cx.listener(|this, _, _, cx| {
                                    this.refresh_soundpad_apps(cx);
                                }),
                            ))
                            .children(list_open.then(|| {
                                icon_button(
                                    "soundpad-apps-close",
                                    sp,
                                    s.t("收起应用列表", "Collapse App List"),
                                    false,
                                    true,
                                    28.0,
                                    Icon::new(IconName::X)
                                        .size(px(14.0))
                                        .text_color(sp.text_secondary),
                                    cx.listener(|this, _, _, cx| {
                                        this.soundpad_apps = None;
                                        cx.notify();
                                    }),
                                )
                            })),
                    ),
            )
            // Compact active-app banner when connected and picker is collapsed
            .children((!list_open).then(|| {
                self.soundpad_app.as_ref().map(|app| {
                    let menu_app = app.clone();
                    let btn_menu_app = app.clone();
                    let app_view = cx.entity().downgrade();
                    let btn_app_view = cx.entity().downgrade();
                    let tint_bg = sp.accent_soft;
                    let tint_fg = sp.accent_text;

                    h_flex()
                        .id(("soundpad-active-app", app.pid as usize))
                        .w_full()
                        .px(px(12.0))
                        .py(px(10.0))
                        .rounded(px(10.0))
                        .bg(tint_bg)
                        .border(px(0.5))
                        .border_color(tint_fg)
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .size(px(28.0))
                                        .rounded(px(8.0))
                                        .flex_shrink_0()
                                        .bg(sp.layer_2)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            Icon::new(IconName::Volume2)
                                                .size(px(14.0))
                                                .text_color(tint_fg),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(1.0))
                                        .child(
                                            div()
                                                .text_size(px(14.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(sp.text_primary)
                                                .child(app.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .text_color(tint_fg)
                                                .child(if app_connected {
                                                    self.soundpad_app_output.unwrap_or(self.soundpad_output).label(s)
                                                } else {
                                                    s.t("正在建立应用音频捕获...", "Connecting audio loopback...")
                                                }),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    Button::new("soundpad-active-app-more")
                                        .icon(
                                            Icon::new(IconName::Ellipsis)
                                                .size(px(14.0))
                                                .text_color(sp.text_secondary),
                                        )
                                        .ghost()
                                        .xsmall()
                                        .dropdown_menu_with_anchor(
                                            Anchor::TopRight,
                                            {
                                                let current_output = self.soundpad_app_output.unwrap_or(self.soundpad_output);
                                                move |menu, _, _| {
                                                    let app_view = btn_app_view.clone();
                                                    let app = btn_menu_app.clone();
                                                    playback_menu(menu, s, current_output, move |output, cx| {
                                                        let _ = app_view.update(cx, |this, cx| {
                                                            this.play_soundpad_app_to(app.clone(), output, cx)
                                                        });
                                                    })
                                                }
                                            },
                                        ),
                                )
                                .child(action_button(
                                    "soundpad-app-disconnect",
                                    sp,
                                    ActionTone::Soft,
                                    Some(IconName::Square),
                                    s.t("断开", "Disconnect"),
                                    true,
                                    cx.listener(|this, _, _, cx| {
                                        this.stop_soundpad(cx);
                                    }),
                                )),
                        )
                        .context_menu({
                            let current_output = self.soundpad_app_output.unwrap_or(self.soundpad_output);
                            move |menu, _, _| {
                                let app_view = app_view.clone();
                                let app = menu_app.clone();
                                playback_menu(menu, s, current_output, move |output, cx| {
                                    let _ = app_view.update(cx, |this, cx| this.play_soundpad_app_to(app.clone(), output, cx));
                                })
                            }
                        })
                })
            }).flatten())
            // Adaptive multi-column Spectrum 2 App Card Grid
            .children(self.soundpad_apps.as_ref().map(|apps| {
                if apps.is_empty() {
                    return h_flex()
                        .w_full()
                        .px(px(14.0))
                        .py(px(12.0))
                        .rounded(px(10.0))
                        .bg(sp.layer_1)
                        .border(px(0.5))
                        .border_color(sp.border_subtle)
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            Icon::new(IconName::VolumeX)
                                .size(px(15.0))
                                .text_color(sp.text_muted),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(sp.text_muted)
                                .child(s.t(
                                    "未检测到正在发声的应用。请先在播放器或浏览器中开始播放，再点击「刷新应用」。",
                                    "No audio apps detected. Start playback in your player or browser, then click Refresh Apps.",
                                )),
                        )
                        .into_any_element();
                }

                let mut grid = v_flex().w_full().gap(px(8.0));
                if apps.len() > app_cols * 3 {
                    grid = grid.pr(px(12.0));
                }
                for chunk in apps.chunks(app_cols) {
                    let mut row = h_flex().w_full().gap(px(8.0));
                    for app in chunk {
                        let name = app.name.clone();
                        let pid = app.pid;
                        let playing = app.playing;
                        let is_selected = active_pid == Some(pid);
                        let duplicate = apps.iter().any(|other| other.pid != pid && other.name == name);
                        let title = if duplicate {
                            format!("{name} ({pid})")
                        } else {
                            name
                        };

                        let subtitle = if is_selected {
                            s.t("当前已接入，点击重新连接", "Connected, click to reconnect").to_string()
                        } else if let Some(detail) = &app.detail {
                            detail.clone()
                        } else if playing {
                            s.t("正在出声，点击选择", "Playing, click to select").to_string()
                        } else {
                            s.t("静音待机，点击预设接入", "Idle, click to route").to_string()
                        };

                        let bg = if is_selected {
                            sp.accent_soft
                        } else if playing {
                            sp.layer_2
                        } else {
                            sp.layer_1
                        };
                        let hover_bg = if is_selected {
                            sp.accent_soft_hover
                        } else {
                            sp.control_bg
                        };
                        let border_color = if is_selected {
                            sp.accent
                        } else if playing {
                            sp.border_strong
                        } else {
                            sp.border_subtle
                        };

                        let icon_tile_bg = if is_selected {
                            sp.accent
                        } else if playing {
                            sp.accent_soft
                        } else {
                            sp.control_bg
                        };
                        let icon_tile_fg = if is_selected {
                            sp.on_accent
                        } else if playing {
                            sp.accent_text
                        } else {
                            sp.text_secondary
                        };
                        let icon_name = if is_selected {
                            IconName::Check
                        } else if playing {
                            IconName::Volume2
                        } else {
                            IconName::AppWindow
                        };

                        let app_clone = app.clone();
                        let menu_app = app.clone();
                        let btn_menu_app = app.clone();
                        let app_view = cx.entity().downgrade();
                        let btn_app_view = cx.entity().downgrade();
                        let card = h_flex()
                            .id(("soundpad-app", pid as usize))
                            .flex_1()
                            .min_w_0()
                            .px(px(11.0))
                            .py(px(10.0))
                            .rounded(px(10.0))
                            .bg(bg)
                            .border(px(0.5))
                            .border_color(border_color)
                            .hover(move |st| st.bg(hover_bg))
                            .cursor_pointer()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.play_soundpad_app(app_clone.clone(), cx);
                            }));

                        let card = button_semantics(card, sp, title.clone())
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .size(px(30.0))
                                            .rounded(px(8.0))
                                            .flex_shrink_0()
                                            .bg(icon_tile_bg)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                Icon::new(icon_name)
                                                    .size(px(14.0))
                                                    .text_color(icon_tile_fg),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .w_full()
                                                    .truncate()
                                                    .text_size(px(14.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(if is_selected {
                                                        sp.accent_text
                                                    } else {
                                                        sp.text_primary
                                                    })
                                                    .child(title),
                                            )
                                            .child(
                                                div()
                                                    .w_full()
                                                    .truncate()
                                                    .text_size(px(12.0))
                                                    .text_color(sp.text_muted)
                                                    .child(subtitle),
                                            ),
                                    ),
                            )
                            .children(is_selected.then(|| {
                                status_badge(sp, StatusTone::Accent, true, s.t("已接入", "Active"))
                            }))
                            .children((!is_selected && playing).then(|| {
                                status_badge(
                                    sp,
                                    StatusTone::Positive,
                                    true,
                                    s.t("出声中", "Live"),
                                )
                            }))
                            .child(
                                div()
                                    .id(("soundpad-app-more-wrap", pid as usize))
                                    .flex_shrink_0()
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_mouse_up(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(|_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .child(
                                        Button::new(("soundpad-app-more", pid as usize))
                                            .icon(
                                                Icon::new(IconName::Ellipsis)
                                                    .size(px(14.0))
                                                    .text_color(sp.text_muted),
                                            )
                                            .ghost()
                                            .xsmall()
                                            .dropdown_menu_with_anchor(
                                                Anchor::TopRight,
                                                {
                                                    let current_output = self.soundpad_output;
                                                    move |menu, _, _| {
                                                        let app_view = btn_app_view.clone();
                                                        let app = btn_menu_app.clone();
                                                        playback_menu(menu, s, current_output, move |output, cx| {
                                                            let _ = app_view.update(cx, |this, cx| {
                                                                this.play_soundpad_app_to(
                                                                    app.clone(),
                                                                    output,
                                                                    cx,
                                                                )
                                                            });
                                                        })
                                                    }
                                                },
                                            ),
                                    ),
                            );

                        row = row.child(card.context_menu({
                            let current_output = self.soundpad_output;
                            move |menu, _, _| {
                                let app_view = app_view.clone();
                                let app = menu_app.clone();
                                playback_menu(menu, s, current_output, move |output, cx| {
                                    let _ = app_view.update(cx, |this, cx| this.play_soundpad_app_to(app.clone(), output, cx));
                                })
                            }
                        }));
                    }
                    for _ in chunk.len()..app_cols {
                        row = row.child(div().flex_1().min_w_0());
                    }
                    grid = grid.child(row);
                }

                div()
                    .id("soundpad-app-list")
                    .max_h(px(210.0))
                    .w_full()
                    .overflow_y_scrollbar()
                    .child(grid)
                    .into_any_element()
            }))
    }
}
