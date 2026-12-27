//! Parity control: the line protocol of tools/parity/qt-driver/parity_driver.cpp
//! on a Unix socket, so tools/parity/capture.py drives both apps the same way.
//! `capture PATH` renders the window offscreen with GPUI's Metal renderer
//! (a covered or background window is captured without being shown).

use crate::shell::{Selection, Shell};
use futures::channel::mpsc;
use futures::StreamExt;
use gpui_kit::*;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;

type Request = (String, std::sync::mpsc::Sender<String>);

pub fn serve(path: String, window: AnyWindowHandle, shell: Entity<Shell>, cx: &mut App) {
    let (tx, mut rx) = mpsc::unbounded::<Request>();
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!("parity: cannot listen on {path}: {e}");
            std::process::exit(2);
        }
    };
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let Ok(reader) = stream.try_clone() else { return };
                let mut writer = stream;
                for line in BufReader::new(reader).lines().map_while(Result::ok) {
                    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                    if tx.unbounded_send((line.trim().to_string(), reply_tx)).is_err() {
                        return;
                    }
                    let reply = reply_rx.recv().unwrap_or_else(|_| "error closed".into());
                    if writeln!(writer, "{reply}").and_then(|_| writer.flush()).is_err() {
                        return;
                    }
                }
            });
        }
    });
    cx.spawn(async move |cx| {
        while let Some((line, reply)) = rx.next().await {
            let answer = cx.update(|cx| run(&line, window, &shell, cx));
            let _ = reply.send(answer);
        }
    })
    .detach();
}

/// Lays out and paints the hidden parity window once, as a shown window's display
/// link would (sessions resize their grids and present frames while painting).
#[cfg(feature = "parity")]
fn draw(window: AnyWindowHandle, cx: &mut App) {
    let _ = window.update(cx, |_, window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

#[cfg(not(feature = "parity"))]
fn draw(_: AnyWindowHandle, _: &mut App) {}

/// Floats the window above other apps' windows (`setLevel:` floating, then
/// `orderFrontRegardless`) without activating the app. GPUI stops drawing a fully
/// covered window (its display link stops on occlusion), and so does Qt, so frame-rate
/// benchmarks need it uncovered.
#[cfg(feature = "parity")]
fn raise(window: AnyWindowHandle, cx: &mut App) -> Result<(), String> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::{c_char, c_void};
    #[link(name = "objc")]
    unsafe extern "C" {
        fn sel_registerName(name: *const c_char) -> *const c_void;
        fn objc_msgSend();
    }
    window
        .update(cx, |_, window, _| {
            let handle = window.window_handle().map_err(|e| e.to_string())?;
            let RawWindowHandle::AppKit(appkit) = handle.as_raw() else { return Err("not an AppKit window".to_string()) };
            // SAFETY: objc_msgSend called with the signatures of -[NSView window] and
            // -[NSWindow orderFrontRegardless] on the window's own live view.
            unsafe {
                let send_id: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());
                let send_void: unsafe extern "C" fn(*mut c_void, *const c_void) = std::mem::transmute(objc_msgSend as *const ());
                let native = send_id(appkit.ns_view.as_ptr(), sel_registerName(c"window".as_ptr()));
                if native.is_null() {
                    return Err("no native window".to_string());
                }
                // Floating level (3) keeps it uncovered for the measurement.
                let send_level: unsafe extern "C" fn(*mut c_void, *const c_void, isize) = std::mem::transmute(objc_msgSend as *const ());
                send_level(native, sel_registerName(c"setLevel:".as_ptr()), 3);
                send_void(native, sel_registerName(c"orderFrontRegardless".as_ptr()));
            }
            Ok(())
        })
        .map_err(|e| e.to_string())?
}

#[cfg(not(feature = "parity"))]
fn raise(_: AnyWindowHandle, _: &mut App) -> Result<(), String> {
    Err("parity feature disabled".into())
}

