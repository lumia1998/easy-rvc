use crate::i18n::Strings;
use crate::ui::app_view::{EasyRvcApp, HotkeyCaptureTarget, SettingsSection};
use crate::ui::spectrum::{
    ActionTone, PillTone, Spectrum, StatusTone, action_button, hairline, icon_button, kbd_chip,
    pill_button, status_badge, surface_card,
};
use crate::ui::state::truncate_display_path;
use crate::update_check::{UpdateErrorStage, UpdateStatus, localize_update_error};
use gpui_kit::assets::IconName;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    Context, Div, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, ParentElement,
    StatefulInteractiveElement, Styled, div, px, relative,
};
use std::path::Path;

const MODELSCOPE_URL: &str =
    "https://modelscope.cn/models/aihobbyist/RVC_Model_Collection/files";
const HUGGINGFACE_URL: &str =
    "https://huggingface.co/chaye741/RVC-Voice-Models/tree/main";

impl EasyRvcApp {
    pub fn render_settings_tab_bar(
        &self,
        s: Strings,
        sp: Spectrum,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tabs: [(SettingsSection, &str); 6] = [
            (SettingsSection::Folders, s.t("模型与音效", "Folders")),
            (SettingsSection::Runtime, s.t("运行环境", "Runtime")),
            (SettingsSection::Engine, s.t("算法与延迟", "Engine")),
            (SettingsSection::Microphone, s.t("麦克风", "Microphone")),
            (SettingsSection::Hotkeys, s.t("快捷键", "Hotkeys")),
            (SettingsSection::Appearance, s.t("外观与配色", "Appearance")),
        ];

        let checking_update = matches!(
            self.update_status,
            UpdateStatus::Checking
                | UpdateStatus::Downloading { .. }
                | UpdateStatus::Verifying { .. }
        );
        let mut bar = v_flex()
            .w_full()
            .flex_shrink_0()
            .px(px(24.0))
            .py(px(10.0))
            .bg(sp.layer_1)
            .border_b(px(0.5))
            .border_color(sp.border_subtle)
            .items_center()
            .gap(px(8.0));

        let mut inner = h_flex()
            .w_full()
            .max_w(px(920.0))
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .flex_wrap()
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(16.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(sp.text_primary)
                            .child(s.t("偏好设置", "Preferences")),
                    )
                    .child(status_badge(
                        sp,
                        StatusTone::Neutral,
                        false,
                        format!("v{}", env!("CARGO_PKG_VERSION")),
                    ))
                    .child(action_button(
                        "settings-check-updates",
                        sp,
                        ActionTone::Soft,
                        Some(IconName::RefreshCw),
                        if matches!(self.update_status, UpdateStatus::Checking) {
                            s.t("检查中…", "Checking…")
                        } else {
                            s.t("检查更新", "Check Updates")
                        },
                        !checking_update,
                        cx.listener(|this, _, _, cx| {
                            this.check_for_updates(cx);
                        }),
                    )),
            );

        let mut nav = h_flex().items_center().gap(px(6.0)).flex_wrap();
        for (idx, (section, label)) in tabs.into_iter().enumerate() {
            let active = self.active_settings_section == section;
            nav = nav.child(action_button(
                ("settings-tab", idx),
                sp,
                if active {
                    ActionTone::AccentSoft
                } else {
                    ActionTone::Soft
                },
                None,
                label,
                true,
                cx.listener(move |this, _, _, cx| {
                    this.select_settings_section(section, cx);
                }),
            ));
        }

