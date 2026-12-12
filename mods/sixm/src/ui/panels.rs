//! The resources' text panels (`ui.show`: the chat box, a spawn menu) drawn
//! with egui rather than as the runner's text: the same rows and columns,
//! in a clear fixed-width font on a soft dark panel, the title as a band,
//! the chosen row (a chat box's typing line) marked as a field is, and
//! text shadowed so it reads over a bright game.
//!
//! A panel with no title (chat lines fading while the box is closed) has
//! only a faint backing, as FiveM's chat has.

use larp_mod_api::{Band, Panel, Surface};
use sixm_egui::egui::{self, Color32, FontId, Pos2, Rect, Stroke, vec2};

use super::browser::PINK;

/// The text's size, in points.
const SIZE: f32 = 15.0;
/// Space inside the panel's edge.
const PAD: f32 = 10.0;

fn colour(tone: larp_mod_api::Tone) -> Color32 {
    let [r, g, b] = crate::menu::rgb(tone);
    Color32::from_rgb(r, g, b)
}

/// How tall a row of `band` is, a row of text being `line` high.
fn height(band: &Band, line: f32) -> f32 {
    match band {
        Band::Head => line * 2.0,
        Band::Rule => line * 0.5,
        Band::Meter { thick, .. } => f32::from(*thick).max(2.0) + 6.0,
        Band::Title => line + 6.0,
        _ => line,
    }
}

/// Where a panel of `size` goes on `screen`.
fn place(surface: Surface, screen: Rect, size: egui::Vec2) -> Rect {
    let margin = (screen.width() * 0.015).max(16.0);
    let corner = match surface {
        Surface::Menu => egui::pos2(screen.left() + margin, screen.top() + screen.height() * 0.2),
        Surface::Hud => egui::pos2(screen.right() - margin - size.x, screen.top() + margin),
    };
    Rect::from_min_size(corner, size).round()
}

/// Text with a shadow under it.
fn shadowed(painter: &egui::Painter, at: Pos2, text: &str, font: &FontId, colour: Color32) {
    painter.text(
        at + vec2(1.0, 1.0),
        egui::Align2::LEFT_TOP,
        text,
        font.clone(),
        Color32::from_black_alpha(200),
    );
    painter.text(at, egui::Align2::LEFT_TOP, text, font.clone(), colour);
}

/// Draws `panel` where `surface` is.
pub fn paint(ui: &egui::Ui, surface: Surface, panel: &Panel) {
    if panel.rows.is_empty() {
        return;
    }
    let painter = ui.painter();
    let font = FontId::monospace(SIZE);
    let big = FontId::monospace(SIZE * 2.0);
    let cell = painter
        .layout_no_wrap("M".into(), font.clone(), Color32::WHITE)
        .size();
    let (column, line) = (cell.x, (cell.y * 1.3).round());
    let width = f32::from(panel.columns) * column + PAD * 2.0;
    let rows: f32 = panel.rows.iter().map(|r| height(&r.band, line)).sum();
    let rect = place(surface, ui.max_rect(), vec2(width, rows + PAD * 2.0));
    let titled = panel.rows.iter().any(|r| r.band == Band::Title);
    painter.rect_filled(
        rect,
        8.0,
        Color32::from_rgba_unmultiplied(10, 10, 14, if titled { 215 } else { 110 }),
    );
    if titled {
        painter.rect_stroke(
            rect,
            8.0,
            Stroke::new(1.0, Color32::from_white_alpha(28)),
            egui::StrokeKind::Inside,
        );
    }
    let painter = painter.with_clip_rect(rect);
    let left = rect.left() + PAD;
    let mut y = rect.top() + PAD;
    for row in &panel.rows {
        let h = height(&row.band, line);
        let band = Rect::from_min_size(
            egui::pos2(rect.left() + 4.0, y),
            vec2(rect.width() - 8.0, h),
        );
        let mut font = &font;
        let mut text_top = y + (h - cell.y) / 2.0;
        match row.band {
            Band::Title => {
                painter.rect_filled(band, 5.0, PINK.gamma_multiply(0.28));
            }
            Band::Selected => {
                painter.rect_filled(band, 5.0, Color32::from_white_alpha(22));
                painter.rect_stroke(
                    band,
                    5.0,
                    Stroke::new(1.0, PINK.gamma_multiply(0.8)),
                    egui::StrokeKind::Inside,
                );
            }
            Band::Rule => {
                painter.hline(
                    band.x_range(),
                    band.center().y,
                    Stroke::new(1.0, Color32::from_white_alpha(50)),
                );
            }
            Band::Head => {
                font = &big;
                text_top = y;
            }
            Band::Meter {
                fill,
                colour: (r, g, b),
                thick,
            } => {
                let bar = Rect::from_min_size(
                    egui::pos2(left, y + 3.0),
                    vec2(rect.width() - PAD * 2.0, f32::from(thick).max(2.0)),
                );
                painter.rect_filled(bar, 2.0, Color32::from_white_alpha(30));
                let done = Rect::from_min_size(
                    bar.min,
                    vec2(bar.width() * fill.clamp(0.0, 1.0), bar.height()),
                );
                painter.rect_filled(done, 2.0, Color32::from_rgb(r, g, b));
            }
            Band::Plain => {}
        }
        if !matches!(row.band, Band::Rule | Band::Meter { .. }) {
            for span in &row.spans {
                let at = egui::pos2(left + f32::from(span.column) * column, text_top);
                shadowed(&painter, at, &span.text, font, colour(span.tone));
            }
        }
        y += h;
    }
}

