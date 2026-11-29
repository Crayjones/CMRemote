//! Phase 3 rendering prototype: one RDP or VNC session in a GPUI window.
//!
//!   cmremote-gpui prototype rdp HOST PORT USER [WIDTHxHEIGHT] [--seconds N] [--password-file PATH]
//!   cmremote-gpui prototype vnc HOST PORT [--seconds N] [--password-file PATH]
//!
//! The password comes from a file (or CMR_PROTOTYPE_PASSWORD) so it never
//! appears in process arguments. With --seconds the app quits after N seconds and prints its
//! frame statistics as JSON (Phase 7 input).

use cmremote_remote_protocols::Target;
use cmremote_remote_view::RemoteDesktopView;
use gpui_kit::*;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

pub fn run(args: &[String]) {
    // From a file (background launches via `open` cannot pass private env) or the environment.
    let password = std::env::var("CMR_PROTOTYPE_PASSWORD_FILE").ok()
        .or_else(|| args.iter().position(|a| a == "--password-file").and_then(|i| args.get(i + 1)).cloned())
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|s| s.trim_end_matches(['\n', '\r']).to_string())
        .or_else(|| std::env::var("CMR_PROTOTYPE_PASSWORD").ok())
        .unwrap_or_default();
    let visible = args.iter().any(|a| a == "--visible");
    let seconds = args.iter().position(|a| a == "--seconds").and_then(|i| args.get(i + 1)).and_then(|s| s.parse::<u64>().ok());
    let positional: Vec<&String> = args.iter().take_while(|a| !a.starts_with("--")).collect();
    let target = match positional.as_slice() {
        [kind, host, port, user, rest @ ..] if kind.as_str() == "rdp" => {
            let (width, height) = rest.first().and_then(|s| s.split_once('x'))
                .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).unwrap_or((1024, 768));
            // The Phase 3 prototype's path: a fixed desktop over legacy (non-GFX) graphics.
            let options = cmremote_remote_protocols::RdpOptions {
                resolution: format!("{width}x{height}"),
                automatic_resize: false,
                ..Default::default()
            };
            Target::Rdp { host: host.to_string(), port: port.parse().expect("port"), username: user.to_string(),
                          domain: String::new(), password, options, width, height,
                          // Never the user's data: a dedicated prototype directory.
                          config_dir: "/Users/Shared/cmremote-parity/prototype/freerdp".into(), gfx: false }
        }
        [kind, host, port, ..] if kind.as_str() == "vnc" => {
            Target::Vnc { host: host.to_string(), port: port.parse().expect("port"), username: String::new(), password, trust: Default::default() }
        }
        _ => {
            eprintln!("usage: cmremote-gpui prototype rdp HOST PORT USER [WxH] [--seconds N] | vnc HOST PORT [--seconds N]");
            std::process::exit(2);
        }
    };
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1129.), px(603.)), cx))),
            // Qt does not throttle background or Low Power Mode painting; GPUI's
            // defaults would cap a session in an inactive window at ~30 fps.
            inactive_frame_interval: None,
            low_power_frame_interval: None,
            // --visible: float above other windows without activating, so an
            // occluded window (whose display link GPUI stops) can be measured.
            kind: if visible { WindowKind::PopUp } else { WindowKind::Normal },
            focus: !visible,
            ..Default::default()
        };
        let started = Instant::now();
        let (_, view) = gpui_kit::open_window(options, cx, |_, cx| cx.new(|cx| RemoteDesktopView::connect(target, Default::default(), cx)))
            .expect("failed to open window");
        if let Some(seconds) = seconds {
            cx.spawn(async move |cx| {
                cx.background_executor().timer(Duration::from_secs(seconds)).await;
                let elapsed = started.elapsed().as_secs_f64();
                let _ = cx.update(|cx| {
                    let view = view.read(cx);
                    let stats = view.stats();
                    let (callbacks, bytes, copy_ns) = view.session().map(|session| {
                        let s = session.stats();
                        (s.frames.load(Relaxed), s.bytes.load(Relaxed), s.copy_nanos.load(Relaxed))
                    }).unwrap_or_default();
                    let state = view.session().map(|s| format!("{:?}", s.state())).unwrap_or_default();
                    println!(
                        "{{\"elapsed_s\":{elapsed:.2},\"state\":\"{state}\",\"protocol_updates\":{callbacks},\"damage_bytes\":{bytes},\
                         \"protocol_copy_ms\":{:.2},\"presented_frames\":{},\"present_avg_us\":{:.0},\"last_second_fps\":{}}}",
                        copy_ns as f64 / 1e6, stats.presented,
                        stats.upload_micros_total as f64 / stats.presented.max(1) as f64, stats.last_second_frames,
                    );
                    cx.quit();
                });
            })
            .detach();
        }
    });
}
