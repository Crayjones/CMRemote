//! QLineEdit as theme.qss styles it: `QLineEdit { background: palette(base);
//! color: palette(text); border: 1px solid palette(mid); padding: 2px; }` and
//! `QLineEdit:focus { border-color: palette(highlight); }` on Fusion.
//!
//! Geometry is QLineEdit::paintEvent's: the line rectangle is the contents
//! (border 1 + padding 2), 16 px tall and vertically centered with integer math
//! ((18 − 16 + 1) / 2 = 1). Horizontally Qt draws 1 px inside the contents on both
//! sides (measured against the reference captures: text, clip and scrolling all
//! use a 4 px inset from the frame), not QLineEditPrivate's nominal 2. Text is scrolled
//! horizontally the way QLineEdit keeps the cursor visible, and drawn with
//! `qtext` (Qt's shaping and glyph placement). Placeholder text is elided at the
//! right and drawn in the QSS text color at half alpha. Password mode echoes
//! U+25CF, Fusion's SH_LineEdit_PasswordCharacter.
//!
//! Editing goes through GPUI's text input handler (typing, IME, the macOS
//! text-input protocol), with key bindings scoped to [`CONTEXT`].

use crate::fusion;
use crate::qtext::{self, Weight, ASCENT, DESCENT};
use cmremote_theme::{font, CmTheme};
use gpui_kit::*;
use std::ops::Range;

actions!(
    cm_line_edit,
    [Backspace, Delete, Left, Right, SelectLeft, SelectRight, SelectAll, Home, End, SelectHome, SelectEnd, Paste, Copy, Cut, Submit, Cancel, FocusNext, FocusPrevious]
);

/// The key context of a focused line edit.
pub const CONTEXT: &str = "CmLineEdit";
const PASSWORD_CHARACTER: char = '\u{25CF}';
/// QFontMetrics::height() of the 13 px UI font (ascent 13 + descent 3).
const LINE: f32 = 16.;

/// QLineEdit's default key bindings on macOS, scoped to a focused line edit.
pub fn bind_keys(cx: &mut App) {
    let c = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, c),
        KeyBinding::new("delete", Delete, c),
        KeyBinding::new("left", Left, c),
        KeyBinding::new("right", Right, c),
        KeyBinding::new("shift-left", SelectLeft, c),
        KeyBinding::new("shift-right", SelectRight, c),
        KeyBinding::new("cmd-a", SelectAll, c),
        KeyBinding::new("home", Home, c),
        KeyBinding::new("end", End, c),
        KeyBinding::new("cmd-left", Home, c),
        KeyBinding::new("cmd-right", End, c),
        KeyBinding::new("up", Home, c),
        KeyBinding::new("down", End, c),
        KeyBinding::new("shift-home", SelectHome, c),
        KeyBinding::new("shift-end", SelectEnd, c),
        KeyBinding::new("shift-cmd-left", SelectHome, c),
        KeyBinding::new("shift-cmd-right", SelectEnd, c),
        KeyBinding::new("cmd-v", Paste, c),
        KeyBinding::new("cmd-c", Copy, c),
        KeyBinding::new("cmd-x", Cut, c),
        KeyBinding::new("enter", Submit, c),
        KeyBinding::new("escape", Cancel, c),
        KeyBinding::new("tab", FocusNext, c),
        KeyBinding::new("shift-tab", FocusPrevious, c),
    ]);
}

/// What a line edit asks its dialog to do.
pub enum Event {
    /// Return or Enter: the dialog's default button.
    Submit,
    /// Escape: the dialog's reject.
    Cancel,
    /// Tab and Shift-Tab: the dialog's focus chain.
    FocusNext,
    FocusPrevious,
}

impl EventEmitter<Event> for LineEdit {}

pub struct LineEdit {
    text: String,
    placeholder: SharedString,
    password: bool,
    enabled: bool,
    read_only: bool,
    /// Byte offsets into `text`; the cursor is the end unless `reversed`.
    selection: Range<usize>,
    reversed: bool,
    marked: Option<Range<usize>>,
    focus: FocusHandle,
    /// QLineEditPrivate::hscroll, kept between paints as Qt keeps it.
    hscroll: f32,
    selecting: bool,
    /// The edit's bounds at the last paint (mouse and IME positions).
    bounds: Option<Bounds<Pixels>>,
}