fn run(line: &str, window: AnyWindowHandle, shell: &Entity<Shell>, cx: &mut App) -> String {
    let (command, rest) = line.split_once(' ').unwrap_or((line, ""));
    if !shell.read(cx).shown && matches!(command, "session-state" | "session-text" | "frame-hash" | "sessions" | "size" | "fullscreen-state" | "clipboard-state") {
        draw(window, cx);
        // Fullscreen windows are hidden too.
        let shell_ref = shell.read(cx);
        let handles: Vec<AnyWindowHandle> = shell_ref.fullscreen_ids().into_iter().filter_map(|id| shell_ref.fullscreen_window(id).map(|(h, _)| h)).collect();
        for handle in handles {
            draw(handle, cx);
        }
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    match command {
        "wait-ready" => {
            let ready = shell.read(cx).document.is_some();
            if ready { "ok".into() } else { "error not-ready".into() }
        }
        "size" if words.len() == 3 => {
            let (Ok(w), Ok(h)) = (words[1].parse::<f32>(), words[2].parse::<f32>()) else { return "error size".into() };
            let _ = window.update(cx, |_, window, _| window.resize(size(px(w), px(h))));
            "ok".into()
        }
        "select" | "expand" | "collapse" => shell.update(cx, |shell, cx| {
            let Some(item) = shell.find(rest) else { return format!("error no-item {rest}") };
            if command == "collapse" {
                shell.set_expanded(&item, false);
            } else {
                shell.reveal(&item);
                if command == "expand" {
                    shell.set_expanded(&item, true);
                } else {
                    shell.select(item);
                }
            }
            cx.notify();
            "ok".into()
        }),
        "action" => shell.update(cx, |shell, cx| {
            match rest {
                "actionViewNotifications" => shell.notifications_open = !shell.notifications_open,
                "actionExpandAll" => {
                    if let Some(doc) = &shell.document {
                        shell.expanded = doc.profiles.iter().map(|p| p.id.clone()).collect();
                    }
                    shell.root_expanded = true;
                }
                "actionCollapseAll" => {
                    shell.expanded.clear();
                    shell.root_expanded = false;
                }
                // MainWindow's actionTabFullscreen: the current panel tab.
                "actionTabFullscreen" => {
                    let Some(id) = shell.active_session.and_then(|i| shell.sessions.get(i)).map(|tab| tab.id) else { return "error no-session".into() };
                    shell.fullscreen_pane(id, cx);
                }
                // The tree's Connect (with options) › Fullscreen, on the selection.
                "actionConnectFullscreen" | "actionUnlockPasswords" | "actionLockPasswords" => {
                    if let Err(error) = shell.trigger(rest, cx) {
                        return format!("error {error}");
                    }
                }
                "actionOptions" => {
                    let Some(bounds) = window.update(cx, |_, window, _| window.bounds()).ok() else { return "error no-window".into() };
                    shell.show_options(bounds, cx);
                }
                other => return format!("error no-action {other}"),
            }
            cx.notify();
            "ok".into()
        }),
        "menu" if words.get(1) == Some(&"tree") => shell.update(cx, |shell, cx| {
            // The driver's contextMenu(): select the item, pop the menu at its row's center.
            let text = rest.strip_prefix("tree").unwrap_or("").trim();
            let item = if text.is_empty() { Some(shell.selection.clone()) } else { shell.find(text) };
            let Some(item) = item else { return format!("error no-item {text}") };
            shell.reveal(&item);
            shell.select(item.clone());
            let Some((x, y)) = shell.tree_item_center(&item) else { return "error no-row".into() };
            shell.open_tree_menu(x, y, cx);
            cx.notify();
            "ok".into()
        }),
        // The open session tab's menu at the tab's center (the driver's contextMenu()).
        "menu" if words.get(1) == Some(&"session") => shell.update(cx, |shell, cx| {
            let Some(index) = shell.active_session else { return "error no-target".into() };
            let Some((x, y)) = shell.session_tab_center(index, cx) else { return "error no-target".into() };
            shell.open_session_menu(index, x, y, cx);
            cx.notify();
            "ok".into()
        }),
        // Clicks the open popup's item with that object name.
        "menu-pick" if words.len() == 2 => shell.update(cx, |shell, cx| {
            let Some(menu) = &shell.menu else { return "error no-menu".into() };
            let index = menu.items.iter().position(|item| matches!(item, crate::menu::Item::Action { name, .. } if *name == words[1]));
            let Some(index) = index else { return format!("error no-item {}", words[1]) };
            shell.pick_menu(index, cx);
            "ok".into()
        }),
        "menu-dump" => {
            let origin = window.update(cx, |_, window, _| window.bounds().origin).ok();
            let Some(origin) = origin else { return "error no-window".into() };
            match &shell.read(cx).menu {
                Some(menu) => format!("ok {}", menu.dump((f32::from(origin.x), f32::from(origin.y)))),
                None => "error no-menu".into(),
            }
        }
        "row" if words.len() == 3 && words[1] == "categories" => {
            let Some((_, dialog)) = crate::options::current(cx) else { return "error no-list categories".into() };
            let Ok(row) = words[2].parse::<usize>() else { return "error row".into() };
            dialog.update(cx, |dialog, cx| {
                dialog.page = row;
                cx.notify();
            });
            "ok".into()
        }
        // The first fullscreen window (fullscreenWindow) or its bar (fullscreenBar).
        "grab-widget" if words.len() == 3 => {
            let shell_ref = shell.read(cx);
            let Some((handle, view)) = shell_ref.fullscreen_ids().first().and_then(|&id| shell_ref.fullscreen_window(id)) else {
                return format!("error no-widget {}", words[1]);
            };
            match words[1] {
                "fullscreenWindow" => capture(handle, words[2], cx),
                "fullscreenBar" => {
                    let reply = capture(handle, words[2], cx);
                    if reply != "ok" {
                        return reply;
                    }
                    let Ok(width) = handle.update(cx, |_, window, _| f32::from(window.viewport_size().width)) else { return "error window".into() };
                    let y = view.read(cx).bar_y();
                    crop(words[2], ((width - crate::fullscreen::BAR.0) / 2.).floor(), y, crate::fullscreen::BAR.0, crate::fullscreen::BAR.1, width)
                }
                other => format!("error no-widget {other}"),
            }
        }
        // "ok N" then per fullscreen window "caption|shown|pinned|bar-y|focused|minimizing".
        "fullscreen-state" => {
            let shell_ref = shell.read(cx);
            let mut out = vec![shell_ref.fullscreen_ids().len().to_string()];
            for id in shell_ref.fullscreen_ids() {
                let Some((_, view)) = shell_ref.fullscreen_window(id) else { continue };
                let caption = shell_ref.sessions.iter().find(|tab| tab.id == id).map(|tab| tab.caption.clone()).unwrap_or_default();
                let v = view.read(cx);
                out.push(format!("{caption}|{}|{}|{}|{}|{}", v.shown(), crate::fullscreen::pinned(cx), v.bar_y(), v.focused(), v.minimizing()));
            }
            format!("ok {}", out.join(";"))
        }
        // A bar button of the first fullscreen window, by Qt object name.
        "fullscreen-click" if words.len() == 2 => {
            let Some(button) = crate::fullscreen::Button::from_name(words[1]) else { return format!("error no-button {}", words[1]) };
            let shell_ref = shell.read(cx);
            let Some((handle, view)) = shell_ref.fullscreen_ids().first().and_then(|&id| shell_ref.fullscreen_window(id)) else { return "error no-fullscreen".into() };
            match handle.update(cx, |_, window, cx| view.update(cx, |view, cx| view.click(button, window, cx))) {
                Ok(()) => "ok".into(),
                Err(e) => format!("error window {e}"),
            }
        }
        // Where the pointer is over the first fullscreen window (its tracker reads it).
        "fullscreen-pointer" if words.len() == 3 => {
            let (Ok(x), Ok(y)) = (words[1].parse::<f32>(), words[2].parse::<f32>()) else { return "error point".into() };
            let shell_ref = shell.read(cx);
            let Some((_, view)) = shell_ref.fullscreen_ids().first().and_then(|&id| shell_ref.fullscreen_window(id)) else { return "error no-fullscreen".into() };
            view.update(cx, |view, _| view.set_pointer(point(px(x), px(y))));
            "ok".into()
        }
        // The first fullscreen window's close button (FullscreenWindow::closeEvent).
        "fullscreen-close-window" => {
            let shell_ref = shell.read(cx);
            let Some((_, view)) = shell_ref.fullscreen_ids().first().and_then(|&id| shell_ref.fullscreen_window(id)) else { return "error no-fullscreen".into() };
            view.update(cx, |_, cx| cx.emit(crate::fullscreen::Event::Close));
            "ok".into()
        }
        "grab" if words.len() == 3 => {
            let target = match words[1] {
                "MainWindow" => Some(window),
                "OptionsDialog" => crate::options::current(cx).map(|(handle, _)| handle),
                "QMessageBox" | "VncCertificateDialog" => crate::message_box::current(cx).map(|(handle, _)| handle),
                "QInputDialog" => crate::rename::current(cx).map(|(handle, _)| handle),
                class @ ("QDialog" | "SshCredentialsDialog" | "VncCredentialsDialog") => {
                    prompts(shell, cx).into_iter().find(|(_, dialog)| dialog.read(cx).class() == class).map(|(handle, _)| handle)
                }
                _ => None,
            };
            match target {
                Some(handle) => capture(handle, words[2], cx),
                None => format!("error no-window {}", words[1]),
            }
        }
        // Replaces the open credentials prompt's username (empty without TEXT).
        "dialog-username" => {
            let Some((_, dialog)) = prompts(shell, cx).into_iter().next() else { return "error no-dialog".into() };
            dialog.update(cx, |dialog, cx| dialog.set_username(rest, cx));
            "ok".into()
        }
        // Types a password read from a file into the open credentials prompt, then
        // presses OK (the Qt driver's command of the same name).
        "dialog-password" if words.len() == 2 => {
            let Some((_, dialog)) = prompts(shell, cx).into_iter().next() else { return "error no-dialog".into() };
            match std::fs::read_to_string(words[1]) {
                Ok(secret) => {
                    dialog.update(cx, |dialog, cx| {
                        dialog.set_secret(secret.trim_end_matches(['\n', '\r']), cx);
                        dialog.accept(cx);
                    });
                    "ok".into()
                }
                Err(e) => format!("error read {e}"),
            }
        }
        // Saves the alert image the app paints at SIZE logical pixels, at 2x (the Qt
        // driver's command of the same name saves style()->standardIcon's pixmap).
        "icon-pixmap" if words.len() == 4 => {
            let icon = match words[1] {
                "critical" => crate::message_box::Icon::Critical,
                "question" => crate::message_box::Icon::Question,
                _ => crate::message_box::Icon::Warning,
            };
            let size: f32 = words[2].parse().unwrap_or(16.);
            match crate::message_box::alert_pixels(icon, size, 2.) {
                Some(image) => match image.save_with_format(words[3], image::ImageFormat::Png) {
                    Ok(()) => "ok".into(),
                    Err(e) => format!("error save {e}"),
                },
                None => "error no-icon".into(),
            }
        }
        // Presses a button of the open message box (the Qt driver's command of the same name).
        "message-button" if !rest.is_empty() => {
            use crate::message_box::Button;
            // By text ("Yes", "Cancel") or by object name ("vncTrustAlways").
            let Some(button) = Button::all().into_iter().find(|b| {
                let open = crate::message_box::current(cx).map(|(_, m)| m.read(cx).has(*b)).unwrap_or(false);
                open && (b.label() == rest || b.name() == rest)
            }) else {
                return "error no-button".into();
            };
            match crate::message_box::current(cx) {
                Some((_, message)) => {
                    message.update(cx, |message, cx| message.press(button, cx));
                    "ok".into()
                }
                None => "error no-dialog".into(),
            }
        }
        // Presses Cancel on the open credentials prompt.
        // The Rename tab input: set its text, accept or cancel it.
        "rename-text" => match crate::rename::current(cx) {
            Some((_, dialog)) => {
                let edit = dialog.read(cx).edit().clone();
                edit.update(cx, |edit, cx| edit.set_text(rest.to_string(), cx));
                "ok".into()
            }
            None => "error no-dialog".into(),
        },
        "dialog-cancel" if crate::rename::current(cx).is_some() => {
            let (_, dialog) = crate::rename::current(cx).unwrap();
            dialog.update(cx, |dialog, cx| dialog.reject(cx));
            "ok".into()
        }
        "dialog-accept" if crate::rename::current(cx).is_some() => {
            let (_, dialog) = crate::rename::current(cx).unwrap();
            dialog.update(cx, |dialog, cx| dialog.accept(cx));
            "ok".into()
        }
        "dialog-cancel" => match prompts(shell, cx).into_iter().next() {
            Some((_, dialog)) => {
                dialog.update(cx, |dialog, cx| dialog.reject(cx));
                "ok".into()
            }
            None => "error no-dialog".into(),
        },
        // Presses OK on the open credentials prompt as it is.
        // The notification list, oldest first: "LEVEL|TEXT" (the Qt driver's command).
        "notices" => {
            let shell = shell.read(cx);
            let items: Vec<String> = shell.notices.iter().map(|n| format!("{}|{}", n.level_name(), n.text)).collect();
            format!("ok {}", items.join("\u{1f}"))
        }
        "dialog-accept" => match prompts(shell, cx).into_iter().next() {
            Some((_, dialog)) => {
                dialog.update(cx, |dialog, cx| dialog.accept(cx));
                "ok".into()
            }
            None => "error no-dialog".into(),
        },
        "connect" => shell.update(cx, |shell, cx| {
            let Some(Selection::Profile(id)) = shell.find(rest) else { return format!("error no-item {rest}") };
            shell.reveal(&Selection::Profile(id.clone()));
            shell.select(Selection::Profile(id.clone()));
            match shell.connect_profile(&id, cx) {
                Ok(()) => "ok".into(),
                Err(e) => format!("error {e}"),
            }
        }),
        "sessions" => {
            let shell = shell.read(cx);
            // "<count> <active>" then each tab's title.
            // The session panel's tabs (a fullscreen session's has left it).
            let panel = shell.panel_tabs();
            let titles: Vec<&str> = panel.iter().map(|&i| shell.sessions[i].caption.as_str()).collect();
            let active = shell.active_session.and_then(|a| panel.iter().position(|&i| i == a));
            format!("ok {} {}|{}", panel.len(), active.map(|i| i.to_string()).unwrap_or("-".into()), titles.join("|"))
        }
        "session-state" => {
            let shell = shell.read(cx);
            match current_tab(shell) {
                Some(tab) => format!("ok {} {}", tab.protocol, tab.describe(cx)),
                None => "error no-session".into(),
            }
        }
        "raise" => match raise(window, cx) {
            Ok(()) => "ok".into(),
            Err(e) => format!("error {e}"),
        },
        "session-stats" => {
            let shell = shell.read(cx);
            match current_tab(shell) {
                Some(tab) => format!("ok {}", tab.stats(cx)),
                None => "error no-session".into(),
            }
        }
        "session-text" => {
            let shell = shell.read(cx);
            match shell.active_session.and_then(|i| shell.sessions.get(i)).map(|t| &t.view) {
                Some(crate::sessions::View::Terminal(view)) => format!("ok {}", view.read(cx).text().join("\u{1f}")),
                _ => "error no-terminal".into(),
            }
        }
        "type" => {
            let (view, desktop) = {
                let shell = shell.read(cx);
                let tab = shell.active_session.and_then(|i| shell.sessions.get(i));
                match tab.map(|t| &t.view) {
                    Some(crate::sessions::View::Terminal(view)) => (Some(view.clone()), None),
                    Some(crate::sessions::View::Desktop(view)) => (None, Some(view.clone())),
                    None => (None, None),
                }
            };
            let text = rest.replace("\\n", "\n");
            if let Some(view) = view {
                return view.update(cx, |view, _| {
                    let mut result = Ok(());
                    for (i, line) in text.split('\n').enumerate() {
                        if i > 0 {
                            result = result.and(view.send_key(cmremote_terminal::Key::Enter, 0));
                        }
                        if !line.is_empty() {
                            result = result.and(view.send_text(line));
                        }
                    }
                    match result {
                        Ok(()) => "ok".into(),
                        Err(e) => format!("error {e}"),
                    }
                });
            }
            match desktop.as_ref().and_then(|v| v.read(cx).session()) {
                Some(session) => {
                    crate::sessions::type_into_desktop(session, &text);
                    "ok".into()
                }
                None => "error no-session".into(),
            }
        }
        // A click at desktop coordinates: button 1 left, 3 right.
        // VncCertificateDialog for a fixed certificate (the fixture's changes at each start),
        // with the reason the verifier gives for it; the answer is discarded.
        // The in-session RDP prompt (RdpWorker::credentialsRequired); the answer is discarded.
        "credential-request" if words.len() >= 3 => {
            let endpoint = rest.splitn(2, ' ').nth(1).unwrap_or_default().to_string();
            let request = crate::credentials::Request::Rdp { endpoint, username: words[1].to_string(), domain: String::new(), clipboard_option: false };
            let bounds = shell.read(cx).window_bounds;
            let parity = shell.read(cx).parity;
            if crate::credentials::open(bounds, request, parity, cx).is_some() { "ok".into() } else { "error open".into() }
        }
        "certificate-review" if words.len() == 4 || words.len() == 5 => {
            use cmremote_remote_protocols::{verify_certificate, Certificate, CertificateReview};
            let read = |path: &str| std::fs::read(path).ok().and_then(|der| Certificate::describe(&der));
            let Some(certificate) = read(words[1]) else { return "error certificate".into() };
            let previous = match words.get(4) {
                Some(path) => match read(path) {
                    Some(previous) => Some(previous),
                    None => return "error previous".into(),
                },
                None => None,
            };
            let port = words[3].parse().unwrap_or(0);
            let (_, reason) = verify_certificate(words[2], &certificate.der, &[], &[]);
            let review = CertificateReview { certificate, previous, reason };
            let host = words[2].to_string();
            let opened = shell.update(cx, |shell, cx| shell.certificate_dialog(&host, port, &review, cx).is_some());
            if opened { "ok".into() } else { "error open".into() }
        }
        // Clicks the open message box's button with that object name (vncTrustAlways).
        "click" if words.len() == 2 => {
            use crate::message_box::Button;
            let Some((_, message)) = crate::message_box::current(cx) else { return format!("error no-button {}", words[1]) };
            let Some(button) = Button::all().into_iter().find(|b| b.name() == words[1] && message.read(cx).has(*b)) else {
                return format!("error no-button {}", words[1]);
            };
            message.update(cx, |message, cx| message.press(button, cx));
            "ok".into()
        }
        "click" if words.len() == 4 => {
            let (Ok(x), Ok(y), Ok(button)) = (words[1].parse::<u32>(), words[2].parse::<u32>(), words[3].parse::<u8>()) else { return "error click".into() };
            let bit = if button == 3 { 4 } else { 1 };
            let shell = shell.read(cx);
            match shell.active_session.and_then(|i| shell.sessions.get(i)).and_then(|t| t.desktop_session(cx)) {
                Some(session) => {
                    session.pointer(x, y, 0, 0, 0);
                    session.pointer(x, y, bit, 0, 0);
                    session.pointer(x, y, 0, bit, 0);
                    "ok".into()
                }
                None => "error no-desktop".into(),
            }
        }
        // Mouse capture of the current desktop session (simulated: the pointer is untouched).
        "pointer-capture" | "capture-state" | "capture-motion" | "capture-click" | "capture-chord" => {
            let view = {
                let shell = shell.read(cx);
                match current_tab(shell).map(|tab| &tab.view) {
                    Some(crate::sessions::View::Desktop(view)) => view.clone(),
                    _ => return "error no-desktop".into(),
                }
            };
            let result = window.update(cx, |_, window, cx| {
                view.update(cx, |view, cx| match (command, words.get(1).copied()) {
                    ("pointer-capture", Some(state @ ("on" | "off"))) => {
                        view.set_pointer_captured(state == "on", window, cx);
                        "ok".to_string()
                    }
                    ("capture-state", _) => format!("ok {}", view.capture_state()),
                    ("capture-motion", Some(dx)) => match (dx.parse::<f64>(), words.get(2).and_then(|dy| dy.parse::<f64>().ok())) {
                        (Ok(dx), Some(dy)) => {
                            view.capture_motion(dx, dy);
                            "ok".to_string()
                        }
                        _ => "error motion".to_string(),
                    },
                    ("capture-click", _) => {
                        view.parity_button(MouseButton::Left, true);
                        view.parity_button(MouseButton::Left, false);
                        "ok".to_string()
                    }
                    // Control+Option pressed and released (DesktopView::captureChord).
                    ("capture-chord", _) => {
                        use cmremote_remote_view::input::qt;
                        view.parity_keys(&[(qt::META, true), (qt::ALT, true), (qt::ALT, false), (qt::META, false)], window, cx);
                        "ok".to_string()
                    }
                    _ => format!("error usage {command}"),
                })
            });
            result.unwrap_or_else(|e| format!("error window {e}"))
        }
        // IdleTimeout::configure's test interval for sessions armed from now on (0: minutes).
        // The current session's status label text (SessionPane::statusDetail), even while hidden.
        "session-status" => {
            let shell = shell.read(cx);
            match current_tab(shell) {
                Some(tab) => format!("ok {}", tab.status(cx).unwrap_or_default()),
                None => "error no-session".into(),
            }
        }
        // The UI font's advance of TEXT (QFontMetrics::horizontalAdvance), for layout checks.
        "text-width" if !rest.is_empty() => match crate::qtext::fonts(cx) {
            Some(fonts) => format!("ok {}", fonts.width(rest, crate::qtext::Weight::Regular, cmremote_theme::font::SIZE)),
            None => "error fonts".into(),
        },
        "idle-interval" if words.len() == 2 => match words[1].parse::<u64>() {
            Ok(ms) => {
                cmremote_remote_view::set_idle_interval(ms);
                "ok".into()
            }
            Err(_) => "error interval".into(),
        },
        "key" if words.len() == 2 => {
            let shell = shell.read(cx);
            let Some((scancode, keysym)) = cmremote_remote_protocols::keys::lookup(words[1]) else { return "error key".into() };
            match shell.active_session.and_then(|i| shell.sessions.get(i)).and_then(|t| t.desktop_session(cx)) {
                Some(session) => {
                    session.key(true, scancode, keysym);
                    session.key(false, scancode, keysym);
                    "ok".into()
                }
                None => "error no-desktop".into(),
            }
        }
        // Session clipboard sharing against the app's private clipboard (parity runs never
        // touch the user's). "clipboard-focus on" treats the open desktop session as focused
        // in an active window, since the parity app is never focused.
        "clipboard-focus" if words.len() == 2 => shell.update(cx, |shell, cx| {
            shell.parity_clipboard_focus = words[1] == "on";
            shell.refresh_clipboard_focus(None, cx);
            "ok".into()
        }),
        "clipboard-set" => shell.update(cx, |shell, cx| {
            shell.parity_clipboard(Some(rest.replace("\\n", "\n")), cx);
            "ok".into()
        }),
        "clipboard-get" => shell.update(cx, |shell, cx| match shell.parity_clipboard(None, cx) {
            Some(text) => format!("ok {}", text.replace('\n', "\\n")),
            None => "error empty".into(),
        }),
        // "<sharing> <owner>" for the open session: whether it shares and owns the route.
        "clipboard-state" => {
            let shell = shell.read(cx);
            match current_tab(shell) {
                Some(tab) => format!("ok {} {}", shell.clipboard_sharing(tab.id), shell.clipboard_owner() == Some(tab.id)),
                None => "error no-session".into(),
            }
        }
        // The remote cursor and whether the desktop view shows it (L5).
        "remote-cursor" => match active_desktop(shell, cx) {
            Some(view) => format!("ok {}", view.read(cx).cursor_state()),
            None => "error no-desktop".into(),
        },
        // Moves the pointer over the presented desktop's centre or outside the session.
        "hover" if words.len() == 2 => {
            let Some(view) = active_desktop(shell, cx) else { return "error no-desktop".into() };
            let position = match words[1] {
                "desktop" => match view.read(cx).desktop_center() {
                    Some(point) => point,
                    None => return "error no-frame".into(),
                },
                "outside" => point(px(5.), px(5.)),
                _ => return "error hover".into(),
            };
            let event = PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: None, modifiers: Modifiers::default() });
            let _ = window.update(cx, |_, window, cx| {
                window.dispatch_event(event, cx);
            });
            format!("ok {}", view.read(cx).cursor_state())
        }
        // Key presses through the window's own event dispatch to the focused desktop view
        // (the view's Qt key handling, not the session directly): "key-event KEY [CHAR]"
        // with GPUI key names; Shift+ prefixes add the modifier.
        "key-event" if words.len() >= 2 => {
            let Some(view) = active_desktop(shell, cx) else { return "error no-desktop".into() };
            let (mut spec, char_) = (words[1], words.get(2).map(|c| c.to_string()));
            let mut modifiers = Modifiers::default();
            if let Some(rest) = spec.strip_prefix("shift+") {
                modifiers.shift = true;
                spec = rest;
            }
            let keystroke = Keystroke { modifiers, key: spec.to_string(), key_char: char_ };
            let _ = window.update(cx, |_, window, cx| {
                let focus = view.read(cx).focus_handle().clone();
                window.focus(&focus, cx);
                if modifiers.shift {
                    let shifted = Modifiers { shift: true, ..Default::default() };
                    window.dispatch_event(PlatformInput::ModifiersChanged(ModifiersChangedEvent { modifiers: shifted, capslock: Default::default() }), cx);
                }
                window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent { keystroke: keystroke.clone(), is_held: false, prefer_character_input: false }), cx);
                window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
                if modifiers.shift {
                    window.dispatch_event(PlatformInput::ModifiersChanged(ModifiersChangedEvent { modifiers: Modifiers::default(), capslock: Default::default() }), cx);
                }
            });
            "ok".into()
        }
        // A digest of the desktop framebuffer, to observe remote changes.
        "frame-hash" => {
            let shell = shell.read(cx);
            match shell.active_session.and_then(|i| shell.sessions.get(i)).and_then(|t| t.desktop_session(cx)) {
                Some(session) => {
                    use std::hash::{Hash, Hasher};
                    let fb = session.framebuffer();
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    fb.pixels().hash(&mut hasher);
                    format!("ok {:016x}", hasher.finish())
                }
                None => "error no-desktop".into(),
            }
        }
        "disconnect" => shell.update(cx, |shell, cx| match shell.active_session {
            Some(index) => {
                shell.close_session(index, cx);
                "ok".into()
            }
            None => "error no-session".into(),
        }),
        "close-popups" => shell.update(cx, |shell, cx| {
            if shell.modal {
                shell.close_options(cx);
                shell.cancel_folder_connect();
                shell.close_credentials(cx);
                // QWidget::close rejects the file password prompt: the unlock request ends.
                shell.cancel_file_unlock(cx);
            }
            shell.menu = None;
            cx.notify();
            "ok".into()
        }),
        // As the Qt driver lists them: the open prompt first, then the main window.
        "windows" => {
            let frame = |b: Bounds<Pixels>| format!("{},{},{},{}", f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height));
            let Ok(main) = window.update(cx, |_, window, _| window.bounds()) else { return "error no-window".into() };
            let mut out = Vec::new();
            for (handle, dialog) in prompts(shell, cx) {
                if let Ok(bounds) = handle.update(cx, |_, window, _| window.bounds()) {
                    let dialog = dialog.read(cx);
                    out.push(format!("{}|{}|{}", dialog.class(), dialog.title(), frame(bounds)));
                }
            }
            if let Some((handle, _)) = crate::rename::current(cx) {
                if let Ok(bounds) = handle.update(cx, |_, window, _| window.bounds()) {
                    out.push(format!("QInputDialog|Rename tab|{}", frame(bounds)));
                }
            }
            if let Some((handle, message)) = crate::message_box::current(cx) {
                if let Ok(bounds) = handle.update(cx, |_, window, _| window.bounds()) {
                    out.push(format!("QMessageBox|{}|{}", message.read(cx).title(), frame(bounds)));
                }
            }
            out.push(format!("MainWindow|CMRemote|{}", frame(main)));
            format!("ok {}", out.join(";"))
        }
        "capture" if !rest.is_empty() => capture(window, rest, cx),
        "quit" => {
            cx.quit();
            "ok".into()
        }
        _ => format!("error unknown {command}"),
    }
}

