//! Status bar formatting, segment collapse order, and rendering (D-16, UI-01).

use crate::backend::BACKEND;
use crate::goto::thousands;
use crate::lineindex::Exactness;
use crate::source::EolKind;
use crate::theme;
use eframe::egui::{self, Align, Layout, RichText, Sense, pos2, vec2};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct TransientMsg {
    pub text: String,
    pub destructive: bool,
    pub expires: Option<Instant>,
}

#[derive(Default)]
pub struct Status {
    pub transient: Option<TransientMsg>,
}

impl Status {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn show(&mut self, text: impl Into<String>, ttl: Option<Duration>) {
        self.transient = Some(TransientMsg {
            text: text.into(),
            destructive: false,
            expires: ttl.map(|d| Instant::now() + d),
        });
    }

    pub fn show_error(&mut self, text: impl Into<String>) {
        self.transient = Some(TransientMsg {
            text: text.into(),
            destructive: true,
            expires: None,
        });
    }

    pub fn clear(&mut self) {
        self.transient = None;
    }

    pub fn poll(&mut self) {
        if let Some(t) = &self.transient
            && let Some(exp) = t.expires
            && Instant::now() >= exp
        {
            self.transient = None;
        }
    }
}

/// Human-readable size with one decimal place (base 1024, UI-SPEC).
pub fn copy_size_text(n: u64) -> String {
    if n < 1024 {
        return format!("{n} B");
    }
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    let mut v = n as f64 / 1024.0;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    format!("{v:.1} {}", UNITS[u])
}

/// Capitalized EOL label for the status bar.
pub fn eol_label(k: EolKind) -> &'static str {
    match k {
        EolKind::Lf => "LF",
        EolKind::Crlf => "CRLF",
        EolKind::Cr => "CR",
        EolKind::Mixed => "Mixed",
        EolKind::Unknown => "Unknown",
    }
}

pub fn indexing_text(pct: u8) -> String {
    format!("Indexing {pct}%")
}

/// Status-bar label for a running save (D-04): "Saving N%".
pub fn saving_pct_text(done: u64, total: u64) -> String {
    let pct = done
        .saturating_mul(100)
        .checked_div(total)
        .map_or(100, |p| p.min(100));
    format!("Saving {pct}%")
}

pub fn notice_text(notice: Option<&'static str>) -> Option<String> {
    notice.map(str::to_owned)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegmentKind {
    Line,
    Col,
    Offset,
    Size,
    Encoding,
    Eol,
    /// The user made the active tab read-only (Edit > Read-only).
    ReadOnly,
    /// The grammar that paints the active file, e.g. "Rust". Hidden when the
    /// file is painted plain.
    Language,
    /// Words in the rendered Markdown. Only the preview shows it.
    Words,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub kind: SegmentKind,
    pub text: String,
    pub est_width: u32,
}

/// Collapse order (D-16, UI-SPEC): drop EOL -> Encoding -> Size -> Col -> Offset
/// -> Read-only -> Language. Line never drops.
pub fn fit_segments(mut segments: Vec<Segment>, available_width: f32) -> Vec<Segment> {
    const DROP_ORDER: [SegmentKind; 8] = [
        SegmentKind::Eol,
        SegmentKind::Encoding,
        SegmentKind::Size,
        SegmentKind::Col,
        SegmentKind::Offset,
        SegmentKind::ReadOnly,
        SegmentKind::Language,
        SegmentKind::Words,
    ];
    let avail = available_width.max(0.0) as u32;
    let total = |segs: &[Segment]| -> u32 { segs.iter().map(|s| s.est_width + 17).sum::<u32>() };
    for kind in DROP_ORDER {
        if total(&segments) <= avail {
            break;
        }
        segments.retain(|s| s.kind != kind);
    }
    segments
}

pub struct StatusCtx<'a> {
    pub has_doc: bool,
    /// False for rendered table views, where the hidden source position is misleading.
    pub show_position: bool,
    pub line1: u64,
    pub line_exact: Exactness,
    pub col1: u64,
    pub offset: u64,
    pub len: u64,
    pub encoding: &'a str,
    /// The user chose this codec without rewriting the file.
    pub encoding_manual: bool,
    pub eol: EolKind,
    pub indexing_pct: Option<u8>,
    pub copying_text: Option<&'a str>,
    pub saving_text: Option<&'a str>,
    /// Streaming search progress or final match count (SRCH-01/03).
    pub search_text: Option<&'a str>,
    /// True while the search worker can still be cancelled.
    pub search_cancel: bool,
    /// The user made the active tab read-only (Edit > Read-only).
    pub read_only: bool,
    /// Grammar name for the active file, or `None` when it paints plain.
    pub language: Option<&'a str>,
    /// Read-only follow mode is active for this tab (OPEN-08).
    pub tail: bool,
    /// Tail following is paused because the user scrolled up.
    pub tail_paused: bool,
    pub transient: Option<&'a TransientMsg>,
    pub bench: bool,
    pub startup_ms: Option<u64>,
    /// When set, a right-side ACCENT button offers this conversion (ENC-02), e.g.
    /// "Convert & Save as UTF-16 LE". Clicking sets [`StatusAction::convert_and_save`].
    pub convert_offer: Option<&'a str>,
    /// Word count of the rendered Markdown, shown only in the preview.
    pub words: Option<u64>,
}

