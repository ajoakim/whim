//! Marker that names the codec of the rows on screen, so a stale first line can
//! be told from a wrong decode. It compiles into every build but paints only
//! while View > Show codec marker is on.

use crate::encoding::Encoding;
use crate::theme;
use eframe::egui::{self, FontId, Rect, pos2, vec2};

/// Gap between the marker and the edge it sits against.
const INSET: f32 = 8.0;

fn marker_text(built: Encoding, want: Encoding, old_rows: bool) -> String {
    let mut text = format!("codec: {}", built.label());
    if want != built {
        text.push_str(&format!(" \u{00b7} want: {}", want.label()));
    }
    if old_rows {
        text.push_str(" \u{00b7} old rows");
    }
    text
}

/// Paints the marker in the bottom-right corner of `rect`. A codec mismatch or
/// rows left over from an earlier build is drawn in the warning color.
/// `rect` must exclude any scrollbars, which the caller owns.
pub fn paint_row_codec(
    ui: &egui::Ui,
    rect: Rect,
    built: Option<Encoding>,
    want: Encoding,
    old_rows: bool,
) {
    let Some(built) = built else {
        return;
    };
    let color = if old_rows || want != built {
        theme::destructive()
    } else {
        theme::muted()
    };
    let painter = ui.painter_at(rect);
    let galley = painter.layout_no_wrap(
        marker_text(built, want, old_rows),
        FontId::monospace(11.0),
        color,
    );
    let pad = vec2(6.0, 3.0);
    let size = galley.size() + pad * 2.0;
    let bg = Rect::from_min_size(
        pos2(
            rect.right() - size.x - INSET,
            rect.bottom() - size.y - INSET,
        ),
        size,
    );
    painter.rect_filled(bg, 3.0, egui::Color32::from_black_alpha(190));
    painter.galley(bg.min + pad, galley, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_marker_names_a_codec_change_and_old_rows() {
        assert_eq!(
            marker_text(Encoding::Utf8, Encoding::Utf8, false),
            "codec: UTF-8"
        );
        assert_eq!(
            marker_text(Encoding::Utf8, Encoding::Utf16Le, false),
            "codec: UTF-8 \u{00b7} want: UTF-16 LE"
        );
        assert_eq!(
            marker_text(Encoding::Utf8, Encoding::Utf16Le, true),
            "codec: UTF-8 \u{00b7} want: UTF-16 LE \u{00b7} old rows"
        );
    }
}
