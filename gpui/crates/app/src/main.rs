mod config;
mod document;
mod fusion;
mod icons;
mod notifications;
mod parity;
mod prototype;
mod qtext;
mod shell;

use cmremote_theme::{metrics, CmTheme};
use gpui_kit::*;
use std::path::PathBuf;

/// The subset of preferences.json (ApplicationPreferences) the shell reads.
pub struct Preferences {
    pub categorized: bool,
    pub property_help: bool,
    pub quick_connect: bool,
    pub theme: String,
}

impl Preferences {
    fn load(data: &std::path::Path) -> Self {
        let json: serde_json::Value = std::fs::read_to_string(data.join("preferences.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let flag = |key: &str, default: bool| json.get(key).and_then(|v| v.as_bool()).unwrap_or(default);
        Self {
            categorized: flag("categorized", true),
            property_help: flag("property_help", true),
            quick_connect: flag("quick_connect", true),
            theme: json.get("theme").and_then(|v| v.as_str()).unwrap_or("system").to_string(),
        }
    }
}

fn option(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("prototype") {
        prototype::run(&args[1..]);
        return;
    }
    let parity = args.iter().any(|a| a == "--parity");
    // Never the Qt app's data: an explicit directory, or the GPUI build's own.
    let data = option(&args, "--data").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("Library/Application Support/CMRemote GPUI")
    });
    let _ = std::fs::create_dir_all(&data);
    let control = option(&args, "--control");
    let preferences = Preferences::load(&data);
    // --theme overrides only when preferences do not name one, as in the Qt driver.
    let theme = option(&args, "--theme").filter(|_| preferences.theme == "system").unwrap_or_else(|| preferences.theme.clone());

    gpui_kit::application().with_assets(cmremote_assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        let dark = match theme.as_str() {
            "dark" => true,
            "light" => false,
            _ => cx.window_appearance() == WindowAppearance::Dark || cx.window_appearance() == WindowAppearance::VibrantDark,
        };
        CmTheme::install(dark, cx);
        let (width, height) = metrics::WINDOW_SIZE;
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(width), px(height)), cx))),
            titlebar: Some(TitlebarOptions {
                title: Some("CMRemote".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(metrics::TRAFFIC_LIGHTS_X), px(metrics::TRAFFIC_LIGHTS_Y))),
            }),
            window_min_size: Some(size(px(metrics::WINDOW_MIN.0), px(metrics::WINDOW_MIN.1))),
            // Parity runs start in the background (open -g) and must not take focus.
            // Their window is never shown: captures render offscreen, and an ordered-front
            // window of a background app can be activated when another instance quits.
            focus: !parity,
            show: !parity,
            ..Default::default()
        };
        let data = data.clone();
        let (handle, shell) = gpui_kit::open_window(options, cx, move |_, cx| cx.new(|_| shell::Shell::new(&data, &preferences)))
            .expect("failed to open window");
        if let Some(control) = control.clone() {
            parity::serve(control, handle, shell, cx);
        }
    });
}