impl LineEdit {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            text: String::new(),
            placeholder: SharedString::default(),
            password: false,
            enabled: true,
            read_only: false,
            selection: 0..0,
            reversed: false,
            marked: None,
            focus: cx.focus_handle(),
            hscroll: 0.,
            selecting: false,
            bounds: None,
        }
    }

    pub fn placeholder(mut self, text: impl Into<SharedString>) -> Self {
        self.placeholder = text.into();
        self
    }

    pub fn password(mut self) -> Self {
        self.password = true;
        self
    }

    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// QLineEdit::setText: replaces the text and puts the cursor at the end.
    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.text = text.into();
        self.selection = self.text.len()..self.text.len();
        self.reversed = false;
        self.marked = None;
        cx.notify();
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// QLineEdit::selectAll (the cursor ends up at the end).
    pub fn select_whole(&mut self, cx: &mut Context<Self>) {
        self.selection = 0..self.text.len();
        self.reversed = false;
        cx.notify();
    }

    /// Clears the text and overwrites the old buffer (QLineEdit::clear on secrets).
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        let mut old = std::mem::take(&mut self.text).into_bytes();
        old.iter_mut().for_each(|b| *b = 0);
        self.selection = 0..0;
        self.marked = None;
        self.hscroll = 0.;
        cx.notify();
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    fn editable(&self) -> bool {
        self.enabled && !self.read_only
    }

    fn cursor(&self) -> usize {
        if self.reversed { self.selection.start } else { self.selection.end }
    }

    /// The text as drawn: password mode echoes one character per character.
    fn display(&self) -> String {
        if self.password { std::iter::repeat_n(PASSWORD_CHARACTER, self.text.chars().count()).collect() } else { self.text.clone() }
    }

    /// A byte offset in `text` as a byte offset in `display()`.
    fn display_offset(&self, offset: usize) -> usize {
        if self.password { self.text[..offset].chars().count() * PASSWORD_CHARACTER.len_utf8() } else { offset }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selection = offset..offset;
        self.reversed = false;
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.reversed { self.selection.start = offset } else { self.selection.end = offset }
        if self.selection.end < self.selection.start {
            self.reversed = !self.reversed;
            self.selection = self.selection.end..self.selection.start;
        }
        cx.notify();
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.text[..offset].char_indices().next_back().map(|(i, _)| i).unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.text[offset..].chars().next().map(|c| offset + c.len_utf8()).unwrap_or(self.text.len())
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selection.is_empty() { self.move_to(self.previous_boundary(self.cursor()), cx) } else { self.move_to(self.selection.start, cx) }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.selection.is_empty() { self.move_to(self.next_boundary(self.selection.end), cx) } else { self.move_to(self.selection.end, cx) }
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor()), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.selection = 0..self.text.len();
        self.reversed = false;
        cx.notify();
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.text.len(), cx);
    }

    fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(0, cx);
    }

    fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.text.len(), cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selection.is_empty() {
            self.select_to(self.previous_boundary(self.cursor()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selection.is_empty() {
            self.select_to(self.next_boundary(self.cursor()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            // A single-line field: pasted text stops at the first line break.
            let line = text.split(['\n', '\r']).next().unwrap_or_default().to_string();
            self.replace_text_in_range(None, &line, window, cx);
        }
    }

    /// QLineEdit: no copy or cut in Password echo mode.
    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.password && !self.selection.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.text[self.selection.clone()].to_string()));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.password && !self.selection.is_empty() && self.editable() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.text[self.selection.clone()].to_string()));
            self.replace_text_in_range(None, "", window, cx);
        }
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8 = 0;
        let mut utf16 = 0;
        for c in self.text.chars() {
            if utf16 >= offset {
                break;
            }
            utf16 += c.len_utf16();
            utf8 += c.len_utf8();
        }
        utf8
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        self.text[..offset].chars().map(char::len_utf16).sum()
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range.start)..self.offset_from_utf16(range.end)
    }

    /// The text offset nearest to `x` (window coordinates) in the last painted line.
    fn offset_for_x(&self, x: f32, origin_x: f32, cx: &mut App) -> usize {
        let display = self.display();
        let Some(fonts) = qtext::fonts(cx) else { return 0 };
        let target = x - origin_x;
        let mut best = (0usize, f32::MAX);
        let mut offset = 0;
        loop {
            let width = fonts.width(&display[..self.display_offset(offset)], Weight::Regular, font::SIZE);
            let distance = (width - target).abs();
            if distance < best.1 {
                best = (offset, distance);
            }
            if offset >= self.text.len() {
                break;
            }
            offset = self.next_boundary(offset);
        }
        best.0
    }
}

