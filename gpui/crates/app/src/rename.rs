//! "Rename tab" (MainWindow::renamePane): a window-modal QInputDialog with the label
//! "Name:", the tab's title selected in its line edit, and Cancel / OK.
//!
//! Layout as Qt lays it out (the driver's `widgets QInputDialog`): 200 × 98, the label
//! at (11, 11, 178, 16), the edit at (11, 33, 178, 24), Cancel at (23, 63) and the
//! default OK at (109, 63), 80 × 24.

use crate::lineedit::{self, LineEdit};
use crate::options::{at, label, push_button};
use cmremote_theme::{font, CmTheme};
use gpui_kit::*;

pub const SIZE: (f32, f32) = (200., 98.);

/// textValueSelected (Some) or rejected (None).
pub struct Finished(pub Option<String>);

impl EventEmitter<Finished> for RenameDialog {}

pub struct RenameDialog {
    edit: Entity<LineEdit>,
    _events: Subscription,
}

impl RenameDialog {
    pub fn new(title: &str, cx: &mut Context<Self>) -> Self {
        let title = title.to_string();
        let edit = cx.new(|cx| {
            let mut edit = LineEdit::new(cx);
            edit.set_text(title, cx);
            // QInputDialog selects the initial text.
            edit.select_whole(cx);
            edit
        });
        let events = cx.subscribe(&edit, |this, _, event, cx| match event {
            lineedit::Event::Submit => this.accept(cx),
            lineedit::Event::Cancel => this.reject(cx),
            _ => {}
        });
        Self { edit, _events: events }
    }

    pub fn edit(&self) -> &Entity<LineEdit> {
        &self.edit
    }

    pub fn accept(&mut self, cx: &mut Context<Self>) {
        let text = self.edit.read(cx).text().to_string();
        cx.emit(Finished(Some(text)));
    }

    pub fn reject(&mut self, cx: &mut Context<Self>) {
        cx.emit(Finished(None));
    }
}

impl Render for RenameDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = *CmTheme::get(cx);
        div()
            .id("rename-tab")
            .relative()
            .size_full()
            .bg(p.window)
            .font_family(font::FAMILY)
            .text_size(px(font::SIZE))
            .child(label(11., 11., 178., 16., "Name:", &p, false))
            .child(at(11., 33., 178., 24.).child(self.edit.clone()))
            .child(push_button("cancel", 23., 63., "Cancel", false, true, &p).on_click(cx.listener(|this, _, _, cx| this.reject(cx))))
            .child(push_button("ok", 109., 63., "OK", true, true, &p).on_click(cx.listener(|this, _, _, cx| this.accept(cx))))
    }
}

/// The open dialog, for the parity driver and the main window.
#[derive(Default)]
pub struct RenameWindow(pub Option<(AnyWindowHandle, Entity<RenameDialog>)>);

impl Global for RenameWindow {}

pub fn current(cx: &App) -> Option<(AnyWindowHandle, Entity<RenameDialog>)> {
    cx.try_global::<RenameWindow>().and_then(|w| w.0.clone())
}

/// A sheet of `main`: centered horizontally at its top edge (GPUI has no sheets).
pub fn open(main: Bounds<Pixels>, title: &str, parity: bool, cx: &mut App) -> Option<Entity<RenameDialog>> {
    close(cx);
    let entity = cx.new(|cx| RenameDialog::new(title, cx));
    let (w, h) = SIZE;
    let origin = point(main.origin.x + px(((f32::from(main.size.width) - w) / 2.).floor()), main.origin.y);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds { origin, size: size(px(w), px(h)) })),
        titlebar: None,
        is_resizable: false,
        is_minimizable: false,
        focus: !parity,
        show: !parity,
        ..Default::default()
    };
    let view = entity.clone();
    let handle = gpui_kit::open_window(options, cx, move |_, _| view).ok()?.0;
    let focus = entity.read(cx).edit.read(cx).focus_handle().clone();
    let _ = handle.update(cx, |_, window, cx| window.focus(&focus, cx));
    cx.set_global(RenameWindow(Some((handle, entity.clone()))));
    Some(entity)
}

pub fn close(cx: &mut App) {
    if let Some((handle, _)) = current(cx) {
        cx.set_global(RenameWindow(None));
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
}
