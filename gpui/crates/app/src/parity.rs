//! Parity control: the line protocol of tools/parity/qt-driver/parity_driver.cpp
//! on a Unix socket, so tools/parity/capture.py drives both apps the same way.
//! `capture PATH` renders the window offscreen with GPUI's Metal renderer
//! (a covered or background window is captured without being shown).

use crate::shell::Shell;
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

fn run(line: &str, window: AnyWindowHandle, shell: &Entity<Shell>, cx: &mut App) -> String {
    let (command, rest) = line.split_once(' ').unwrap_or((line, ""));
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
        "grab" if words.len() == 3 => {
            let target = match words[1] {
                "MainWindow" => Some(window),
                "OptionsDialog" => crate::options::current(cx).map(|(handle, _)| handle),
                _ => None,
            };
            match target {
                Some(handle) => capture(handle, words[2], cx),
                None => format!("error no-window {}", words[1]),
            }
        }
        "close-popups" => shell.update(cx, |shell, cx| {
            if shell.modal {
                shell.close_options(cx);
            }
            shell.menu = None;
            cx.notify();
            "ok".into()
        }),
        "windows" => {
            let bounds = window.update(cx, |_, window, _| window.bounds()).ok();
            match bounds {
                Some(b) => format!(
                    "ok MainWindow|CMRemote|{},{},{},{}",
                    f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height)
                ),
                None => "error no-window".into(),
            }
        }
        "capture" if !rest.is_empty() => capture(window, rest, cx),
        "quit" => {
            cx.quit();
            "ok".into()
        }
        _ => format!("error unknown {command}"),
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
fn capture(_: AnyWindowHandle, _: &str, _: &mut App) -> String {
    "error capture needs the parity feature".into()
}