impl EntityInputHandler for LineEdit {
    fn text_for_range(&mut self, range_utf16: Range<usize>, actual: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual.replace(self.range_to_utf16(&range));
        Some(self.text[range].to_string())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: self.range_to_utf16(&self.selection), reversed: self.reversed })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked = None;
    }

    fn replace_text_in_range(&mut self, range_utf16: Option<Range<usize>>, new: &str, _: &mut Window, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        let range = range_utf16.as_ref().map(|r| self.range_from_utf16(r)).or(self.marked.clone()).unwrap_or(self.selection.clone());
        // QLineEdit is one line: anything after a line break is dropped.
        let new = new.split(['\n', '\r']).next().unwrap_or_default();
        self.text.replace_range(range.clone(), new);
        let cursor = range.start + new.len();
        self.selection = cursor..cursor;
        self.reversed = false;
        self.marked = None;
        cx.notify();
    }

    fn replace_and_mark_text_in_range(&mut self, range_utf16: Option<Range<usize>>, new: &str, selected: Option<Range<usize>>, _: &mut Window, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        let range = range_utf16.as_ref().map(|r| self.range_from_utf16(r)).or(self.marked.clone()).unwrap_or(self.selection.clone());
        self.text.replace_range(range.clone(), new);
        self.marked = if new.is_empty() { None } else { Some(range.start..range.start + new.len()) };
        self.selection = selected
            .as_ref()
            .map(|r| {
                let r = self.range_from_utf16(&(r.start..r.end));
                range.start + r.start..range.start + r.end
            })
            .unwrap_or(range.start + new.len()..range.start + new.len());
        self.reversed = false;
        cx.notify();
    }

    fn bounds_for_range(&mut self, range_utf16: Range<usize>, bounds: Bounds<Pixels>, _: &mut Window, cx: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let range = self.range_from_utf16(&range_utf16);
        let display = self.display();
        let fonts = qtext::fonts(cx)?;
        let x0 = fonts.width(&display[..self.display_offset(range.start)], Weight::Regular, font::SIZE);
        let x1 = fonts.width(&display[..self.display_offset(range.end)], Weight::Regular, font::SIZE);
        let line = line_rect(self.bounds.unwrap_or(bounds));
        let left = f32::from(line.origin.x) - self.hscroll;
        Some(Bounds::from_corners(point(px(left + x0), line.origin.y), point(px(left + x1), line.origin.y + px(LINE))))
    }

    fn character_index_for_point(&mut self, point: Point<Pixels>, _: &mut Window, cx: &mut Context<Self>) -> Option<usize> {
        let origin_x = self.text_origin_x()?;
        let offset = self.offset_for_x(f32::from(point.x), origin_x, cx);
        Some(self.offset_to_utf16(offset))
    }

    fn accepts_text_input(&self, _: &mut Window, _: &mut Context<Self>) -> bool {
        self.editable()
    }
}

