//! Reusable vertical/horizontal scrollbar widget for both views (UI-SPEC).

use crate::theme;
use eframe::egui::{self, Id, Rect, Sense, pos2, vec2};

pub const VBAR_W: f32 = 12.0;
pub const HBAR_H: f32 = 8.0;
pub const MIN_THUMB: f32 = 24.0;
/// Marks are capped so a large search result set cannot slow the paint.
pub const MAX_MARKS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Vertical,
    Horizontal,
}

/// Computes `(thumb_start, thumb_len)` along a track of length `track_len`.
///
/// `start_frac` is the fraction of the scrollable range, not of the content:
/// 0.0 puts the thumb at the track top and 1.0 puts it at the track bottom.
/// Use [`travel_frac`] to convert `anchor / len`.
///
/// Fractions are `f64` so 20 GiB files never lose precision (Pitfall 10).
pub fn thumb(start_frac: f64, visible_frac: f64, track_len: f32) -> (f32, f32) {
    let track = f64::from(track_len.max(0.0));
    if track <= 0.0 {
        return (0.0, 0.0);
    }
    let vis = visible_frac.clamp(0.0, 1.0);
    let len = (track * vis).max(f64::from(MIN_THUMB)).min(track);
    let travel = (track - len).max(0.0);
    let start = (start_frac.clamp(0.0, 1.0) * travel).clamp(0.0, travel);
    (start as f32, len as f32)
}

/// Inverse of [`thumb`]: start fraction in `0.0..=1.0` for a thumb position.
pub fn frac_for_thumb(thumb_start: f32, thumb_len: f32, track_len: f32) -> f64 {
    let travel = f64::from(track_len) - f64::from(thumb_len);
    if travel <= 0.0 {
        return 0.0;
    }
    (f64::from(thumb_start) / travel).clamp(0.0, 1.0)
}

/// Converts the content fraction of the view start (`anchor / len`) into the
/// fraction of the scrollable range that the thumb travels on.
///
/// The range is `len - visible`, so the thumb reaches the track bottom when the
/// last row is in view. Horizontal callers already pass this fraction.
pub fn travel_frac(content_frac: f64, visible_frac: f64) -> f64 {
    let range = 1.0 - visible_frac.clamp(0.0, 1.0);
    if range <= 0.0 {
        return 0.0;
    }
    (content_frac / range).clamp(0.0, 1.0)
}

/// Inverse of [`travel_frac`]: content fraction for a thumb travel fraction.
pub fn content_frac(travel: f64, visible_frac: f64) -> f64 {
    (travel * (1.0 - visible_frac.clamp(0.0, 1.0))).clamp(0.0, 1.0)
}

/// One page of thumb travel for a view that shows `visible_frac` of the content.
pub fn page_frac(visible_frac: f64) -> f64 {
    let vis = visible_frac.clamp(0.0, 1.0);
    let range = 1.0 - vis;
    if range <= 0.0 {
        return 0.0;
    }
    (vis / range).clamp(0.0, 1.0)
}

/// Content offset to scroll to when the bar reports `new_frac`.
///
/// `max_offset` is the largest offset the view accepts (`len - 1` for bytes).
pub fn target_offset(new_frac: f64, visible_frac: f64, max_offset: u64) -> u64 {
    let c = content_frac(new_frac.clamp(0.0, 1.0), visible_frac);
    ((c * max_offset as f64).round() as u64).min(max_offset)
}