        inner = inner.child(nav);
        bar = bar.child(inner);
        match self.update_status.clone() {
            UpdateStatus::Available(upd) => {
                let msg = if s.is_zh() {
                    format!(
                        "发现新版本 v{}（当前 v{}）",
                        upd.version,
                        env!("CARGO_PKG_VERSION")
                    )
                } else if s.is_ja() {
                    format!(
                        "新しいバージョン v{} が利用可能です（現在 v{}）",
                        upd.version,
                        env!("CARGO_PKG_VERSION")
                    )
                } else {
                    format!(
                        "New version v{} available (current v{})",
                        upd.version,
                        env!("CARGO_PKG_VERSION")
                    )
                };
                let url = upd.url.clone();
                let has_installer = upd.installer_url.is_some();
                let upd_for_dl = upd.clone();
                bar = bar.child(
                    h_flex()
                        .w_full()
                        .max_w(px(920.0))
                        .px(px(14.0))
                        .py(px(8.0))
                        .rounded(px(9.0))
                        .bg(sp.accent_soft)
                        .border(px(0.5))
                        .border_color(sp.accent)
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .flex_wrap()
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(sp.accent_text)
                                .child(msg),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.0))
                                .children(has_installer.then(|| {
                                    pill_button(
                                        "settings-auto-install-update",
                                        sp,
                                        PillTone::Accent,
                                        Some(IconName::Download),
                                        s.t("一键下载并升级", "Download & Upgrade"),
                                        true,
                                        cx.listener(move |this, _, _, cx| {
                                            this.start_update_download(upd_for_dl.clone(), cx);
                                        }),
                                    )
                                }))
                                .child(action_button(
                                    "settings-download-update",
                                    sp,
                                    ActionTone::Soft,
                                    Some(IconName::ExternalLink),
                                    s.t("发布页", "Release Page"),
                                    true,
                                    cx.listener(move |this, _, _, _| {
                                        this.open_external_link(&url);
                                    }),
                                )),
                        ),
                );
            }
            UpdateStatus::Downloading {
                version,
                downloaded_bytes,
                total_bytes,
            } => {
                let ratio = total_bytes
                    .filter(|&t| t > 0)
                    .map(|t| (downloaded_bytes as f32 / t as f32).clamp(0.02, 1.0))
                    .unwrap_or(0.25);
                let got_mb = downloaded_bytes as f64 / (1024.0 * 1024.0);
                let detail = match total_bytes.filter(|&t| t > 0) {
                    Some(t) => {
                        let tot_mb = t as f64 / (1024.0 * 1024.0);
                        let pct = ((downloaded_bytes * 100) / t).min(100);
                        if s.is_zh() {
                            format!("正在下载 v{version} 更新包… {got_mb:.1} / {tot_mb:.1} MB ({pct}%)")
                        } else if s.is_ja() {
                            format!("v{version} をダウンロード中… {got_mb:.1} / {tot_mb:.1} MB ({pct}%)")
                        } else {
                            format!("Downloading v{version}… {got_mb:.1} / {tot_mb:.1} MB ({pct}%)")
                        }
                    }
                    None => {
                        if s.is_zh() {
                            format!("正在下载 v{version} 更新包… {got_mb:.1} MB")
                        } else if s.is_ja() {
                            format!("v{version} をダウンロード中… {got_mb:.1} MB")
                        } else {
                            format!("Downloading v{version}… {got_mb:.1} MB")
                        }
                    }
                };
                bar = bar.child(
                    v_flex()
                        .w_full()
                        .max_w(px(920.0))
                        .px(px(14.0))
                        .py(px(9.0))
                        .rounded(px(9.0))
                        .bg(sp.accent_soft)
                        .border(px(0.5))
                        .border_color(sp.accent)
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(sp.accent_text)
                                .child(detail),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(5.0))
                                .rounded_full()
                                .bg(sp.track_bg)
                                .overflow_hidden()
                                .child(div().h_full().w(relative(ratio)).rounded_full().bg(sp.accent)),
                        ),
                );
            }
            UpdateStatus::Verifying { version } => {
                let detail = if s.is_zh() {
                    format!("正在校验 v{version} 安装包 SHA-256 完整性，校验通过后自动启动安装…")
                } else if s.is_ja() {
                    format!("v{version} インストーラーの SHA-256 を検証中…")
                } else {
                    format!("Verifying SHA-256 checksum for v{version} installer…")
                };
                bar = bar.child(
                    h_flex()
                        .w_full()
                        .max_w(px(920.0))
                        .px(px(14.0))
                        .py(px(8.0))
                        .rounded(px(9.0))
                        .bg(sp.accent_soft)
                        .border(px(0.5))
                        .border_color(sp.accent)
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(sp.accent_text)
                                .child(detail),
                        ),
                );
            }
            UpdateStatus::UpToDate => {
                let msg = if s.is_zh() {
                    format!("当前已是最新版本 (v{})", env!("CARGO_PKG_VERSION"))
                } else if s.is_ja() {
                    format!("最新バージョンです (v{})", env!("CARGO_PKG_VERSION"))
                } else {
                    format!("You are up to date (v{})", env!("CARGO_PKG_VERSION"))
                };
                bar = bar.child(
                    h_flex()
                        .w_full()
                        .max_w(px(920.0))
                        .px(px(14.0))
                        .py(px(8.0))
                        .rounded(px(9.0))
                        .bg(sp.positive_soft)
                        .border(px(0.5))
                        .border_color(sp.positive)
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(sp.positive)
                                .child(msg),
                        )
                        .child(icon_button(
                            "settings-update-dismiss-uptodate",
                            sp,
                            s.t("关闭", "Close"),
                            false,
                            true,
                            24.0,
                            Icon::new(IconName::Close)
                                .size(px(13.0))
                                .text_color(sp.positive),
                            cx.listener(|this, _, _, cx| {
                                this.dismiss_update_notice(cx);
                            }),
                        )),
                );
            }
            UpdateStatus::Error {
                stage,
                message,
                fallback_url,
            } => {
                let prefix = match stage {
                    UpdateErrorStage::Check => s.t("检查更新失败：", "Update check failed: "),
                    UpdateErrorStage::Update => s.t("更新失败：", "Update failed: "),
                };
                let detail = localize_update_error(&message, s);
                bar = bar.child(
                    h_flex()
                        .w_full()
                        .max_w(px(920.0))
                        .px(px(14.0))
                        .py(px(8.0))
                        .rounded(px(9.0))
                        .bg(sp.negative_soft)
                        .border(px(0.5))
                        .border_color(sp.negative)
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .flex_wrap()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.0))
                                .text_color(sp.negative)
                                .child(format!("{prefix}{detail}")),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(action_button(
                                    "settings-update-open-fallback",
                                    sp,
                                    ActionTone::Soft,
                                    Some(IconName::ExternalLink),
                                    s.t("前往发布页", "Open Releases"),
                                    true,
                                    cx.listener(move |this, _, _, _| {
                                        this.open_external_link(&fallback_url);
                                    }),
                                ))
                                .child(icon_button(
                                    "settings-update-dismiss-error",
                                    sp,
                                    s.t("关闭", "Close"),
                                    false,
                                    true,
                                    24.0,
                                    Icon::new(IconName::Close)
                                        .size(px(13.0))
                                        .text_color(sp.negative),
                                    cx.listener(|this, _, _, cx| {
                                        this.dismiss_update_notice(cx);
                                    }),
                                )),
                        ),
                );
            }
            UpdateStatus::Idle | UpdateStatus::Checking | UpdateStatus::ReadyToInstall { .. } => {}
        }
        bar
    }

    pub fn render_active_settings_section(
        &self,
        s: Strings,
        sp: Spectrum,
        inner_w: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let wide = inner_w >= 680.0;
        match self.active_settings_section {
            SettingsSection::Folders => self.render_dir_and_links_card(s, sp, cx),
            SettingsSection::Runtime => self.render_runtime_env_card(s, sp, cx),
            SettingsSection::Engine => self.render_engine_defaults_card(s, sp, wide, cx),
            SettingsSection::Microphone => self.render_vbcable_and_mic_card(s, sp, wide, cx),
            SettingsSection::Hotkeys => self.render_hotkeys_card(s, sp, cx),
            SettingsSection::Appearance => self.render_appearance_and_close_card(s, sp, wide, cx),
        }
    }

    fn render_dir_and_links_card(
        &self,
        s: Strings,
        sp: Spectrum,
        cx: &mut Context<Self>,
    ) -> Div {
        surface_card(sp)
            .gap(px(16.0))
            .child(
                div()
                    .text_size(px(16.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(sp.text_primary)
                    .child(s.t("模型与音效目录", "Model & Sound Folders")),
            )
            // Models dir
            .child(
                v_flex()
                    .gap(px(8.0))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .flex_wrap()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(sp.text_secondary)
                                    .child(if s.is_zh() {
                                        format!("声音模型目录（已发现 {} 个）", self.models.len())
                                    } else if s.is_ja() {
                                        format!("音声モデルフォルダ（{} 件）", self.models.len())
                                    } else {
                                        format!("Voice Models Folder ({} found)", self.models.len())
                                    }),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(action_button(
                                        "rescan-models-settings",
                                        sp,
                                        ActionTone::Soft,
                                        Some(IconName::RefreshCw),
                                        s.t("重新扫描", "Rescan"),
                                        true,
                                        cx.listener(|this, _, window, cx| {
                                            this.rescan_models(window, cx);
                                        }),
                                    ))
                                    .child(action_button(
                                        "open-models-dir-settings",
                                        sp,
                                        ActionTone::Soft,
                                        Some(IconName::FolderOpen),
                                        s.t("打开", "Open"),
                                        true,
                                        cx.listener(|this, _, _, _| {
                                            this.open_models_folder();
                                        }),
                                    ))
                                    .child(action_button(
                                        "pick-models-dir",
                                        sp,
                                        ActionTone::AccentSoft,
                                        None,
                                        s.t("更换目录", "Browse"),
                                        true,
                                        cx.listener(|this, _, window, cx| {
                                            this.pick_models_folder(window, cx);
                                        }),
                                    )),
                            ),
                    )
                    .child({
                        let full_models = self.config.models_dir.clone();
                        let display_models = truncate_display_path(Path::new(&full_models), 3);
                        div()
                            .id("settings-models-path")
                            .w_full()
                            .px(px(12.0))
                            .py(px(8.0))
                            .rounded(px(8.0))
                            .bg(sp.layer_1)
                            .border(px(0.5))
                            .border_color(sp.border_subtle)
                            .overflow_hidden()
                            .text_size(px(12.0))
                            .text_color(sp.text_secondary)
                            .tooltip(move |window, cx| {
                                Tooltip::new(full_models.clone()).build(window, cx)
                            })
                            .child(display_models)
                    })
                    .child(
                        h_flex()
                            .pt(px(2.0))
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(sp.text_muted)
                                    .child(s.t("推荐模型下载：", "Model Repositories:")),
                            )
                            .child(action_button(
                                "link-modelscope",
                                sp,
                                ActionTone::Soft,
                                Some(IconName::ExternalLink),
                                s.t(
                                    "魔搭 ModelScope 模型库（国内直连）",
                                    "ModelScope RVC Collection",
                                ),
                                true,
                                cx.listener(|this, _, _, _| {
                                    this.open_external_link(MODELSCOPE_URL);
                                }),
                            ))
                            .child(action_button(
                                "link-huggingface",
                                sp,
                                ActionTone::Soft,
                                Some(IconName::ExternalLink),
                                s.t("HuggingFace RVC 模型合集", "HuggingFace RVC Models"),
                                true,
                                cx.listener(|this, _, _, _| {
                                    this.open_external_link(HUGGINGFACE_URL);
                                }),
                            )),
                    ),
            )
            .child(hairline(sp))
            // Soundpad dir
            .child(
                v_flex()
                    .gap(px(8.0))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .flex_wrap()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(sp.text_secondary)
                                    .child(if s.is_zh() {
                                        format!("音效板目录（已扫描 {} 个音频文件）", self.sounds.len())
                                    } else if s.is_ja() {
                                        format!("効果音フォルダ（{} 件の音声）", self.sounds.len())
                                    } else {
                                        format!("Soundpad Audio Folder ({} clips)", self.sounds.len())
                                    }),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(action_button(
                                        "rescan-sounds-settings",
                                        sp,
                                        ActionTone::Soft,
                                        Some(IconName::RefreshCw),
                                        s.t("重新扫描", "Rescan"),
                                        true,
                                        cx.listener(|this, _, _, cx| {
                                            this.rescan_sounds(cx);
                                        }),
                                    ))
                                    .child(action_button(
                                        "open-sounds-dir-settings",
                                        sp,
                                        ActionTone::Soft,
                                        Some(IconName::FolderOpen),
                                        s.t("打开", "Open"),
                                        true,
                                        cx.listener(|this, _, _, _| {
                                            this.open_soundpad_folder();
                                        }),
                                    ))
                                    .child(action_button(
                                        "pick-sounds-dir",
                                        sp,
                                        ActionTone::AccentSoft,
                                        None,
                                        s.t("更换目录", "Browse"),
                                        true,
                                        cx.listener(|this, _, _, cx| {
                                            this.pick_soundpad_folder(cx);
                                        }),
                                    )),
                            ),
                    )
                    .child({
                        let full_sounds = self.config.soundpad_dir.clone();
                        let display_sounds = truncate_display_path(Path::new(&full_sounds), 3);
                        div()
                            .id("settings-soundpad-path")
                            .w_full()
                            .px(px(12.0))
                            .py(px(8.0))
                            .rounded(px(8.0))
                            .bg(sp.layer_1)
                            .border(px(0.5))
                            .border_color(sp.border_subtle)
                            .overflow_hidden()
                            .text_size(px(12.0))
                            .text_color(sp.text_secondary)
                            .tooltip(move |window, cx| {
                                Tooltip::new(full_sounds.clone()).build(window, cx)
                            })
                            .child(display_sounds)
                    }),
            )
    }

    fn render_hotkeys_card(
        &self,
        s: Strings,
        sp: Spectrum,
        cx: &mut Context<Self>,
    ) -> Div {
        let capturing_voice = self.hotkey_capture == Some(HotkeyCaptureTarget::ToggleVoice);
        let capturing_stop = self.hotkey_capture == Some(HotkeyCaptureTarget::StopSfx);

        let build_row = |id_prefix: &'static str,
                         title: &'static str,
                         desc: &'static str,
                         current: String,
                         available: bool,
                         capturing: bool,
                         target: HotkeyCaptureTarget,
                         cx: &mut Context<Self>| {
            let empty = current.trim().is_empty();
            h_flex()
                .w_full()
                .p(px(12.0))
                .rounded(px(10.0))
                .bg(sp.layer_1)
                .border(px(0.5))
                .border_color(if capturing {
                    sp.accent
                } else {
                    sp.border_subtle
                })
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .flex_wrap()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(200.0))
                        .gap(px(3.0))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(px(14.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(sp.text_primary)
                                        .child(title),
                                )
                                .children((!empty && !capturing).then(|| {
                                    if available {
                                        kbd_chip(sp, current.clone())
                                    } else {
                                        status_badge(
                                            sp,
                                            StatusTone::Notice,
                                            false,
                                            if s.is_zh() {
                                                format!("{current} 被占用")
                                            } else if s.is_ja() {
                                                format!("{current} 競合")
                                            } else {
                                                format!("{current} In Use")
                                            },
                                        )
                                    }
                                }))
                                .children((empty && !capturing).then(|| {
                                    status_badge(
                                        sp,
                                        StatusTone::Neutral,
                                        false,
                                        s.t("未设置", "Disabled"),
                                    )
                                }))
                                .children(capturing.then(|| {
                                    status_badge(
                                        sp,
                                        StatusTone::Accent,
                                        true,
                                        s.t("请按下新的组合键… (Esc 取消)", "Press new shortcut… (Esc to cancel)"),
                                    )
                                })),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(sp.text_muted)
                                .child(desc),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(6.0))
                        .child(if capturing {
                            action_button(
                                (id_prefix, 1usize),
                                sp,
                                ActionTone::Soft,
                                None,
                                s.t("取消", "Cancel"),
                                true,
                                cx.listener(|this, _, _, cx| this.cancel_hotkey_capture(cx)),
                            )
                            .into_any_element()
                        } else {
                            pill_button(
                                (id_prefix, 0usize),
                                sp,
                                PillTone::Accent,
                                None,
                                s.t("修改", "Change"),
                                false,
                                cx.listener(move |this, _, window, cx| {
                                    this.begin_hotkey_capture(target, window, cx);
                                }),
                            )
                            .into_any_element()
                        })
                        .children((!empty && !capturing).then(|| {
                            action_button(
                                (id_prefix, 2usize),
                                sp,
                                ActionTone::Soft,
                                None,
                                s.t("清除", "Clear"),
                                true,
                                cx.listener(move |this, _, _, cx| {
                                    this.clear_hotkey(target, cx);
                                }),
                            )
                        })),
                )
        };

        let modifier_presets: [(&str, &str); 4] = [
            ("Ctrl+Alt", "Ctrl+Alt+1..9"),
            ("Ctrl+Shift", "Ctrl+Shift+1..9"),
            ("Alt+Shift", "Alt+Shift+1..9"),
            ("", s.t("关闭", "Disabled")),
        ];
        let conflicted_slots: Vec<String> = (0..9)
            .filter_map(|slot| {
                self.config.soundpad_hotkeys[slot].as_ref()?;
                if self.hotkeys.sound_available[slot] {
                    None
                } else {
                    self.config.hotkeys.soundpad_slot_label(slot)
                }
            })
            .collect();

        let mut mod_row = h_flex().items_center().gap(px(6.0)).flex_wrap();
        for (idx, (val, label)) in modifier_presets.into_iter().enumerate() {
            let active = self.config.hotkeys.soundpad_modifier.eq_ignore_ascii_case(val);
            let val_owned = val.to_string();
            mod_row = mod_row.child(action_button(
                ("hotkey-sfx-mod", idx),
                sp,
                if active {
                    ActionTone::Selected
                } else {
                    ActionTone::Soft
                },
                None,
                label,
                true,
                cx.listener(move |this, _, _, cx| {
                    this.set_soundpad_hotkey_modifier(val_owned.clone(), cx);
                }),
            ));
        }

        let slot_conflict_note = (!conflicted_slots.is_empty()).then(|| {
            let joined = conflicted_slots.join("、");
            div()
                .text_size(px(12.0))
                .text_color(sp.notice)
                .child(if s.is_zh() {
                    format!("以下音效槽位快捷键当前被占用：{joined}，建议切换其他前缀。")
                } else if s.is_ja() {
                    format!("次の効果音スロットのショートカットが競合しています：{joined}。別の修飾キーに変更してください。")
                } else {
                    format!("These Soundpad slot shortcuts are currently in use: {}. Try another modifier.", conflicted_slots.join(", "))
                })
        });

        let voice_row = build_row(
            "hotkey-voice",
            s.t("开启 / 关闭实时变声", "Toggle Voice Changer"),
            s.t(
                "全局快捷键，在游戏全屏或最小化到托盘时均可生效。",
                "Global shortcut that works in fullscreen games and from the tray.",
            ),
            self.config.hotkeys.toggle_voice.clone(),
            self.hotkeys.voice_available,
            capturing_voice,
            HotkeyCaptureTarget::ToggleVoice,
            cx,
        );
        let stop_row = build_row(
            "hotkey-stop",
            s.t("停止播放音效", "Stop Soundpad Playback"),
            s.t(
                "立即停止当前正在播放的本地音效或应用音源。",
                "Immediately stops any playing Soundpad clip or app audio.",
            ),
            self.config.hotkeys.stop_sfx.clone(),
            self.hotkeys.stop_available,
            capturing_stop,
            HotkeyCaptureTarget::StopSfx,
            cx,
        );

        surface_card(sp)
            .track_focus(&self.hotkey_capture_focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if this.hotkey_capture.is_some() {
                    cx.stop_propagation();
                    this.handle_hotkey_capture_keystroke(&event.keystroke, cx);
                }
            }))
            .gap(px(14.0))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_size(px(16.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(sp.text_primary)
                            .child(s.t("全局快捷键", "Global Shortcuts")),
                    )
                    .child(action_button(
                        "btn-reset-hotkeys",
                        sp,
                        ActionTone::Soft,
                        Some(IconName::RotateCcw),
                        s.t("恢复默认", "Reset Defaults"),
                        true,
                        cx.listener(|this, _, _, cx| this.reset_hotkeys(cx)),
                    )),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(sp.text_secondary)
                    .child(s.t(
                        "点击「修改」后直接按下你想设置的组合键（支持 Ctrl/Alt/Shift + 键位，或 F1–F12 功能键），修改后立即生效。",
                        "Click Change and press any key combo (Ctrl/Alt/Shift + key, or F1–F12). Changes apply immediately.",
                    )),
            )
            .child(voice_row)
            .child(stop_row)
            .child(hairline(sp))
            .child(
                v_flex()
                    .w_full()
                    .p(px(12.0))
                    .rounded(px(10.0))
                    .bg(sp.layer_1)
                    .border(px(0.5))
                    .border_color(sp.border_subtle)
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(sp.text_primary)
                            .child(s.t("音效板 1–9 快捷播放前缀", "Soundpad Slots 1–9 Modifier")),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(sp.text_muted)
                            .child(s.t(
                                "选择前缀后，按「前缀 + 数字 1~9」即可快速播放对应槽位音效。",
                                "Press the selected modifier + 1..9 anywhere to trigger the first 9 clips.",
                            )),
                    )
                    .child(mod_row)
                    .children(slot_conflict_note),
            )
    }
}