pub struct StatusAction {
    pub cancel_indexing: bool,
    pub cancel_copy: bool,
    pub cancel_saving: bool,
    pub cancel_search: bool,
    /// The encoding label was clicked — open the encoding dropdown (ENC-02).
    pub open_encoding_menu: bool,
    /// The EOL label was clicked — open the line-ending dropdown (ENC-03).
    pub open_eol_menu: bool,
    /// The convert-offer button was clicked — run the streaming conversion (ENC-02/03).
    pub convert_and_save: bool,
    /// The Follow chip was clicked — resume tail auto-scroll.
    pub follow_clicked: bool,
}

fn small(text: impl Into<String>, color: egui::Color32) -> RichText {
    RichText::new(text.into()).size(12.0).color(color)
}

fn divider(ui: &mut egui::Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(1.0, 14.0), Sense::hover());
    ui.painter().rect_filled(r, 0.0, theme::separator());
}

pub fn render_status_bar(ui: &mut egui::Ui, cx: &StatusCtx<'_>) -> StatusAction {
    let mut action = StatusAction {
        cancel_indexing: false,
        cancel_copy: false,
        cancel_saving: false,
        cancel_search: false,
        open_encoding_menu: false,
        open_eol_menu: false,
        convert_and_save: false,
        follow_clicked: false,
    };

    ui.horizontal_centered(|ui| {
        if let Some(t) = cx.transient {
            let color = if t.destructive {
                theme::destructive()
            } else {
                theme::text()
            };
            ui.label(small(&t.text, color));
        } else if cx.has_doc {
            let ln_text = match cx.line_exact {
                Exactness::Exact => format!("Ln {}", thousands(cx.line1)),
                Exactness::Estimated => format!("Ln {} (~)", thousands(cx.line1)),
            };
            let mut all = Vec::new();
            if cx.show_position {
                all.push(Segment {
                    kind: SegmentKind::Line,
                    est_width: (ln_text.len() as u32) * 7,
                    text: ln_text,
                });
                all.push(Segment {
                    kind: SegmentKind::Col,
                    text: format!("Col {}", thousands(cx.col1)),
                    est_width: 56,
                });
                all.push(Segment {
                    kind: SegmentKind::Offset,
                    text: format!("0x{:X}", cx.offset),
                    est_width: 84,
                });
            }
            if cx.read_only {
                all.push(Segment {
                    kind: SegmentKind::ReadOnly,
                    text: "Read-only".to_owned(),
                    est_width: 63,
                });
            }
            if let Some(language) = cx.language {
                all.push(Segment {
                    kind: SegmentKind::Language,
                    text: language.to_owned(),
                    est_width: (language.len() as u32) * 7,
                });
            }
            if let Some(words) = cx.words {
                let text = format!("{} words", thousands(words));
                all.push(Segment {
                    kind: SegmentKind::Words,
                    est_width: (text.len() as u32) * 7,
                    text,
                });
            }
            all.push(Segment {
                kind: SegmentKind::Size,
                text: copy_size_text(cx.len),
                est_width: 64,
            });
            let encoding_text = if cx.encoding_manual {
                format!("{} (manual)", cx.encoding)
            } else {
                cx.encoding.to_owned()
            };
            all.push(Segment {
                kind: SegmentKind::Encoding,
                est_width: (encoding_text.len() as u32) * 7,
                text: encoding_text,
            });
            all.push(Segment {
                kind: SegmentKind::Eol,
                text: eol_label(cx.eol).to_owned(),
                est_width: 42,
            });
            let right_reserve = if cx.indexing_pct.is_some()
                || cx.copying_text.is_some()
                || cx.saving_text.is_some()
                || cx.search_text.is_some()
            {
                180.0
            } else if cx.bench {
                160.0
            } else {
                16.0
            };
            let visible = fit_segments(all, (ui.available_width() - right_reserve).max(80.0));
            for (i, seg) in visible.iter().enumerate() {
                if i > 0 {
                    divider(ui);
                }
                // Encoding and EOL labels are clickable controls (ENC-02/ENC-03);
                // everything else stays a plain label.
                match seg.kind {
                    SegmentKind::Encoding => {
                        if ui
                            .add(egui::Button::new(small(&seg.text, theme::muted())).frame(false))
                            .on_hover_text("Change encoding")
                            .clicked()
                        {
                            action.open_encoding_menu = true;
                        }
                    }
                    SegmentKind::Eol => {
                        if ui
                            .add(egui::Button::new(small(&seg.text, theme::muted())).frame(false))
                            .on_hover_text("Change line endings")
                            .clicked()
                        {
                            action.open_eol_menu = true;
                        }
                    }
                    _ => {
                        ui.label(small(&seg.text, theme::muted()));
                    }
                }
            }
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some(offer) = cx.convert_offer {
                if ui
                    .add(egui::Button::new(small(offer, theme::accent())).frame(false))
                    .on_hover_text("Rewrite the file in this encoding / line-ending style")
                    .clicked()
                {
                    action.convert_and_save = true;
                }
                divider(ui);
            }
            if cx.tail {
                if cx.tail_paused
                    && ui
                        .add(egui::Button::new(small("Follow", theme::accent())).frame(false))
                        .on_hover_text("Jump to the end and resume following")
                        .clicked()
                {
                    action.follow_clicked = true;
                }
                ui.label(small("TAIL", theme::accent()));
                divider(ui);
            }
            if cx.bench {
                ui.label(small(BACKEND, theme::muted()));
                divider(ui);
                let s = match cx.startup_ms {
                    Some(ms) => format!("Startup {ms} ms"),
                    None => "Startup \u{2014} ms".to_owned(),
                };
                ui.label(small(s, theme::muted()));
            }
            if let Some(search_lbl) = cx.search_text {
                if cx.search_cancel
                    && ui
                        .add(
                            egui::Button::new(small("\u{2715}", theme::muted()).monospace())
                                .frame(false),
                        )
                        .on_hover_text("Cancel search (Esc)")
                        .clicked()
                {
                    action.cancel_search = true;
                }
                ui.label(small(search_lbl, theme::muted()));
                divider(ui);
            }
            if let Some(saving_lbl) = cx.saving_text {
                if ui
                    .add(
                        egui::Button::new(small("\u{2715}", theme::muted()).monospace())
                            .frame(false),
                    )
                    .on_hover_text("Cancel save (Esc)")
                    .clicked()
                {
                    action.cancel_saving = true;
                }
                ui.label(small(saving_lbl, theme::muted()));
            } else if let Some(pct) = cx.indexing_pct {
                if ui
                    .add(
                        egui::Button::new(small("\u{2715}", theme::muted()).monospace())
                            .frame(false),
                    )
                    .on_hover_text("Cancel indexing (Esc)")
                    .clicked()
                {
                    action.cancel_indexing = true;
                }
                let (bar_rect, _) = ui.allocate_exact_size(vec2(48.0, 2.0), Sense::hover());
                ui.painter().rect_filled(bar_rect, 0.0, theme::separator());
                let fill_w = bar_rect.width() * (f32::from(pct.min(100)) / 100.0);
                let fill = egui::Rect::from_min_size(bar_rect.min, vec2(fill_w, 2.0));
                ui.painter().rect_filled(fill, 0.0, theme::accent());
                ui.label(small(indexing_text(pct), theme::muted()));
            } else if let Some(copy_lbl) = cx.copying_text {
                if ui
                    .add(
                        egui::Button::new(small("\u{2715}", theme::muted()).monospace())
                            .frame(false),
                    )
                    .on_hover_text("Cancel copy (Esc)")
                    .clicked()
                {
                    action.cancel_copy = true;
                }
                let _ = pos2(0.0, 0.0);
                ui.label(small(copy_lbl, theme::muted()));
            }
        });
    });

    action
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_segments() -> Vec<Segment> {
        vec![
            Segment {
                kind: SegmentKind::Line,
                text: "Ln 1,234".into(),
                est_width: 60,
            },
            Segment {
                kind: SegmentKind::Col,
                text: "Col 5".into(),
                est_width: 45,
            },
            Segment {
                kind: SegmentKind::Offset,
                text: "0x100".into(),
                est_width: 60,
            },
            Segment {
                kind: SegmentKind::Size,
                text: "10.0 KB".into(),
                est_width: 55,
            },
            Segment {
                kind: SegmentKind::Encoding,
                text: "UTF-8".into(),
                est_width: 45,
            },
            Segment {
                kind: SegmentKind::Eol,
                text: "LF".into(),
                est_width: 30,
            },
        ]
    }

    #[test]
    fn segments_order_and_collapse() {
        let all = fit_segments(sample_segments(), 1000.0);
        let kinds: Vec<_> = all.iter().map(|s| s.kind).collect();
        assert_eq!(
            kinds,
            vec![
                SegmentKind::Line,
                SegmentKind::Col,
                SegmentKind::Offset,
                SegmentKind::Size,
                SegmentKind::Encoding,
                SegmentKind::Eol
            ]
        );

        // Tight width drops EOL first, then Encoding, Size, Col, Offset, keeping Line.
        let one = fit_segments(sample_segments(), 10.0);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].kind, SegmentKind::Line);

        // Drop EOL only
        let no_eol = fit_segments(sample_segments(), 360.0);
        assert!(!no_eol.iter().any(|s| s.kind == SegmentKind::Eol));
        assert!(no_eol.iter().any(|s| s.kind == SegmentKind::Encoding));
    }

    #[test]
    fn language_segment_is_shown_and_dropped_last() {
        let mut sample = sample_segments();
        sample.push(Segment {
            kind: SegmentKind::Language,
            text: "Rust".into(),
            est_width: 28,
        });
        let wide = fit_segments(sample.clone(), 1000.0);
        assert!(wide.iter().any(|s| s.kind == SegmentKind::Language));

        // The width keeps only the line and the language label: the label goes
        // after every other optional segment.
        let tight = fit_segments(sample.clone(), 122.0);
        let kinds: Vec<_> = tight.iter().map(|s| s.kind).collect();
        assert_eq!(kinds, vec![SegmentKind::Line, SegmentKind::Language]);

        let tiny = fit_segments(sample, 10.0);
        assert_eq!(tiny.len(), 1, "the line always stays, the label does not");
    }

    #[test]
    fn read_only_segment_is_shown_and_dropped_last() {
        let mut sample = sample_segments();
        sample.push(Segment {
            kind: SegmentKind::ReadOnly,
            text: "Read-only".into(),
            est_width: 63,
        });
        let wide = fit_segments(sample.clone(), 1000.0);
        assert!(wide.iter().any(|s| s.kind == SegmentKind::ReadOnly));

        let tight = fit_segments(sample, 10.0);
        assert_eq!(tight.len(), 1);
        assert_eq!(tight[0].kind, SegmentKind::Line);
    }

    #[test]
    fn eol_labels() {
        assert_eq!(eol_label(EolKind::Unknown), "Unknown");
        assert_eq!(eol_label(EolKind::Lf), "LF");
        assert_eq!(eol_label(EolKind::Crlf), "CRLF");
        assert_eq!(eol_label(EolKind::Cr), "CR");
        assert_eq!(eol_label(EolKind::Mixed), "Mixed");
    }

    #[test]
    fn copy_size_formatting() {
        assert_eq!(copy_size_text(100), "100 B");
        assert_eq!(copy_size_text(16 * 1024 * 1024), "16.0 MB");
        assert_eq!(copy_size_text(300 * 1024 * 1024), "300.0 MB");
    }

    #[test]
    fn indexing_label() {
        assert_eq!(indexing_text(42), "Indexing 42%");
    }

    #[test]
    fn saving_label() {
        assert_eq!(saving_pct_text(50, 200), "Saving 25%");
        assert_eq!(saving_pct_text(0, 0), "Saving 100%");
        assert_eq!(saving_pct_text(3, 3), "Saving 100%");
        assert_eq!(saving_pct_text(1, 3), "Saving 33%");
    }
}
