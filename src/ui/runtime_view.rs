use crate::config::DownloadMirror;
use crate::i18n::Strings;
use crate::runtime_setup::{summarize_runtime_error, SetupPhase};
use crate::ui::app_view::EasyRvcApp;
use crate::ui::spectrum::{
    action_button, hairline, pill_button, status_badge, surface_card, ActionTone, PillTone,
    Spectrum, StatusTone,
};
use crate::ui::state::truncate_display_path;
use gpui_kit::assets::IconName;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, px, relative, Context, Div, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled,
};

impl EasyRvcApp {
    fn render_download_mirror_row(
        &self,
        slot: usize,
        s: Strings,
        sp: Spectrum,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current = self.config.download_mirror;
        let busy = self.runtime_setup.phase.is_busy();
        let china_active = current.use_china_mirrors();
        let hint = if china_active {
            s.t(
                "已启用国内加速源（南大 PyTorch / 阿里云 PyPI / HF-Mirror），失败自动回退官方源",
                "China mirrors active (NJU PyTorch / Aliyun PyPI / HF-Mirror) with automatic official fallback",
            )
        } else {
            s.t(
                "使用官方源下载，网络异常时自动回退备用镜像",
                "Using official sources with automatic mirror fallback",
            )
        };

        v_flex()
            .w_full()
            .gap(px(6.0))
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
                            .text_color(sp.text_secondary)
                            .child(s.t("依赖与模型下载源", "Download mirror")),
                    )
                    .child(h_flex().items_center().gap(px(4.0)).children(
                        DownloadMirror::ALL.into_iter().enumerate().map(|(i, option)| {
                            let selected = option == current;
                            pill_button(
                                ("runtime-mirror", slot * 10 + i),
                                sp,
                                if selected {
                                    PillTone::Accent
                                } else {
                                    PillTone::Secondary
                                },
                                None,
                                option.label(s),
                                selected,
                                cx.listener(move |this, _, _, cx| {
                                    if !busy {
                                        this.set_download_mirror(option, cx);
                                    }
                                }),
                            )
                        }),
                    )),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(sp.text_muted)
                    .child(hint),
            )
    }

    fn render_runtime_location(
        &self,
        slot: usize,
        s: Strings,
        sp: Spectrum,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let needed = self
            .gpu_plan
            .recommended
            .map(|b| b.required_gib())
            .unwrap_or(10);
        let space = match (s.lang, self.runtime_free_gib) {
            (crate::i18n::ActiveLang::ZhCn, Some(free)) => {
                format!("可用 {free} GiB / 建议预留 {needed} GiB")
            }
            (crate::i18n::ActiveLang::JaJp, Some(free)) => {
                format!("空き {free} GiB / 推奨 {needed} GiB")
            }
            (crate::i18n::ActiveLang::EnUs, Some(free)) => {
                format!("{free} GiB free / {needed} GiB recommended")
            }
            (crate::i18n::ActiveLang::ZhCn, None) => format!("建议预留 {needed} GiB"),
            (crate::i18n::ActiveLang::JaJp, None) => format!("推奨空き容量 {needed} GiB"),
            (crate::i18n::ActiveLang::EnUs, None) => format!("{needed} GiB recommended"),
        };
        let full_path = self.runtime_root.display().to_string();
        let display_path = truncate_display_path(&self.runtime_root, 2);

        v_flex()
            .gap(px(5.0))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(sp.text_secondary)
                            .child(s.t("依赖安装位置", "Runtime storage")),
                    )
                    .children((!self.runtime_setup.phase.is_busy()).then(|| {
                        action_button(
                            ("runtime-choose-folder", slot),
                            sp,
                            ActionTone::Soft,
                            None,
                            s.t("更改", "Change"),
                            true,
                            cx.listener(|this, _, _, cx| this.pick_runtime_folder(cx)),
                        )
                    })),
            )
            .child(
                div()
                    .id(("runtime-path-display", slot))
                    .w_full()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(7.0))
                    .bg(sp.control_bg)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_start()
                    .text_size(px(12.0))
                    .text_color(sp.text_primary)
                    .tooltip(move |window, cx| Tooltip::new(full_path.clone()).build(window, cx))
                    .child(display_path),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(sp.text_muted)
                    .child(space),
            )
    }

    pub(super) fn render_runtime_activity(
        &self,
        slot: usize,
        header_title: Option<&'static str>,
        s: Strings,
        sp: Spectrum,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let phase = self.runtime_setup.phase;
        let probing = phase.is_probing();
        let installing = phase.is_installing();
        let needs_install = !self.runtime_ready && phase == SetupPhase::NeedsInstall;
        let can_install = !self.runtime_ready
            && self.gpu_plan.recommended.is_some()
            && matches!(
                phase,
                SetupPhase::NeedsInstall | SetupPhase::Failed | SetupPhase::Cancelled | SetupPhase::Idle
            );
        let can_rescan = !self.runtime_ready && !phase.is_busy();
        let can_pick = self.can_pick_runtime_python();
        let show_candidates = (probing || needs_install) && !self.runtime_setup.candidates.is_empty();

        let (tone, status) = if self.runtime_ready {
            (StatusTone::Positive, s.t("已就绪", "Ready"))
        } else if phase == SetupPhase::CheckingLocal {
            (StatusTone::Accent, s.t("检测常见目录", "Checking Local"))
        } else if phase == SetupPhase::ScanningDisks {
            (StatusTone::Accent, s.t("全盘扫描中", "Scanning Disks"))
        } else if installing {
            (StatusTone::Accent, s.t("安装中", "Installing"))
        } else if needs_install && show_candidates {
            (StatusTone::Accent, s.t("已找到可复用环境", "Reusable Python found"))
        } else if needs_install {
            (StatusTone::Notice, s.t("未检测到依赖", "Not Installed"))
        } else if phase == SetupPhase::Failed {
            (StatusTone::Negative, s.t("安装失败", "Setup Failed"))
        } else if phase == SetupPhase::Cancelled {
            (StatusTone::Notice, s.t("已取消", "Cancelled"))
        } else {
            (StatusTone::Neutral, s.t("待检测", "Idle"))
        };

        let gpu_hint = if self.runtime_ready {
            None
        } else if let Some(gfx) = self.gpu_plan.rocm_gfx {
            Some(if s.is_zh() {
                format!(
                    "已识别显卡：{}，推荐安装原生 ROCm 7 ({gfx})",
                    self.gpu_plan.primary_gpu
                )
            } else if s.is_ja() {
                format!(
                    "検出した GPU：{}（推奨：ネイティブ ROCm 7 / {gfx}）",
                    self.gpu_plan.primary_gpu
                )
            } else {
                format!(
                    "Detected GPU: {}, recommended Native ROCm 7 ({gfx})",
                    self.gpu_plan.primary_gpu
                )
            })
        } else if let Some(rec) = self.gpu_plan.recommended {
            Some(if s.is_zh() {
                format!(
                    "已识别显卡：{}，推荐安装 {}",
                    self.gpu_plan.primary_gpu,
                    rec.label(s)
                )
            } else if s.is_ja() {
                format!(
                    "検出した GPU：{}（推奨：{}）",
                    self.gpu_plan.primary_gpu,
                    rec.label(s)
                )
            } else {
                format!(
                    "Detected GPU: {}, recommended {}",
                    self.gpu_plan.primary_gpu,
                    rec.label(s)
                )
            })
        } else {
            Some(if s.is_zh() {
                format!(
                    "当前显卡（{}）不支持自动安装实时变声依赖；若本地已有兼容环境可点重新扫描，本机音效板试听不受影响。",
                    self.gpu_plan.primary_gpu
                )
            } else if s.is_ja() {
                format!(
                    "この GPU（{}）は自動セットアップ非対応です。既存の互換環境があれば再スキャンできます。ローカル効果音プレビューはそのまま利用可能です。",
                    self.gpu_plan.primary_gpu
                )
            } else {
                format!(
                    "No supported NVIDIA/AMD GPU detected ({}) for automatic installation. Local Soundpad preview still works.",
                    self.gpu_plan.primary_gpu
                )
            })
        };

        let progress_text = if probing || installing {
            let label = phase.label(s);
            let elapsed = self.runtime_setup.elapsed_secs;
            if elapsed > 0 {
                Some(format!("{label} ({}:{:02})", elapsed / 60, elapsed % 60))
            } else {
                Some(label.to_string())
            }
        } else {
            None
        };

        let scan_progress_bar = (phase == SetupPhase::ScanningDisks).then(|| {
            let total = self.runtime_setup.scan_drive_total.max(1);
            let idx = self.runtime_setup.scan_drive_index.min(total);
            let dirs = self.runtime_setup.scan_dirs_visited;
            // Smooth per-drive progress estimate (each drive starts at base fraction and advances smoothly with visited dirs).
            let within_drive = (dirs as f32 / (dirs as f32 + 1200.0)).clamp(0.05, 0.92);
            let ratio = if idx == 0 {
                0.08
            } else {
                (((idx - 1) as f32 + within_drive) / total as f32).clamp(0.06, 0.98)
            };
            let current = if self.runtime_setup.scan_current_path.is_empty() {
                self.runtime_setup.last_log.clone()
            } else {
                self.runtime_setup.scan_current_path.clone()
            };
            let stats_line = if s.is_zh() {
                if idx > 0 {
                    format!("第 {idx}/{total} 个磁盘 · 已扫描 {dirs} 个目录")
                } else {
                    format!("准备扫描 {total} 个本地磁盘…")
                }
            } else if s.is_ja() {
                if idx > 0 {
                    format!("ドライブ {idx}/{total} · {dirs} フォルダを検索済み")
                } else {
                    format!("{total} 台のローカルドライブを検索準備中…")
                }
            } else if idx > 0 {
                format!("Drive {idx}/{total} · {dirs} folders scanned")
            } else {
                format!("Preparing to scan {total} local drive(s)…")
            };
            v_flex()
                .w_full()
                .gap(px(5.0))
                .child(
                    div()
                        .w_full()
                        .h(px(5.0))
                        .rounded_full()
                        .bg(sp.track_bg)
                        .overflow_hidden()
                        .child(div().h_full().w(relative(ratio)).rounded_full().bg(sp.accent)),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .text_size(px(12.0))
                        .text_color(sp.text_muted)
                        .child(stats_line)
                        .children((!current.is_empty()).then(|| {
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis_start()
                                .text_color(sp.text_muted)
                                .child(current)
                        })),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(sp.text_muted)
                        .child(s.t(
                            "如果电脑之前没装过 Python / PyTorch，可直接点击右上角「跳过查找」，然后手动点击安装。",
                            "Never installed Python / PyTorch before? Click Skip Search, then start installation manually.",
                        )),
                )
        });

        let live_detail = if installing && !self.runtime_setup.last_log.is_empty() {
            Some(self.runtime_setup.last_log.clone())
        } else {
            None
        };

        v_flex()
            .w_full()
            .gap(px(8.0))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .flex_wrap()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.0))
                            .flex_wrap()
                            .children(header_title.map(|title| {
                                div()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(sp.text_primary)
                                    .child(title)
                            }))
                            .child(status_badge(sp, tone, true, status))
                            .children((header_title.is_none()).then(|| progress_text.clone()).flatten().map(|text| {
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.0))
                                    .text_color(sp.text_secondary)
                                    .child(text)
                            })),
                    )
                    .children((probing || installing).then(|| {
                        div().flex_shrink_0().child(action_button(
                            ("cancel-runtime-setup", slot),
                            sp,
                            ActionTone::Soft,
                            None,
                            if probing {
                                s.t("跳过查找", "Skip Search")
                            } else {
                                s.t("取消安装", "Cancel Installation")
                            },
                            true,
                            cx.listener(move |this, _, _, cx| {
                                if probing {
                                    this.skip_runtime_scan(cx);
                                } else {
                                    this.cancel_runtime_install(cx);
                                }
                            }),
                        ))
                    })),
            )
            .children(header_title.and(progress_text).map(|text| {
                div()
                    .w_full()
                    .text_size(px(12.0))
                    .text_color(sp.text_secondary)
                    .child(text)
            }))
            .children(scan_progress_bar)
            .children(live_detail.map(|detail| {
                div()
                    .w_full()
                    .truncate()
                    .text_size(px(12.0))
                    .text_color(sp.text_muted)
                    .child(detail)
            }))
            .children(show_candidates.then(|| {
                v_flex().w_full().gap(px(8.0))
                    .child(div().text_size(px(12.0)).text_color(sp.text_secondary).child(
                        s.t("仅在独立环境中补齐以下依赖，不修改原环境。", "Missing packages will be installed in a separate environment.")
                    ))
                    .children(self.runtime_setup.candidates.iter().enumerate().map(|(idx, candidate)| {
                        let python = candidate.python.clone();
                        let backend = match candidate.backend {
                            crate::runtime_setup::RuntimeBackend::Rocm => "ROCm",
                            _ => "CUDA",
                        };
                        h_flex().w_full().items_center().gap(px(8.0))
                            .child(v_flex().flex_1().min_w_0().text_size(px(12.0))
                                .child(div().w_full().truncate().text_color(sp.text_primary)
                                    .child(format!("{backend} · {} · {}", candidate.torch_version, python.display())))
                                .child(div().text_color(sp.text_secondary).child(candidate.missing.join(", "))))
                            .child(div().flex_shrink_0().child(action_button(
                                ("reuse-runtime-python", idx * 16 + slot), sp, ActionTone::Soft, None,
                                s.t("立即复用", "Reuse now"), false,
                                cx.listener(move |this, _, _, cx| this.reuse_candidate(python.clone(), cx)),
                            )))
                    }))
            }))
            .children((needs_install && !show_candidates && self.gpu_plan.recommended.is_some()).then(|| {
                let msg = if self.runtime_setup.scan_skipped {
                    s.t(
                        "已跳过本地查找。可直接点击下方按钮安装推理依赖，或点击「重新扫描」继续搜索本机环境。",
                        "Local search skipped. Click below to install dependencies, or click Rescan to search again.",
                    )
                } else {
                    s.t(
                        "已检测本地常见目录（含 uv）并完成全盘扫描，未找到可用的 CUDA / ROCm PyTorch 依赖，请点击下方按钮安装。",
                        "Checked common local directories (including uv) and scanned local drives, but no usable CUDA / ROCm PyTorch runtime was found. Click below to install dependencies.",
                    )
                };
                div()
                    .text_size(px(12.0))
                    .text_color(sp.text_primary)
                    .child(msg)
            }))
            .children((phase == SetupPhase::Cancelled && !self.runtime_ready).then(|| {
                div()
                    .text_size(px(12.0))
                    .text_color(sp.text_secondary)
                    .child(phase.label(s))
            }))
            .children(gpu_hint.map(|hint| {
                div()
                    .text_size(px(12.0))
                    .text_color(sp.text_secondary)
                    .child(hint)
            }))
            .children(self.runtime_setup.error.as_ref().map(|error| {
                let detail = if self.gpu_plan.recommended.is_none()
                    && error == "No supported NVIDIA or AMD GPU detected."
                {
                    format!(
                        "{} ({})",
                        s.t("没有可用的显卡推理环境", "No compatible GPU runtime"),
                        self.gpu_plan.primary_gpu
                    )
                } else {
                    summarize_runtime_error(error)
                };
                div()
                    .text_size(px(12.0))
                    .text_color(sp.negative)
                    .child(detail)
            }))
            .children(self.engine.verified_runtime().map(|runtime| {
                div()
                    .text_size(px(12.0))
                    .text_color(sp.text_secondary)
                    .child(format!("{} · {}", runtime.summary, runtime.python.display()))
            }))
            .children(self.runtime_setup.reuse_details.as_ref().map(|detail| {
                div().text_size(px(12.0)).text_color(sp.text_secondary)
                    .child(format!("{} {detail}", s.t("复用环境及需补齐的依赖", "Reused Python and missing packages")))
            }))
            .children(
                (can_install && !self.runtime_ready)
                    .then(|| self.render_runtime_location(slot, s, sp, cx)),
            )
            .children(
                (slot == 1 && !self.runtime_ready)
                    .then(|| self.render_download_mirror_row(slot, s, sp, cx)),
            )
            .children((can_install || can_rescan || can_pick).then(|| {
                h_flex()
                    .items_center()
                    .gap(px(8.0))
                    .flex_wrap()
                    .children(can_install.then(|| {
                        pill_button(
                            ("install-runtime-deps", slot),
                            sp,
                            PillTone::Accent,
                            Some(IconName::Download),
                            if phase == SetupPhase::Failed {
                                s.t("重新安装依赖", "Retry Install")
                            } else {
                                s.t("安装依赖", "Install Dependencies")
                            },
                            false,
                            cx.listener(|this, _, _, cx| this.start_runtime_install(cx)),
                        )
                    }))
                    .children(can_rescan.then(|| {
                        action_button(
                            ("rescan-runtime-setup", slot),
                            sp,
                            ActionTone::Soft,
                            Some(IconName::RefreshCw),
                            s.t("重新扫描", "Rescan"),
                            false,
                            cx.listener(|this, _, _, cx| this.rescan_runtime(cx)),
                        )
                    }))
                    .children(can_pick.then(|| {
                        action_button(
                            ("pick-runtime-python", slot), sp, ActionTone::Soft, Some(IconName::FolderOpen),
                            s.t("选择已有的 python.exe", "Select an existing python.exe"),
                            false, cx.listener(|this, _, _, cx| this.pick_runtime_python(cx)),
                        )
                    }))
            }))
    }

    pub(super) fn render_runtime_env_card(
        &self,
        s: Strings,
        sp: Spectrum,
        cx: &mut Context<Self>,
    ) -> Div {
        surface_card(sp)
            .gap(px(12.0))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(16.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(sp.text_primary)
                            .child(s.t("变声运行环境", "Voice Runtime")),
                    )
                    .child(action_button(
                        "runtime-copy-diagnostics",
                        sp,
                        ActionTone::Soft,
                        Some(IconName::Copy),
                        s.t("复制诊断信息", "Copy Diagnostics"),
                        true,
                        cx.listener(|this, _, _, cx| {
                            this.copy_diagnostics_report(cx);
                        }),
                    )),
            )
            .child(self.render_runtime_activity(0, None, s, sp, cx))
            .child(hairline(sp))
            .child(self.render_download_mirror_row(0, s, sp, cx))
    }
}
