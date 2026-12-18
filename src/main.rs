#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_audio;
mod config;
mod engine_bridge;
mod gpu_monitor;
mod i18n;
mod i18n_ja;
mod local_audio;
mod model_import;
mod preset_models;
mod preset_sounds;
mod runtime_setup;
mod scanner;
mod ui;
mod update_check;
mod win_audio;

use gpui_kit::assets::{Assets as DefaultAssets, icon_assets};
use gpui_kit::{
    AppContext, AssetSource, Bounds, Result, SharedString, TitlebarOptions, WindowBounds,
    WindowOptions, px, size,
};
use std::borrow::Cow;
use ui::app_view::EasyRvcApp;

icon_assets!(
    AppIcons,
    [
        AppWindow,
        ArrowRight,
        AudioWaveform,
        Check,
        ChevronDown,
        ChevronRight,
        CircleAlert,
        CircleCheck,
        Clock,
        Copy,
        Cpu,
        Download,
        Ellipsis,
        ExternalLink,
        FolderOpen,
        Gauge,
        Headphones,
        LayoutGrid,
        List,
        Mic,
        MicOff,
        Moon,
        Music,
        Palette,
        PanelLeft,
        Play,
        Plus,
        Power,
        RefreshCw,
        RotateCcw,
        Search,
        Settings,
        SlidersHorizontal,
        Sparkles,
        Square,
        Star,
        StarFill,
        Sun,
        Volume2,
        VolumeX,
        Wrench,
        X,
        Zap
    ]
);

const BRAND_ICON_PNG: &[u8] = include_bytes!("../assets/icon_128.png");

struct EasyRvcAssets;

impl AssetSource for EasyRvcAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == "brand/easy-rvc-icon.png" {
            return Ok(Some(Cow::Borrowed(BRAND_ICON_PNG)));
        }
        if let Ok(Some(bytes)) = AppIcons.load(path) {
            return Ok(Some(bytes));
        }
        DefaultAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = DefaultAssets.list(path).unwrap_or_default();
        if let Ok(extra) = AppIcons.list(path) {
            for item in extra {
                if !items.contains(&item) {
                    items.push(item);
                }
            }
        }
        Ok(items)
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("--capture-app-audio") {
        let ids = args
            .next()
            .and_then(|pid| pid.parse().ok())
            .zip(args.next().and_then(|pid| pid.parse().ok()));
        let result = ids
            .ok_or_else(|| "Expected audio source and parent process IDs".to_owned())
            .and_then(|(pid, parent)| app_audio::capture(pid, parent));
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    // Elevated helper mode: hide confusing `CABLE In 16ch` and rename VB-CABLE endpoints cleanly
    if std::env::args().any(|a| a == "--optimize-vbcable") {
        let _ = win_audio::apply_vbcable_friendly_names_elevated();
        return;
    }

    gpui_kit::application()
        .with_assets(EasyRvcAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            ui::theme::init_app_theme(cx);

            let bounds = Bounds::centered(None, size(px(1140.0), px(760.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Easy-RVC".into()),
                    appears_transparent: false,
                    traffic_light_position: None,
                }),
                window_min_size: Some(size(px(800.0), px(560.0))),
                ..Default::default()
            };

            let _ = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| EasyRvcApp::new(window, cx))
            });
        });
}
