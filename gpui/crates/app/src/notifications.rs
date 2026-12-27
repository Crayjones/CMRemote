//! The Notifications pane (NotificationsPane.ui + MainWindow::notification /
//! updateNotificationDetails): a horizontal splitter with the details of the
//! selected notice (icon, "Level · ISO date" label, the message in a read-only
//! QPlainTextEdit) beside the QListWidget of notices ("HH:mm:ss  message"),
//! newest current and selected.

use crate::fusion;
use crate::icons;
use crate::qtext::{self, Align, Weight};
use crate::shell::{dock_area, BottomArea, Ctx, Pane, Shell};
use cmremote_theme::metrics as m;
use gpui_kit::*;

/// MainWindow::Notice.
#[derive(Clone, Copy, PartialEq)]
pub enum Level {
    Information,
    Warning,
    Error,
}

#[derive(Clone)]
pub struct Notice {
    pub level: Level,
    pub time: chrono::DateTime<chrono::Local>,
    pub text: String,
}

impl Notice {
    pub fn information(text: String) -> Self {
        Self { level: Level::Information, time: chrono::Local::now(), text }
    }

    pub fn warning(text: String) -> Self {
        Self { level: Level::Warning, time: chrono::Local::now(), text }
    }

    /// MainWindow::fail's notice.
    pub fn error(text: String) -> Self {
        Self { level: Level::Error, time: chrono::Local::now(), text }
    }

    /// Information uses the themed StatusInformation icon. Warnings and errors use
    /// style()->standardIcon(SP_MessageBoxWarning / SP_MessageBoxCritical), the Cocoa
    /// platform theme's alert images.
    fn icon(&self, mode: icons::Mode, filter: icons::Filter, ctx: &Ctx, cx: &mut App) -> AnyElement {
        let alert = match self.level {
            Level::Information => {
                return match filter {
                    icons::Filter::Nearest => ctx.item_icon("original/StatusInformation_16x.png", true, mode, cx),
                    icons::Filter::Smooth => ctx.icon_mode("original/StatusInformation_16x.png", true, mode, cx),
                }
            }
            Level::Warning => crate::message_box::Icon::Warning,
            Level::Error => crate::message_box::Icon::Critical,
        };
        match crate::message_box::alert_image(alert, icons::ICON, ctx.scale, mode, cx) {
            Some(image) => img(image).size_full().into_any_element(),
            None => div().into_any_element(),
        }
    }

    /// The item's level data (Qt::UserRole + 2).
    pub fn level_name(&self) -> &'static str {
        match self.level {
            Level::Information => "Information",
            Level::Warning => "Warning",
            Level::Error => "Error",
        }
    }

    /// notificationDate: level + " · " + Qt::ISODateWithMs.
    fn date(&self) -> String {
        format!("{} · {}", self.level_name(), self.time.format("%Y-%m-%dT%H:%M:%S%.3f"))
    }
}

fn at(x: f32, y: f32, w: f32, h: f32) -> Div {
    div().absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h))
}

/// notificationDetailsLayout: margins 5, 3, 5, 3 and spacing 2; the heading
/// row inherits that spacing.
const MARGIN_X: f32 = 5.;
const MARGIN_Y: f32 = 3.;
const SPACING: f32 = 2.;
/// notificationSplitter->setSizes({226, 899}).
const DETAILS_WIDTH: f32 = 226.;
/// QPlainTextEdit's document margin.
const DOCUMENT_MARGIN: f32 = 4.;

pub fn pane(shell: &Shell, ctx: &Ctx, area: &BottomArea, cx: &mut App) -> Div {
    let p = ctx.p;
    let inner_w = area.width - 2.;
    let inner_h = area.height - 2. - m::DOCK_TITLE;
    let current = shell.notices.last();
    // The splitter keeps the details at their minimum size when 226 px is less:
    // the margins, the 16 px icon and the date label's integer width.
    let date = current.map(Notice::date);
    let date_width = date
        .as_deref()
        .and_then(|date| qtext::fonts(cx).map(|fonts| fonts.width(date, Weight::Italic, cmremote_theme::font::SIZE).ceil()))
        .unwrap_or(0.);
    let details_w = DETAILS_WIDTH.max(2. * MARGIN_X + icons::ICON + SPACING + date_width);
    let list_x = details_w + m::SPLITTER;
    let list_w = inner_w - list_x;

    let mut details = at(0., 0., details_w, inner_h).bg(p.window);
    if let (Some(notice), Some(date)) = (current, date) {
        let heading_h = icons::ICON;
        let text_y = MARGIN_Y + heading_h + SPACING;
        let text_w = details_w - 2. * MARGIN_X;
        let text_h = inner_h - text_y - MARGIN_Y;
        details = details
            .child(at(MARGIN_X, MARGIN_Y, icons::ICON, icons::ICON).child(notice.icon(icons::Mode::Normal, icons::Filter::Smooth, ctx, cx)))
            .child(
                at(MARGIN_X + icons::ICON + SPACING, MARGIN_Y - 0.5, date_width, heading_h)
                    .child(qtext::text(date, p.placeholder_text, Weight::Italic, Align::Left, false).size_full()),
            )
            .child(
                at(MARGIN_X, text_y, text_w, text_h).bg(p.base).overflow_hidden().child(
                    at(DOCUMENT_MARGIN, DOCUMENT_MARGIN, text_w - 2. * DOCUMENT_MARGIN, text_h - DOCUMENT_MARGIN)
                        .child(qtext::paragraph(notice.text.clone(), p.text, Weight::Regular, Align::Left).size_full()),
                ),
            );
    }

    let mut list = at(list_x, 0., list_w, inner_h).bg(p.base).overflow_hidden();
    let selected_mode = icons::Mode::Selected(icons::Mode::rgb(p.highlight));
    for (index, notice) in shell.notices.iter().enumerate() {
        let selected = index + 1 == shell.notices.len();
        let mut row = at(0., index as f32 * m::TREE_ROW, list_w, m::TREE_ROW);
        if selected {
            row = row.bg(p.highlight);
        }
        let mode = if selected { selected_mode } else { icons::Mode::Normal };
        let color = if selected { p.highlighted_text } else { p.text };
        row = row.child(at(3., 1., icons::ICON, icons::ICON).child(notice.icon(mode, icons::Filter::Nearest, ctx, cx)));
        row = row
            .child(
                at(25., -1., list_w - 25. - 3., m::TREE_ROW)
                    .child(qtext::text(format!("{}  {}", notice.time.format("%H:%M:%S"), notice.text), color, Weight::Regular, Align::Left, true).size_full()),
            );
        list = list.child(row);
    }

    let contents = div()
        .size_full()
        .child(details)
        .child(at(details_w, 0., m::SPLITTER, inner_h).bg(p.window))
        .child(fusion::splitter_grip_vertical(details_w, 0., m::SPLITTER, inner_h))
        .child(list);
    dock_area(p, 0., area.y, area.width, area.height, "Notifications", shell.focused == Pane::Notifications, contents, cx)
}