/// The note that sixm is loaded and how the browser opens, where the
/// left panels go; `fade` from 1 (shown) to 0 (gone).
pub fn notice(ui: &egui::Ui, key: &str, fade: f32) {
    if fade <= 0.0 {
        return;
    }
    let screen = ui.max_rect();
    let painter = ui.painter();
    let title = FontId::proportional(20.0);
    let body = FontId::proportional(15.0);
    let small = FontId::proportional(12.0);
    let lines = [
        (
            format!("Press {key} to open the server browser"),
            &body,
            Color32::from_gray(235),
        ),
        (
            format!("On a laptop it may be Fn+{key}"),
            &small,
            Color32::from_gray(150),
        ),
    ];
    let heading = painter.layout_no_wrap("SixM is loaded".into(), title.clone(), PINK);
    let widest = lines
        .iter()
        .map(|(t, f, _)| {
            painter
                .layout_no_wrap(t.clone(), (*f).clone(), Color32::WHITE)
                .size()
                .x
        })
        .fold(heading.size().x, f32::max);
    let size = vec2(widest + 22.0 + 18.0, 14.0 + 32.0 + 23.0 + 20.0 + 12.0);
    let rect = place(Surface::Menu, screen, size);
    let alpha = |c: Color32| c.gamma_multiply(fade);
    painter.rect_filled(
        rect,
        10.0,
        alpha(Color32::from_rgba_unmultiplied(18, 18, 24, 235)),
    );
    painter.rect_stroke(
        rect,
        10.0,
        Stroke::new(1.0, alpha(Color32::from_white_alpha(30))),
        egui::StrokeKind::Inside,
    );
    let bar = Rect::from_min_size(rect.min + vec2(0.0, 12.0), vec2(4.0, rect.height() - 24.0));
    painter.rect_filled(bar, 2.0, alpha(PINK));
    let x = rect.left() + 22.0;
    let mut y = rect.top() + 14.0;
    painter.text(
        egui::pos2(x, y),
        egui::Align2::LEFT_TOP,
        "SixM is loaded",
        title,
        alpha(PINK),
    );
    y += 32.0;
    for (text, font, colour) in lines {
        painter.text(
            egui::pos2(x, y),
            egui::Align2::LEFT_TOP,
            text,
            font.clone(),
            alpha(colour),
        );
        y += font.size + 8.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panels_stay_on_their_side_of_the_screen() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let size = vec2(500.0, 300.0);
        let left = place(Surface::Menu, screen, size);
        assert!(left.left() < 100.0 && (left.top() - 216.0).abs() < 1.0);
        let hud = place(Surface::Hud, screen, size);
        assert!(hud.right() <= screen.right() && hud.left() > 1000.0 && hud.top() < 100.0);
        assert_eq!(height(&Band::Head, 20.0), 40.0);
    }
}