/// The session commands' session: the panel's open tab, else the first fullscreen one.
fn current_tab(shell: &Shell) -> Option<&crate::sessions::SessionTab> {
    let fullscreen = || shell.fullscreen_ids().first().and_then(|&id| shell.sessions.iter().find(|tab| tab.id == id));
    shell.active_session.and_then(|i| shell.sessions.get(i)).or_else(fullscreen)
}

/// Crops a saved capture of a window `width` points wide to a rect in points.
#[cfg(feature = "parity")]
fn crop(path: &str, x: f32, y: f32, w: f32, h: f32, width: f32) -> String {
    let Ok(image) = image::open(path) else { return "error crop-open".into() };
    let scale = image.width() as f32 / width;
    let (x, y) = ((x * scale).round().max(0.) as u32, (y * scale).round().max(0.) as u32);
    let (w, h) = ((w * scale).round() as u32, (h * scale).round() as u32);
    match image.crop_imm(x, y, w, h).save(path) {
        Ok(()) => "ok".into(),
        Err(e) => format!("error save {e}"),
    }
}

#[cfg(feature = "parity")]
fn capture(window: AnyWindowHandle, path: &str, cx: &mut App) -> String {
    let result = window.update(cx, |_, window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        window.render_to_image()
    });
    match result {
        Ok(Ok(image)) => match image.save(path) {
            Ok(()) => "ok".into(),
            Err(e) => format!("error save {e}"),
        },
        Ok(Err(e)) => format!("error render {e}"),
        Err(e) => format!("error window {e}"),
    }
}

#[cfg(not(feature = "parity"))]
fn crop(_: &str, _: f32, _: f32, _: f32, _: f32, _: f32) -> String {
    "error capture needs the parity feature".into()
}

#[cfg(not(feature = "parity"))]
fn capture(_: AnyWindowHandle, _: &str, _: &mut App) -> String {
    "error capture needs the parity feature".into()
}

/// The open credential prompts: a session's VNC prompt (application-modal, so it is on
/// top), then the main window's RDP or SSH prompt.
fn prompts(shell: &Entity<Shell>, cx: &App) -> Vec<(AnyWindowHandle, Entity<crate::credentials::CredentialsDialog>)> {
    let mut out: Vec<_> = shell.read(cx).vnc_prompt().into_iter().collect();
    out.extend(crate::credentials::current(cx));
    out
}

fn active_desktop(shell: &Entity<Shell>, cx: &App) -> Option<Entity<cmremote_remote_view::RemoteDesktopView>> {
    let shell = shell.read(cx);
    match shell.active_session.and_then(|i| shell.sessions.get(i)).map(|t| &t.view) {
        Some(crate::sessions::View::Desktop(view)) => Some(view.clone()),
        _ => None,
    }
}