/// Paints a scrollbar track + thumb and returns `Some(new_start_frac)` while clicked or dragged.
///
/// `marks` are content fractions shown as ticks on the track, e.g. search hits.
/// `hint` shows a percent label under the pointer, so the user can tell where a
/// click would land in a very large file.
///
/// A click on the thumb does not move the view. A click beside the thumb moves
/// one page toward it; Shift+click jumps so the thumb centers on the pointer.
///
/// Drag preserves the pointer grab offset captured on drag start in egui memory under `id`.
#[allow(clippy::too_many_arguments)]
pub fn scrollbar(
    ui: &egui::Ui,
    track: Rect,
    id: Id,
    axis: Axis,
    start_frac: f64,
    visible_frac: f64,
    marks: &[(f64, f64)],
    hint: bool,
) -> Option<f64> {
    let (track_origin, track_len) = match axis {
        Axis::Vertical => (track.top(), track.height()),
        Axis::Horizontal => (track.left(), track.width()),
    };
    let coord = |p: egui::Pos2| match axis {
        Axis::Vertical => p.y,
        Axis::Horizontal => p.x,
    };

    let (t_start, t_len) = thumb(start_frac, visible_frac, track_len);
    let thumb_rect = match axis {
        Axis::Vertical => Rect::from_min_size(
            pos2(track.left(), track_origin + t_start),
            vec2(track.width(), t_len),
        ),
        Axis::Horizontal => Rect::from_min_size(
            pos2(track_origin + t_start, track.top()),
            vec2(t_len, track.height()),
        ),
    };

    let resp = ui.interact(track, id, Sense::click_and_drag());
    let grab_id = id.with("grab");
    let mut new_frac = None;
    let press = ui.input(|i| i.pointer.press_origin());

    // Where along the thumb the press landed. It is kept for the whole drag so
    // the thumb does not jump under the pointer.
    let on_thumb = |rel: f32| rel >= t_start && rel <= t_start + t_len;

    if let Some(p) = press
        && (resp.drag_started() || resp.clicked())
    {
        let rel = coord(p) - track_origin;
        let grab = if on_thumb(rel) {
            rel - t_start
        } else {
            t_len * 0.5
        };
        ui.ctx().data_mut(|d| d.insert_temp(grab_id, grab));
    }

    if resp.dragged()
        && let Some(p) = resp.interact_pointer_pos()
    {
        let grab = ui
            .ctx()
            .data(|d| d.get_temp::<f32>(grab_id))
            .unwrap_or(t_len * 0.5);
        new_frac = Some(frac_for_thumb(
            coord(p) - track_origin - grab,
            t_len,
            track_len,
        ));
    }

    if resp.clicked()
        && let Some(p) = press.or(resp.interact_pointer_pos())
    {
        let rel = coord(p) - track_origin;
        if on_thumb(rel) {
            // A press and release on the thumb must not move the view.
            new_frac = Some(start_frac.clamp(0.0, 1.0));
        } else if ui.input(|i| i.modifiers.shift) {
            new_frac = Some(frac_for_thumb(rel - t_len * 0.5, t_len, track_len));
        } else {
            // Plain click beside the thumb moves one page toward the pointer.
            let page = page_frac(visible_frac);
            let target = if rel < t_start {
                start_frac - page
            } else {
                start_frac + page
            };
            new_frac = Some(target.clamp(0.0, 1.0));
        }
    }

    let painter = ui.painter_at(track);
    painter.rect_filled(track, 0.0, theme::secondary());

    // Marks sit where the thumb top would be for each content fraction.
    if !marks.is_empty() {
        let travel = (track_len - t_len).max(0.0);
        let fill = theme::accent().gamma_multiply(0.55);
        for &(start, _end) in marks.iter().take(MAX_MARKS) {
            let t = travel_frac(start, visible_frac) as f32;
            let y = track_origin + t_len * 0.5 + travel * t;
            let y = y.clamp(track_origin, track_origin + track_len);
            let (a, b) = match axis {
                Axis::Vertical => (pos2(track.left() + 2.0, y), pos2(track.right() - 2.0, y)),
                Axis::Horizontal => (pos2(y, track.top() + 2.0), pos2(y, track.bottom() - 2.0)),
            };
            painter.line_segment([a, b], egui::Stroke::new(2.0, fill));
        }
    }

    let fill = if resp.hovered() || resp.dragged() {
        theme::muted()
    } else {
        theme::muted_dim()
    };
    painter.rect_filled(thumb_rect, 0.0, fill);

    if hint
        && resp.hovered()
        && let Some(p) = resp.hover_pos()
    {
        let rel = (coord(p) - track_origin - t_len * 0.5).max(0.0);
        let f = frac_for_thumb(rel, t_len, track_len);
        let pct = content_frac(f, visible_frac) * 100.0;
        let _ = resp.on_hover_text(format!("Top of view: {pct:.0}% of the file"));
    }

    new_frac
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::XorShift;

    #[test]
    fn thumb_min() {
        let (s, l) = thumb(0.0, 1e-9, 400.0);
        assert_eq!(s, 0.0);
        assert_eq!(l, MIN_THUMB);

        let (s_end, l_end) = thumb(1.0, 1e-9, 400.0);
        assert!((s_end + l_end - 400.0).abs() < 1e-4);
    }

    #[test]
    fn roundtrip() {
        let mut rng = XorShift::new(42);
        for _ in 0..100 {
            let f = (rng.next_u64() % 1_000_000) as f64 / 1_000_000.0;
            let v = 0.05;
            let track = 600.0;
            let (s, l) = thumb(f, v, track);
            let back = frac_for_thumb(s, l, track);
            assert!((back - f).abs() < 1e-5, "f={f} back={back}");
        }
    }

    #[test]
    fn thumb_reaches_track_end() {
        let track = 900.0f32;
        let vis = 30.0 / 121.0;
        // The last whole rows are in view: the thumb must touch the bottom.
        let (s, l) = thumb(travel_frac(1.0 - vis, vis), vis, track);
        assert!((s + l - track).abs() < 1e-3, "s={s} l={l}");
        // The position mapping does not change the size.
        assert!((l - (f64::from(track) * vis) as f32).abs() < 0.5, "l={l}");
        // The top of the file stays at the top of the track.
        assert_eq!(thumb(travel_frac(0.0, vis), vis, track).0, 0.0);
    }

    #[test]
    fn travel_frac_roundtrip() {
        let vis = 0.25;
        for f in [0.0, 0.1, 0.5, 0.75] {
            let back = content_frac(travel_frac(f, vis), vis);
            assert!((back - f).abs() < 1e-9, "f={f} back={back}");
        }
        // The last row is in view past the end of the scrollable range.
        assert_eq!(travel_frac(1.0, vis), 1.0);
        assert_eq!(content_frac(1.0, vis), 0.75);
        assert_eq!(travel_frac(0.5, 1.0), 0.0);
    }

    #[test]
    fn page_is_one_window_of_content() {
        assert!((page_frac(0.2) - 0.25).abs() < 1e-9);
        assert_eq!(page_frac(1.0), 0.0);
        assert_eq!(page_frac(0.0), 0.0);
    }

    #[test]
    fn target_offset_stops_at_the_last_page() {
        // Dragged to the bottom: the view starts at the top of the last page.
        assert_eq!(target_offset(1.0, 0.25, 1000), 750);
        assert_eq!(target_offset(0.0, 0.25, 1000), 0);
        // The result never passes the largest offset the view accepts.
        assert_eq!(target_offset(1.0, 0.0, 7), 7);
    }

    fn run_bar(
        ctx: &egui::Context,
        track: Rect,
        events: Vec<egui::Event>,
        start: f64,
    ) -> Option<f64> {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(track.right() + 60.0, track.bottom() + 60.0),
            )),
            events,
            ..Default::default()
        };
        let mut out = None;
        let mut frame = ctx.run_ui(input, |ui| {
            let r = scrollbar(
                ui,
                track,
                ui.scope_id().with("bar"),
                Axis::Vertical,
                start,
                0.2,
                &[],
                false,
            );
            if r.is_some() {
                out = r;
            }
        });
        frame.textures_delta.clear();
        out
    }

    fn click(pos: egui::Pos2) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    #[test]
    fn click_on_the_thumb_does_not_move_the_view() {
        let ctx = egui::Context::default();
        let track = Rect::from_min_size(pos2(20.0, 20.0), vec2(VBAR_W, 400.0));
        // vis 0.2 -> thumb 80 px; start 0.5 -> thumb at 160..240 from the top.
        let _ = run_bar(&ctx, track, Vec::new(), 0.5);
        let got = run_bar(&ctx, track, click(pos2(26.0, 180.0)), 0.5);
        if let Some(f) = got {
            assert!((f - 0.5).abs() < 1e-6, "thumb click jumped to {f}");
        }
    }

    #[test]
    fn click_beside_the_thumb_moves_one_page() {
        let ctx = egui::Context::default();
        let track = Rect::from_min_size(pos2(20.0, 20.0), vec2(VBAR_W, 400.0));
        let _ = run_bar(&ctx, track, Vec::new(), 0.5);
        // Below the thumb: 0.5 + one page (0.2 / 0.8) = 0.75.
        let got = run_bar(&ctx, track, click(pos2(26.0, 380.0)), 0.5);
        assert_eq!(got, Some(0.75), "track click did not page");
    }
}