impl Focusable for LineEdit {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for LineEdit {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = *CmTheme::get(cx);
        let focused = self.focus.is_focused(window);
        // :focus needs keyboard focus, which an inactive window's widgets don't have.
        let border = if focused && window.is_window_active() { p.highlight } else { p.mid };
        let entity = cx.entity();
        let display = self.display();
        let cursor = self.display_offset(self.cursor());
        let selection = self.display_offset(self.selection.start)..self.display_offset(self.selection.end);
        let placeholder = if self.text.is_empty() { Some(self.placeholder.clone()) } else { None };
        let text_color = if self.enabled { p.text } else { p.disabled_text };
        let placeholder_color = fusion::qss_placeholder(p.text);
        let caret_color = Rgba { r: 1. - p.base.r, g: 1. - p.base.g, b: 1. - p.base.b, a: 1. };
        let mut hscroll = self.hscroll;
        let focus = self.focus.clone();
        let surface = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                entity.update(cx, |this, _| this.bounds = Some(bounds));
                if focused {
                    window.handle_input(&focus, ElementInputHandler::new(bounds, entity.clone()), cx);
                }
                // QLineEdit::paintEvent: the contents rectangle r is the QSS padding (2 px) inside
                // the border; the line rectangle is horizontalMargin (2 px) inside r, vertically
                // centered as (r.height − fmHeight + 1) / 2 in integer arithmetic. Qt clips to r.
                let line = line_rect(bounds);
                let clip = Bounds { origin: bounds.origin + point(px(2.), px(2.)), size: size(bounds.size.width - px(4.), bounds.size.height - px(4.)) };
                let width = f32::from(line.size.width);
                // The placeholder is drawn with AlignVCenter (QPainter::drawText), half a pixel
                // lower than the text QTextLayout draws at the line's top.
                let baseline = f32::from(line.origin.y) + ASCENT + if placeholder.is_some() { 0.5 } else { 0. };
                let Some(fonts) = qtext::fonts(cx) else { return };
                let (shaped, color, cursor_x, selected) = match &placeholder {
                    Some(placeholder) => {
                        let elided = fonts.elide(placeholder, Weight::Regular, font::SIZE, width);
                        (fonts.shape(&elided, Weight::Regular, font::SIZE), placeholder_color, 0., None)
                    }
                    None => {
                        let shaped = fonts.shape(&display, Weight::Regular, font::SIZE);
                        let cursor_x = fonts.width(&display[..cursor], Weight::Regular, font::SIZE).round();
                        let selected = (!selection.is_empty()).then(|| {
                            (fonts.width(&display[..selection.start], Weight::Regular, font::SIZE), fonts.width(&display[..selection.end], Weight::Regular, font::SIZE))
                        });
                        (shaped, text_color, cursor_x, selected)
                    }
                };
                // QLineEdit::paintEvent's horizontal scrolling for left-aligned text.
                let used = shaped.width.round() + 1.;
                if placeholder.is_some() || used <= width {
                    hscroll = 0.;
                } else if cursor_x - hscroll >= width {
                    hscroll = cursor_x - width + 1.;
                } else if cursor_x - hscroll < 0. && hscroll < used {
                    hscroll = cursor_x;
                } else if used - hscroll < width {
                    hscroll = used - width + 1.;
                }
                let origin = point(line.origin.x - px(hscroll), px(baseline));
                window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                    qtext::paint_line(window, &shaped, origin, Weight::Regular, font::SIZE, color.into());
                    if let (true, Some((x0, x1))) = (focused, selected) {
                        let rect = Bounds::from_corners(
                            point(origin.x + px(x0), line.origin.y),
                            point(origin.x + px(x1), line.origin.y + px(LINE)),
                        );
                        window.paint_quad(fill(rect, p.highlight));
                        window.with_content_mask(Some(ContentMask { bounds: rect }), |window| {
                            qtext::paint_line(window, &shaped, origin, Weight::Regular, font::SIZE, p.highlighted_text.into());
                        });
                    }
                });
                // QTextLayout::drawCursor: one pixel wide, ascent + descent tall, drawn with
                // RasterOp_NotDestination. GPUI has no raster ops; inverting the base color gives
                // the same pixels wherever the caret is over the background.
                if focused && selection.is_empty() {
                    let x = f32::from(line.origin.x) + cursor_x - hscroll;
                    let top = f32::from(line.origin.y);
                    let height = ((ASCENT + DESCENT) * 2.).round() / 2.;
                    window.paint_quad(fill(Bounds { origin: point(px(x), px(top)), size: size(px(1.), px(height)) }, caret_color));
                }
                entity.update(cx, |this, _| this.hscroll = hscroll);
            },
        )
        .size_full();

        div()
            .id("line-edit")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .size_full()
            .bg(p.base)
            .border_1()
            .border_color(border)
            .cursor(CursorStyle::IBeam)
            .child(surface)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(|_, _: &Submit, _, cx| cx.emit(Event::Submit)))
            .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(Event::Cancel)))
            .on_action(cx.listener(|_, _: &FocusNext, _, cx| cx.emit(Event::FocusNext)))
            .on_action(cx.listener(|_, _: &FocusPrevious, _, cx| cx.emit(Event::FocusPrevious)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    if !this.enabled {
                        return;
                    }
                    window.focus(&this.focus, cx);
                    let Some(origin_x) = this.text_origin_x() else { return };
                    let offset = this.offset_for_x(f32::from(event.position.x), origin_x, cx);
                    if event.modifiers.shift { this.select_to(offset, cx) } else { this.move_to(offset, cx) }
                    this.selecting = true;
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.selecting && event.pressed_button == Some(MouseButton::Left) {
                    let Some(origin_x) = this.text_origin_x() else { return };
                    let offset = this.offset_for_x(f32::from(event.position.x), origin_x, cx);
                    this.select_to(offset, cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.selecting = false))
    }
}

impl LineEdit {
    /// Where the text starts in window coordinates: the line rectangle's left edge − hscroll.
    fn text_origin_x(&self) -> Option<f32> {
        Some(f32::from(line_rect(self.bounds?).origin.x) - self.hscroll)
    }
}

/// The line rectangle inside the border (`inner` is the area the border encloses).
fn line_rect(inner: Bounds<Pixels>) -> Bounds<Pixels> {
    let r_height = f32::from(inner.size.height) - 4.;
    let vscroll = ((r_height - LINE + 1.) / 2.).trunc();
    Bounds {
        origin: inner.origin + point(px(4.), px(2. + vscroll)),
        size: size(inner.size.width - px(8.), px(LINE)),
    }
}
