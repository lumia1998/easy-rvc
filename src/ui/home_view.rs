use crate::i18n::Strings;
use crate::runtime_setup::SetupPhase;
use crate::scanner::VoiceModel;
use crate::ui::app_view::{EasyRvcApp, SettingsSection};
use crate::ui::spectrum::{
    ActionTone, PillTone, Spectrum, StatusTone, action_button, icon_button, pill_button,
    radio_semantics, status_badge,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::{
    Context, ExternalPaths, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    ParentElement, StatefulInteractiveElement, Styled, div, px,
};
use std::collections::BTreeSet;

const ROOT_CATEGORY_KEY: &str = "__root__";
const FAVORITES_CATEGORY_KEY: &str = "__favorites__";
const MODELSCOPE_URL: &str =
    "https://modelscope.cn/models/aihobbyist/RVC_Model_Collection/files";
const HUGGINGFACE_URL: &str =
    "https://huggingface.co/chaye741/RVC-Voice-Models/tree/main";

impl EasyRvcApp {
    pub fn render_home_tab(
        &self,
        s: Strings,
        sp: Spectrum,
        content_w: f32,
        content_h: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if self.models.is_empty() {
            return self.render_model_library_pane(s, sp, content_w, false, cx).into_any_element();
        }
        let dual_pane = content_w >= 740.0;

        if dual_pane {
            let inspector_w = (content_w * 0.34).clamp(312.0, 412.0);
            let library_w = (content_w - inspector_w).max(360.0);

            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(self.render_model_library_pane(s, sp, library_w, false, cx))
                .child(self.render_inspector_pane(s, sp, inspector_w, cx))
                .into_any_element()
        } else {
            let library_h = (content_h * 0.48).clamp(240.0, 440.0);

            div()
                .id("home-compact-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scrollbar()
                .child(
                    v_flex()
                        .w_full()
                        .p(px(16.0))
                        .gap(px(14.0))
                        .child(
                            div()
                                .rounded(px(12.0))
                                .bg(sp.layer_2)
                                .border(px(0.5))
                                .border_color(sp.border_subtle)
                                .p(px(16.0))
                                .child(self.render_master_block(s, sp, cx)),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(library_h))
                                .rounded(px(12.0))
                                .bg(sp.layer_2)
                                .border(px(0.5))
                                .border_color(sp.border_subtle)
                                .overflow_hidden()
                                .child(self.render_model_library_pane(
                                    s,
                                    sp,
                                    content_w - 32.0,
                                    true,
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .rounded(px(12.0))
                                .bg(sp.layer_2)
                                .border(px(0.5))
                                .border_color(sp.border_subtle)
                                .p(px(16.0))
                                .child(self.render_pitch_block(s, sp, cx)),
                        )
                        .child(
                            div()
                                .rounded(px(12.0))
                                .bg(sp.layer_2)
                                .border(px(0.5))
                                .border_color(sp.border_subtle)
                                .p(px(16.0))
                                .child(self.render_noise_block(s, sp, cx)),
                        ),
                )
                .into_any_element()
        }
    }

    fn render_model_library_pane(
        &self,
        s: Strings,
        sp: Spectrum,
        pane_w: f32,
        compact_card: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected_path = self.config.selected_model_path.clone().unwrap_or_default();

        // Collect unique top-level folder categories from scanned models
        let mut categories = BTreeSet::new();
        let mut has_root = false;
        for m in &self.models {
            if let Some(cat) = m.category() {
                categories.insert(cat.to_string());
            } else {
                has_root = true;
            }
        }
        let has_favorites = self
            .models
            .iter()
            .any(|m| self.config.is_favorite_model(&m.pth_path.to_string_lossy()));
        let show_categories = !categories.is_empty() || has_favorites;

        let query = self.model_search_query.trim().to_lowercase();
        let active_cat = self.selected_model_category.as_deref();

        let mut filtered_models: Vec<(usize, &VoiceModel)> = self
            .models
            .iter()
            .enumerate()
            .filter(|(_, m)| {
                let cat_ok = match active_cat {
                    None => true,
                    Some(FAVORITES_CATEGORY_KEY) => {
                        self.config.is_favorite_model(&m.pth_path.to_string_lossy())
                    }
                    Some(ROOT_CATEGORY_KEY) => m.category().is_none(),
                    Some(target) => m.category() == Some(target),
                };
                if !cat_ok {
                    return false;
                }
                query.is_empty() || m.display_name.to_lowercase().contains(&query)
            })
            .collect();
        // Keep favorited voices pinned to the top while preserving original scan order within each group.
        filtered_models.sort_by_key(|(_, m)| !self.config.is_favorite_model(&m.pth_path.to_string_lossy()));

        let pad_x = if compact_card { 14.0 } else { 22.0 };
        let pad_top = if compact_card { 14.0 } else { 18.0 };
        let inner_w = (pane_w - pad_x * 2.0).max(260.0);
        let grid_cols: usize = if inner_w >= 820.0 {
            3
        } else if inner_w >= 470.0 {
            2
        } else {
            1
        };

        // Top header bar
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
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(if compact_card { 16.0 } else { 20.0 }))
                            .font_weight(FontWeight::BOLD)
                            .text_color(sp.text_primary)
                            .child(s.t("声音模型库", "Voice Models")),
                    )
                    .child(status_badge(
                        sp,
                        StatusTone::Neutral,
                        false,
                        if filtered_models.len() == self.models.len() {
                            if s.is_zh() {
                                format!("{} 个模型", self.models.len())
                            } else if s.is_ja() {
                                format!("{} 件", self.models.len())
                            } else {
                                format!("{} models", self.models.len())
                            }
                        } else if s.is_zh() || s.is_ja() {
                            format!("{} / {}", filtered_models.len(), self.models.len())
                        } else {
                            format!("{} of {}", filtered_models.len(), self.models.len())
                        },
                    )),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(6.0))
                    // Grid / List view switcher (hidden when library is empty)
                    .children((!self.models.is_empty()).then(|| {
                        h_flex()
                            .p(px(2.0))
                            .rounded(px(8.0))
                            .bg(sp.control_bg)
                            .gap(px(2.0))
                            .child(icon_button(
                                "view-mode-grid",
                                sp,
                                s.t("网格视图", "Grid View"),
                                self.model_grid_view,
                                true,
                                24.0,
                                Icon::new(IconName::LayoutGrid).size(px(13.0)).text_color(
                                    if self.model_grid_view {
                                        sp.inverse_fg
                                    } else {
                                        sp.text_secondary
                                    },
                                ),
                                cx.listener(|this, _, _, cx| {
                                    this.model_grid_view = true;
                                    cx.notify();
                                }),
                            ))
                            .child(icon_button(
                                "view-mode-list",
                                sp,
                                s.t("列表视图", "List View"),
                                !self.model_grid_view,
                                true,
                                24.0,
                                Icon::new(IconName::List).size(px(13.0)).text_color(
                                    if !self.model_grid_view {
                                        sp.inverse_fg
                                    } else {
                                        sp.text_secondary
                                    },
                                ),
                                cx.listener(|this, _, _, cx| {
                                    this.model_grid_view = false;
                                    cx.notify();
                                }),
                            ))
                    }))
                    .child({
                        let downloading = self.preset_model_download.is_some();
                        let mut btn = action_button(
                            "home-download-preset-models",
                            sp,
                            ActionTone::Soft,
                            Some(IconName::Download),
                            if downloading {
                                self.preset_model_download_label()
                            } else {
                                s.t("内置模型", "Built-in Models").to_string()
                            },
                            true,
                            cx.listener(move |this, _, window, cx| {
                                if !downloading {
                                    this.download_preset_models(window, cx);
                                }
                            }),
                        );
                        if downloading {
                            btn = btn.opacity(0.55).cursor_default();
                        }
                        btn
                    })
                    .child(action_button(
                        "home-import-models",
                        sp,
                        ActionTone::Soft,
                        Some(IconName::Plus),
                        s.t("导入模型", "Import"),
                        true,
                        cx.listener(|this, _, window, cx| {
                            this.open_import_models_dialog(window, cx);
                        }),
                    ))
                    .child(action_button(
                        "home-open-models-dir",
                        sp,
                        ActionTone::Soft,
                        Some(IconName::FolderOpen),
                        s.t("打开目录", "Open Folder"),
                        true,
                        cx.listener(|this, _, _, _| {
                            this.open_models_folder();
                        }),
                    ))
                    .child(action_button(
                        "home-rescan-models",
                        sp,
                        ActionTone::Soft,
                        Some(IconName::RefreshCw),
                        s.t("刷新", "Refresh"),
                        true,
                        cx.listener(|this, _, window, cx| {
                            this.rescan_models(window, cx);
                        }),
                    )),
            );

        // Show left-pane setup reminder when stacked (compact), library is empty (no inspector pane),
        // actively installing, dependencies are missing, or GPU is unsupported.
        let setup_reminder = (!self.checking_local_runtime()
            && (!self.runtime_ready || !self.audio_env.has_vbcable())
            && (compact_card
                || self.models.is_empty()
                || self.runtime_setup.phase.is_installing()
                || (!self.runtime_ready
                    && matches!(
                        self.runtime_setup.phase,
                        SetupPhase::NeedsInstall | SetupPhase::Failed | SetupPhase::Cancelled
                    ))
                || (!self.runtime_ready && self.gpu_plan.recommended.is_none())))
        .then(|| {
            let installing = self.runtime_setup.phase.is_installing();
            let unsupported_gpu = !self.runtime_ready && self.gpu_plan.recommended.is_none();
            let (tone, badge_text, desc_text, btn_label, target_section) = if installing {
                (
                    StatusTone::Accent,
                    s.t("安装中", "Installing"),
                    s.t(
                        "正在安装显卡推理依赖，安装完成后即可开启实时变声。",
                        "Installing GPU inference dependencies. Voice changing unlocks once finished.",
                    ),
                    s.t("查看进度", "View Progress"),
                    SettingsSection::Runtime,
                )
            } else if unsupported_gpu {
                (
                    StatusTone::Notice,
                    s.t("显卡不支持", "Unsupported GPU"),
                    s.t(
                        "未检测到受支持的 NVIDIA / AMD 独立显卡，无法开启实时变声；本地音效板试听仍可正常使用。",
                        "No supported NVIDIA/AMD GPU detected for realtime RVC. Local Soundpad preview still works.",
                    ),
                    s.t("查看硬件要求", "View Details"),
                    SettingsSection::Runtime,
                )
            } else if !self.runtime_ready {
                (
                    StatusTone::Notice,
                    s.t("未检测到依赖", "Deps Missing"),
                    s.t(
                        "未找到本地 CUDA / ROCm PyTorch 环境，请先安装推理依赖后再开启实时变声。",
                        "No local CUDA / ROCm PyTorch runtime found. Install dependencies before starting.",
                    ),
                    s.t("安装依赖", "Install Dependencies"),
                    SettingsSection::Runtime,
                )
            } else {
                (
                    StatusTone::Notice,
                    s.t("缺少 VB-CABLE", "VB-CABLE Missing"),
                    s.t(
                        "尚未安装虚拟麦克风驱动（VB-CABLE），无法将变声后的声音输出到虚拟麦克风。",
                        "VB-CABLE is not installed yet, so voice cannot be routed to the virtual microphone.",
                    ),
                    s.t("安装 VB-CABLE", "Install VB-CABLE"),
                    SettingsSection::Microphone,
                )
            };

            h_flex()
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(10.0))
                .bg(sp.layer_2)
                .border(px(0.5))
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
                        .child(status_badge(sp, tone, true, badge_text))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.0))
                                .text_color(sp.text_secondary)
                                .child(desc_text),
                        ),
                )
                .child(action_button(
                    "home-setup-reminder-btn",
                    sp,
                    ActionTone::Soft,
                    Some(IconName::ArrowRight),
                    btn_label,
                    true,
                    cx.listener(move |this, _, _, cx| {
                        this.open_settings_section(target_section, cx);
                    }),
                ))
        });

        // Search input + category filter chips
        let search_bar = (!self.models.is_empty()).then(|| {
            v_flex()
                .w_full()
                .gap(px(10.0))
                .child(
                    Input::new(&self.model_search_input)
                        .small()
                        .cleanable(true)
                        .prefix(
                            Icon::new(IconName::Search)
                                .size(px(14.0))
                                .text_color(sp.text_muted),
                        ),
                )
                .children(show_categories.then(|| {
                    let mut chips = div().flex().flex_wrap().items_center().gap(px(6.0));
                    let all_selected = active_cat.is_none();
                    chips = chips.child(action_button(
                        "cat-filter-all",
                        sp,
                        if all_selected {
                            ActionTone::Selected
                        } else {
                            ActionTone::Soft
                        },
                        None,
                        s.t("全部", "All"),
                        true,
                        cx.listener(|this, _, _, cx| {
                            this.selected_model_category = None;
                            cx.notify();
                        }),
                    ));

                    if has_favorites {
                        let fav_active = active_cat == Some(FAVORITES_CATEGORY_KEY);
                        chips = chips.child(action_button(
                            "cat-filter-favorites",
                            sp,
                            if fav_active {
                                ActionTone::Selected
                            } else {
                                ActionTone::Soft
                            },
                            Some(IconName::StarFill),
                            s.t("收藏", "Favorites"),
                            true,
                            cx.listener(|this, _, _, cx| {
                                this.selected_model_category =
                                    Some(FAVORITES_CATEGORY_KEY.to_string());
                                cx.notify();
                            }),
                        ));
                    }

                    for (ci, cat) in categories.iter().enumerate() {
                        let is_active = active_cat == Some(cat.as_str());
                        let cat_owned = cat.clone();
                        chips = chips.child(action_button(
                            ("cat-filter", ci),
                            sp,
                            if is_active {
                                ActionTone::Selected
                            } else {
                                ActionTone::Soft
                            },
                            None,
                            cat.clone(),
                            true,
                            cx.listener(move |this, _, _, cx| {
                                this.selected_model_category = Some(cat_owned.clone());
                                cx.notify();
                            }),
                        ));
                    }

                    if has_root {
                        let root_active = active_cat == Some(ROOT_CATEGORY_KEY);
                        chips = chips.child(action_button(
                            "cat-filter-root",
                            sp,
                            if root_active {
                                ActionTone::Selected
                            } else {
                                ActionTone::Soft
                            },
                            None,
                            s.t("根目录", "Root"),
                            true,
                            cx.listener(|this, _, _, cx| {
                                this.selected_model_category = Some(ROOT_CATEGORY_KEY.to_string());
                                cx.notify();
                            }),
                        ));
                    }

                    chips
                }))
        });

        // Scrollable full-height model list / adaptive grid
        let body = if self.models.is_empty() {
            v_flex()
                .flex_1()
                .w_full()
                .px(px(pad_x))
                .items_center()
                .justify_center()
                .gap(px(12.0))
                .py(px(32.0))
                .child(
                    div()
                        .size(px(48.0))
                        .rounded(px(14.0))
                        .bg(sp.control_bg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(IconName::AudioWaveform)
                                .size(px(22.0))
                                .text_color(sp.text_muted),
                        ),
                )
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(sp.text_primary)
                        .child(s.t("还没有声音模型", "No Voice Models Yet")),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(sp.text_muted)
                        .child(s.t(
                            "直接将 .pth / .zip 模型包拖到此窗口，或点击下方按钮导入 / 下载模型。",
                            "Drag & drop .pth / .zip model files onto this window, or click below to import or download.",
                        )),
                )
                .child(
                    h_flex().gap(px(8.0)).flex_wrap().justify_center()
                        .child(pill_button(
                            "home-empty-import-models", sp, PillTone::Accent, Some(IconName::Plus),
                            s.t("导入模型 (.pth / .zip)", "Import Models (.pth / .zip)"), false,
                            cx.listener(|this, _, window, cx| this.open_import_models_dialog(window, cx)),
                        ))
                        .child({
                            let downloading = self.preset_model_download.is_some();
                            let mut btn = action_button(
                                "home-empty-download-preset-models", sp, ActionTone::Soft, Some(IconName::Download),
                                if downloading {
                                    self.preset_model_download_label()
                                } else {
                                    s.t("下载内置测试模型（曼波 / 牢大）", "Download Built-in Test Models (Manbo / Laoda)").to_string()
                                },
                                false,
                                cx.listener(move |this, _, window, cx| {
                                    if !downloading {
                                        this.download_preset_models(window, cx);
                                    }
                                }),
                            );
                            if downloading {
                                btn = btn.opacity(0.55).cursor_default();
                            }
                            btn
                        })
                        .child(action_button(
                            "home-link-modelscope", sp, ActionTone::Soft, Some(IconName::ExternalLink),
                            s.t("获取首个音色（魔搭国内直连）", "Get First Voice (ModelScope)"), false,
                            cx.listener(|this, _, _, _| this.open_external_link(MODELSCOPE_URL)),
                        ))
                        .child(action_button(
                            "home-link-huggingface", sp, ActionTone::Soft, Some(IconName::ExternalLink),
                            s.t("HuggingFace 模型库", "HuggingFace Models"), false,
                            cx.listener(|this, _, _, _| this.open_external_link(HUGGINGFACE_URL)),
                        ))
                        .child(action_button(
                            "home-open-models-empty", sp, ActionTone::Soft, Some(IconName::FolderOpen),
                            s.t("打开模型目录", "Open Models Folder"), false,
                            cx.listener(|this, _, _, _| this.open_models_folder()),
                        ))
                        .child(action_button(
                            "home-pick-models-folder", sp, ActionTone::Soft, Some(IconName::FolderOpen),
                            s.t("更换目录", "Choose Folder"), false,
                            cx.listener(|this, _, window, cx| this.pick_models_folder(window, cx)),
                        ))
                        .child(action_button(
                            "home-empty-mic-test", sp,
                            if self.mic_test_snap.active { ActionTone::Selected } else { ActionTone::Soft },
                            Some(IconName::Mic),
                            if self.mic_test_snap.active {
                                s.t("停止试麦", "Stop Mic Test")
                            } else {
                                s.t("本机试麦（回放原声）", "Test Mic (Raw Voice)")
                            },
                            false,
                            cx.listener(|this, _, _, cx| this.toggle_mic_test(cx)),
                        )),
                )
                .into_any_element()
        } else if filtered_models.is_empty() {
            v_flex()
                .flex_1()
                .w_full()
                .px(px(pad_x))
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .py(px(32.0))
                .child(
                    div()
                        .text_size(px(14.0))
                        .text_color(sp.text_muted)
                        .child(s.t("没有找到匹配的声音模型", "No matching voice models")),
                )
                .children(active_cat.is_some().then(|| {
                    action_button(
                        "clear-cat-filter",
                        sp,
                        ActionTone::Soft,
                        None,
                        s.t("查看全部分类", "Show All Categories"),
                        true,
                        cx.listener(|this, _, _, cx| {
                            this.selected_model_category = None;
                            cx.notify();
                        }),
                    )
                }))
                .into_any_element()
        } else if self.model_grid_view {
            let mut rows = v_flex()
                .w_full()
                .px(px(pad_x))
                .gap(px(10.0))
                .pb(px(18.0));

            for chunk in filtered_models.chunks(grid_cols) {
                let mut row = h_flex().w_full().gap(px(10.0));
                for &(idx, m) in chunk {
                    row = row.child(self.render_model_card(idx, m, &selected_path, s, sp, cx));
                }
                for _ in chunk.len()..grid_cols {
                    row = row.child(div().flex_1().min_w_0());
                }
                rows = rows.child(row);
            }

            div()
                .id("model-library-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scrollbar()
                .child(rows)
                .into_any_element()
        } else {
            let rows = v_flex()
                .w_full()
                .px(px(pad_x))
                .gap(px(4.0))
                .pb(px(18.0))
                .children(filtered_models.into_iter().map(|(idx, m)| {
                    self.render_model_row(idx, m, &selected_path, s, sp, cx)
                }));

            div()
                .id("model-library-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scrollbar()
                .child(rows)
                .into_any_element()
        };

        v_flex()
            .id("model-library-drop-zone")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .pt(px(pad_top))
            .gap(px(12.0))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.import_model_paths(paths.paths().to_vec(), window, cx);
            }))
            .child(
                v_flex()
                    .w_full()
                    .px(px(pad_x))
                    .gap(px(12.0))
                    .child(header)
                    .children(setup_reminder)
                    .children(search_bar),
            )
            .child(body)
    }

    fn render_model_card(
        &self,
        idx: usize,
        m: &VoiceModel,
        selected_path: &str,
        s: Strings,
        sp: Spectrum,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let pth_str = m.pth_path.to_string_lossy().to_string();
        let is_selected = pth_str == selected_path;
        let is_fav = self.config.is_favorite_model(&pth_str);
        let saved_pitch = self.config.pitch_for_model(Some(&pth_str));
        let pitch_str = if saved_pitch > 0 {
            format!("+{saved_pitch} st")
        } else {
            format!("{saved_pitch} st")
        };
        let has_index = m.index_path.is_some();
        let folder = m
            .folder_path()
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| s.t("根目录", "Root").to_string());

        let bg = if is_selected {
            sp.accent_soft
        } else {
            sp.layer_2
        };
        let hover_bg = if is_selected {
            sp.accent_soft_hover
        } else {
            sp.layer_2_hover
        };

        let pth_click = pth_str.clone();
        let pth_fav = pth_str.clone();
        let pth_key = pth_str;
        let mut card = v_flex()
            .id(("model-card", idx))
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .p(px(12.0))
            .rounded(px(11.0))
            .bg(bg)
            .cursor_pointer()
            .gap(px(10.0))
            .hover(move |st| st.bg(hover_bg))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_model(pth_click.clone(), window, cx);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    this.select_model(pth_key.clone(), window, cx);
                }
            }));

        card = if is_selected {
            card.border(px(0.5)).border_color(sp.accent)
        } else {
            card.border(px(0.5)).border_color(sp.border_subtle)
        };

        radio_semantics(card, sp, m.display_name.clone(), is_selected)
            .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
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
                                .bg(if is_selected {
                                    sp.accent
                                } else {
                                    sp.control_bg
                                })
                                .child(
                                    Icon::new(if is_selected {
                                        IconName::Check
                                    } else {
                                        IconName::AudioWaveform
                                    })
                                    .size(px(14.0))
                                    .text_color(if is_selected {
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
                                .text_color(if is_selected {
                                    sp.accent_text
                                } else {
                                    sp.text_primary
                                })
                                .child(m.short_name().to_string()),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .id(("model-card-fav", idx))
                                .size(px(22.0))
                                .rounded(px(6.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(|st| st.bg(sp.control_bg))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_favorite_model(pth_fav.clone(), cx);
                                }))
                                .child(
                                    Icon::new(if is_fav {
                                        IconName::StarFill
                                    } else {
                                        IconName::Star
                                    })
                                    .size(px(12.5))
                                    .text_color(if is_fav {
                                        sp.notice
                                    } else {
                                        sp.text_muted
                                    }),
                                ),
                        )
                        .child(
                            div()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(6.0))
                                .flex_shrink_0()
                                .bg(if is_selected {
                                    sp.layer_2
                                } else {
                                    sp.control_bg
                                })
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_selected {
                                    sp.accent_text
                                } else {
                                    sp.text_secondary
                                })
                                .child(pitch_str),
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
                        .text_color(if is_selected {
                            sp.text_secondary
                        } else {
                            sp.text_muted
                        })
                        .child(folder),
                )
                .children(has_index.then(|| {
                    div()
                        .px(px(5.5))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .flex_shrink_0()
                        .bg(if is_selected {
                            sp.layer_2
                        } else {
                            sp.control_bg
                        })
                        .border(px(0.5))
                        .border_color(if is_selected {
                            sp.border_subtle
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if is_selected {
                            sp.text_secondary
                        } else {
                            sp.text_muted
                        })
                        .child("IDX")
                })),
        )
    }

    fn render_model_row(
        &self,
        idx: usize,
        m: &VoiceModel,
        selected_path: &str,
        s: Strings,
        sp: Spectrum,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let pth_str = m.pth_path.to_string_lossy().to_string();
        let is_selected = pth_str == selected_path;
        let is_fav = self.config.is_favorite_model(&pth_str);
        let saved_pitch = self.config.pitch_for_model(Some(&pth_str));
        let pitch_str = if saved_pitch > 0 {
            format!("+{saved_pitch} st")
        } else {
            format!("{saved_pitch} st")
        };
        let folder = m
            .folder_path()
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| s.t("根目录", "Root").to_string());

        let bg = if is_selected {
            sp.accent_soft
        } else {
            sp.layer_2
        };
        let hover_bg = if is_selected {
            sp.accent_soft_hover
        } else {
            sp.layer_2_hover
        };

        let pth_click = pth_str.clone();
        let pth_fav = pth_str.clone();
        let pth_key = pth_str;
        let mut row = h_flex()
            .id(("model-row", idx))
            .w_full()
            .h(px(42.0))
            .overflow_hidden()
            .px(px(12.0))
            .rounded(px(9.0))
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .bg(bg)
            .cursor_pointer()
            .hover(move |st| st.bg(hover_bg))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_model(pth_click.clone(), window, cx);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    this.select_model(pth_key.clone(), window, cx);
                }
            }));

        row = if is_selected {
            row.border(px(0.5)).border_color(sp.accent)
        } else {
            row.border(px(0.5)).border_color(sp.border_subtle)
        };

        radio_semantics(row, sp, m.display_name.clone(), is_selected)
            .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .size(px(18.0))
                        .rounded_full()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(if is_selected {
                            sp.accent
                        } else {
                            sp.control_bg
                        })
                        .children(is_selected.then(|| {
                            Icon::new(IconName::Check)
                                .size(px(11.0))
                                .text_color(sp.on_accent)
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(14.0))
                        .font_weight(if is_selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if is_selected {
                            sp.accent_text
                        } else {
                            sp.text_primary
                        })
                        .child(m.short_name().to_string()),
                )
                .child(
                    div()
                        .max_w(px(220.0))
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.0))
                        .text_color(if is_selected {
                            sp.text_secondary
                        } else {
                            sp.text_muted
                        })
                        .child(folder),
                ),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id(("model-row-fav", idx))
                        .size(px(24.0))
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|st| st.bg(sp.control_bg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_favorite_model(pth_fav.clone(), cx);
                        }))
                        .child(
                            Icon::new(if is_fav {
                                IconName::StarFill
                            } else {
                                IconName::Star
                            })
                            .size(px(13.0))
                            .text_color(if is_fav {
                                sp.notice
                            } else {
                                sp.text_muted
                            }),
                        ),
                )
                .children(m.index_path.is_some().then(|| {
                    div()
                        .px(px(5.5))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .bg(if is_selected {
                            sp.layer_2
                        } else {
                            sp.control_bg
                        })
                        .border(px(0.5))
                        .border_color(if is_selected {
                            sp.border_subtle
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .text_size(px(12.0))
                        .text_color(if is_selected {
                            sp.text_secondary
                        } else {
                            sp.text_muted
                        })
                        .child("IDX")
                }))
                .child(
                    div()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .bg(if is_selected {
                            sp.layer_2
                        } else {
                            sp.control_bg
                        })
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if is_selected {
                            sp.accent_text
                        } else {
                            sp.text_secondary
                        })
                        .child(pitch_str),
                ),
        )
    }
}
