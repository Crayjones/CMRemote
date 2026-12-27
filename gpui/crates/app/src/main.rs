mod clipboard;
mod config;
mod credentials;
mod document;
mod fullscreen;
mod fusion;
mod icons;
mod lineedit;
mod menu;
mod message_box;
mod notifications;
mod options;
mod parity;
mod prototype;
mod qtext;
mod rename;
mod sessions;
mod shell;
mod vnc_trust;

use cmremote_theme::{metrics, CmTheme};
use gpui_kit::*;
use std::path::PathBuf;

/// preferences.json (ApplicationPreferences): PreferenceValues and their defaults.
#[derive(Clone)]
pub struct Preferences {
    pub categorized: bool,
    pub property_help: bool,
    pub quick_connect: bool,
    pub lock_toolbars: bool,
    pub openh264: bool,
    pub command_as_control: bool,
    pub auto_update: bool,
    pub theme: String,
    /// ConnectionDefaults::effective()["clipboard"] (the baseline shares the clipboard).
    pub clipboard: bool,
    /// ConnectionDefaults::json(), kept as stored.
    pub connection_defaults: serde_json::Value,
}

impl Preferences {
    pub fn load(data: &std::path::Path) -> Self {
        let json: serde_json::Value = std::fs::read_to_string(data.join("preferences.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let flag = |key: &str, default: bool| json.get(key).and_then(|v| v.as_bool()).unwrap_or(default);
        let connection_defaults = json.get("connection_defaults").cloned().unwrap_or_else(|| serde_json::json!({"inheritance": {}, "values": {}}));
        let clipboard = connection_defaults.pointer("/values/clipboard").and_then(|v| v.as_bool()).unwrap_or(true);
        Self {
            categorized: flag("categorized", true),
            property_help: flag("property_help", true),
            quick_connect: flag("quick_connect", true),
            lock_toolbars: flag("lock_toolbars", false),
            openh264: flag("openh264", true),
            command_as_control: flag("command_as_control", false),
            auto_update: flag("auto_update", true),
            theme: json.get("theme").and_then(|v| v.as_str()).unwrap_or("light").to_string(),
            clipboard,
            connection_defaults,
        }
    }

    /// ApplicationPreferences::access(write): the compact JSON QJsonDocument writes
    /// (keys sorted), replaced only when it differs. The Qt store writes atomically.
    pub fn save(&self, data: &std::path::Path, values: &options::Values) -> Result<Preferences, String> {
        if !["system", "light", "dark"].contains(&values.theme.as_str()) {
            return Err("The theme is invalid. The file was not changed.".into());
        }
        let mut next = self.clone();
        next.categorized = values.categorized;
        next.property_help = values.property_help;
        next.quick_connect = values.quick_connect;
        next.lock_toolbars = values.lock_toolbars;
        next.openh264 = values.openh264;
        next.command_as_control = values.command_as_control;
        next.auto_update = values.auto_update;
        next.theme = values.theme.clone();
        // Stored with the connection defaults; connections that never set Clipboard follow it.
        if values.clipboard != self.clipboard {
            if let Some(map) = next.connection_defaults.get_mut("values").and_then(|v| v.as_object_mut()) {
                map.insert("clipboard".into(), serde_json::Value::Bool(values.clipboard));
            }
            next.clipboard = values.clipboard;
        }
        let encoded = serde_json::to_string(&serde_json::json!({
            "version": 1, "categorized": next.categorized, "property_help": next.property_help,
            "quick_connect": next.quick_connect, "lock_toolbars": next.lock_toolbars,
            "connection_defaults": next.connection_defaults, "openh264": next.openh264,
            "command_as_control": next.command_as_control, "auto_update": next.auto_update, "theme": next.theme,
        }))
        .map_err(|e| e.to_string())?;
        let path = data.join("preferences.json");
        if std::fs::read_to_string(&path).ok().as_deref() != Some(encoded.as_str()) {
            let temporary = data.join(".preferences.json.tmp");
            std::fs::write(&temporary, &encoded)
                .and_then(|_| std::fs::rename(&temporary, &path))
                .map_err(|e| format!("Cannot save application preferences: {e}"))?;
        }
        Ok(next)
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
    // Benchmarks: show the parity window (still unfocused) so it renders as the Qt window does.
    let show = parity && args.iter().any(|a| a == "--show");
    let preferences = Preferences::load(&data);
    // --theme overrides only when preferences do not name one, as in the Qt driver.
    let theme = option(&args, "--theme").filter(|_| preferences.theme == "system").unwrap_or_else(|| preferences.theme.clone());

    gpui_kit::application().with_assets(cmremote_assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        lineedit::bind_keys(cx);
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
            show: !parity || show,
            // Sessions render at the display rate in an inactive window or Low Power Mode,
            // as Qt's DesktopView does (GPUI's default caps both at 30 fps; 03-architecture L3).
            inactive_frame_interval: None,
            low_power_frame_interval: None,
            ..Default::default()
        };
        let data = data.clone();
        let (handle, shell) = gpui_kit::open_window(options, cx, move |_, cx| cx.new(|_| shell::Shell::new(&data, &preferences, parity)))
            .expect("failed to open window");
        if let Some(control) = control.clone() {
            // The Qt reference driver links rm_frontend with RM_WITH_RDP, so RDP stays
            // connectable here as well (the default); `--rdp` is accepted and ignored.
            shell.update(cx, |shell, _| shell.shown = show);
            parity::serve(control, handle, shell, cx);
        }
    });
}
