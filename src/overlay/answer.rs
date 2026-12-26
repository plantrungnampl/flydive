//! The last answer and where its label goes. Pure geometry, so every rule is
//! testable without a screen.

use image::RgbaImage;

use super::layout::intersection;
use crate::desktop::{MonitorInfo, Rect};

/// A finished command's answer, on screen until the person closes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    /// Shown on the label, cut to a readable length.
    pub text: String,
    /// The whole answer, for the copy button.
    pub full: String,
    /// The spot the answer is about, in desktop pixels.
    pub near: Option<Rect>,
    /// The active window, which the label avoids when it can.
    pub window: Option<Rect>,
    pub clutter: Option<Clutter>,
}

impl Answer {
    pub fn new(text: &str) -> Option<Self> {
        const MAX_CHARS: usize = 600;
        let plain = text.replace("**", "").replace('`', "");
        let full = plain.trim();
        if full.is_empty() {
            return None;
        }
        let mut text: String = full.chars().take(MAX_CHARS).collect();
        if text.len() < full.len() {
            text.push('…');
        }
        Some(Self {
            text,
            full: full.into(),
            near: None,
            window: None,
            clutter: None,
        })
    }
}

/// How busy each part of the last screenshot is. No content survives.
#[derive(Clone, Debug, PartialEq)]
pub struct Clutter {
    bounds: Rect,
    /// Frame pixels per desktop pixel.
    scale: (f32, f32),
    columns: u32,
    cells: Vec<u8>,
}

impl Clutter {
    const CELL: u32 = 32;

    /// Compare each fourth pixel with its neighbours. Text and icons differ
    /// from what is beside them, empty backgrounds do not.
    pub fn new(bounds: Rect, frame: &RgbaImage) -> Self {
        let (width, height) = frame.dimensions();
        let columns = width.div_ceil(Self::CELL).max(1);
        let mut sums = vec![(0u32, 0u32); (columns * height.div_ceil(Self::CELL).max(1)) as usize];
        let luma = |x, y| {
            let [r, g, b, _] = frame.get_pixel(x, y).0;
            (u32::from(r) + 2 * u32::from(g) + u32::from(b)) / 4
        };
        for y in (0..height.saturating_sub(2)).step_by(4) {
            for x in (0..width.saturating_sub(2)).step_by(4) {
                let here = luma(x, y);
                let edge = here
                    .abs_diff(luma(x + 2, y))
                    .max(here.abs_diff(luma(x, y + 2)));
                let cell = &mut sums[(y / Self::CELL * columns + x / Self::CELL) as usize];
                // Any visible edge counts, so faint text is not "empty".
                cell.0 += u32::from(edge > 12);
                cell.1 += 1;
            }
        }
        Self {
            bounds,
            scale: (
                width as f32 / bounds.width.max(1) as f32,
                height as f32 / bounds.height.max(1) as f32,
            ),
            columns,
            cells: sums
                .into_iter()
                .map(|(sum, count)| (sum * 255 / count.max(1)) as u8)
                .collect(),
        }
    }

    /// Mean over the cells under `area`, 0 (empty) to 255.
    fn under(&self, area: Rect) -> u32 {
        let Some(area) = intersection(area, self.bounds) else {
            return 0;
        };
        let cell = |offset: u32, scale: f32| (offset as f32 * scale) as u32 / Self::CELL;
        let (x, y) = (
            area.x.abs_diff(self.bounds.x),
            area.y.abs_diff(self.bounds.y),
        );
        let (mut sum, mut count) = (0, 0);
        for row in cell(y, self.scale.1)..=cell(y + area.height - 1, self.scale.1) {
            for column in cell(x, self.scale.0)..=cell(x + area.width - 1, self.scale.0) {
                if let Some(value) = self.cells.get((row * self.columns + column) as usize) {
                    sum += u32::from(*value);
                    count += 1;
                }
            }
        }
        sum / count.max(1)
    }
}

/// Free space on one display, and what the label must never cover.
pub(super) struct Space<'a> {
    pub area: Rect,
    pub gap: u32,
    pub pill: Rect,
    pub keep_out: &'a [Rect],
}

pub(super) fn overlap(a: Rect, b: Rect) -> bool {
    intersection(a, b).is_some()
}

pub(super) fn host<'a>(
    answer: &Answer,
    displays: &'a [MonitorInfo],
    pill: Rect,
) -> Option<&'a MonitorInfo> {
    [answer.near, answer.window, Some(pill)]
        .into_iter()
        .flatten()
        .find_map(|spot| {
            let (x, y) = center(spot);
            displays.iter().find(|d| d.bounds.contains(x, y))
        })
        .or(displays.first())
}

fn center(b: Rect) -> (i32, i32) {
    (
        b.x.saturating_add_unsigned(b.width / 2),
        b.y.saturating_add_unsigned(b.height / 2),
    )
}

fn pixels(b: Option<Rect>) -> f32 {
    b.map_or(0., |b| b.width as f32 * b.height as f32)
}

/// Beside the spot the answer is about. Without one, or when it leaves no
/// room, the place that covers the least: empty pixels first, then outside the
/// active window, then the nearest to just below the bar.
pub(super) fn place(answer: &Answer, (width, height): (u32, u32), space: &Space<'_>) -> Rect {
    let area = space.area;
    let gap = space.gap as i32;
    let (w, h) = (width as i32, height as i32);
    let right = area.x + (area.width.saturating_sub(width)) as i32;
    let bottom = area.y + (area.height.saturating_sub(height)) as i32;
    let at = |x: i32, y: i32| Rect {
        x,
        y,
        width,
        height,
    };
    let around = |b: Rect| {
        let (x, y) = (b.x.clamp(area.x, right), b.y.clamp(area.y, bottom));
        [
            at(b.x + b.width as i32 + gap, y),
            at(x, b.y + b.height as i32 + gap),
            at(x, b.y - gap - h),
            at(b.x - gap - w, y),
        ]
    };
    let free = |b: &Rect| {
        (area.x..=right).contains(&b.x)
            && (area.y..=bottom).contains(&b.y)
            && !space.keep_out.iter().any(|other| overlap(*b, *other))
    };
    // Steps coarse enough that a slightly calmer place never beats a closer one.
    let busy = |b: Rect| {
        answer
            .clutter
            .as_ref()
            .map_or(0, |clutter| clutter.under(b) / 16)
    };
    if let Some(near) = answer.near
        && let Some(best) = around(near)
            .into_iter()
            .filter(|b| free(b) && !overlap(*b, near))
            .min_by_key(|b| busy(*b))
    {
        return best;
    }

    let (x, _) = center(space.pill);
    let x = (x - w / 2).clamp(area.x, right);
    let home = if overlap(space.pill, area) {
        [
            at(x, space.pill.y + space.pill.height as i32 + gap),
            at(x, space.pill.y - gap - h),
        ]
        .into_iter()
        .find(free)
        .unwrap_or(at(x, area.y))
    } else {
        at(area.x + (right - area.x) / 2, area.y)
    };
    const STEPS: i32 = 12;
    let grid = (0..=STEPS).flat_map(|row| {
        (0..=STEPS).map(move |column| {
            at(
                area.x + (right - area.x) * column / STEPS,
                area.y + (bottom - area.y) * row / STEPS,
            )
        })
    });
    let cost = |b: &Rect| {
        let covered = |other: Option<Rect>| {
            pixels(other.and_then(|o| intersection(*b, o))) / pixels(Some(*b)).max(1.)
        };
        let far = ((b.x - home.x) as f32).hypot((b.y - home.y) as f32)
            / (area.width as f32).hypot(area.height as f32).max(1.);
        covered(answer.near) * 100. + busy(*b) as f32 * 2. + covered(answer.window) * 6. + far
    };
    std::iter::once(home)
        .chain(answer.window.map(around).into_iter().flatten())
        .chain(grid)
        .filter(free)
        .min_by(|a, b| cost(a).total_cmp(&cost(b)))
        // Nothing fits beside the bar: a whole label matters more.
        .unwrap_or(at(home.x, home.y.clamp(area.y, bottom)))
}

const PAD: f32 = 10.;
const BUTTON: f32 = 24.;

/// Room beside the text for the copy and close buttons.
pub(super) fn margins(scale: f32, buttons: bool) -> (u32, u32) {
    let px = |n: f32| (n * scale).round() as u32;
    let buttons = if buttons { px(2. * BUTTON + 4.) } else { 0 };
    (px(PAD) * 2 + buttons, px(6.) * 2)
}

/// Text, copy button and close button in local pixels.
pub(super) fn parts((width, height): (u32, u32), scale: f32) -> (Rect, Rect, Rect) {
    let px = |n: f32| (n * scale).round() as u32;
    let (margin_x, margin_y) = margins(scale, true);
    let button = |from_right: f32| Rect {
        x: width.saturating_sub(px(from_right)) as i32,
        y: px(4.) as i32,
        width: px(BUTTON),
        height: px(BUTTON).min(height.saturating_sub(px(4.))),
    };
    (
        Rect {
            x: px(PAD) as i32,
            y: (margin_y / 2) as i32,
            width: width.saturating_sub(margin_x),
            height: height.saturating_sub(margin_y),
        },
        button(4. + 2. * BUTTON),
        button(4. + BUTTON),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    const SCREEN: Rect = rect(0, 0, 1920, 1040);
    const PILL: Rect = rect(860, 20, 200, 44);
    /// The bar's footprint while the command box is open.
    const OPEN: Rect = rect(736, 20, 448, 44);

    fn answer() -> Answer {
        Answer {
            text: "hi".into(),
            full: "hi".into(),
            near: None,
            window: None,
            clutter: None,
        }
    }

    fn put(answer: &Answer, size: (u32, u32), area: Rect, keep_out: &[Rect]) -> Rect {
        let b = place(
            answer,
            size,
            &Space {
                area,
                gap: 8,
                pill: OPEN,
                keep_out,
            },
        );
        assert_eq!((b.width, b.height), size);
        assert_eq!(intersection(b, area), Some(b), "{b:?} leaves {area:?}");
        for other in keep_out {
            assert!(!overlap(b, *other), "{b:?} covers {other:?}");
        }
        b
    }

    #[test]
    fn a_label_sits_beside_the_field_it_is_about_and_never_on_it() {
        let field = rect(700, 500, 300, 36);
        let label = put(
            &Answer {
                near: Some(field),
                ..answer()
            },
            (320, 80),
            SCREEN,
            &[PILL, OPEN],
        );
        assert_eq!(label, rect(1008, 500, 320, 80));
    }

    #[test]
    fn a_field_at_any_edge_still_gets_a_whole_label_next_to_it() {
        for field in [
            rect(0, 500, 300, 36),
            rect(1620, 500, 300, 36),
            rect(300, 0, 300, 36),
            rect(300, 1004, 300, 36),
            rect(1620, 1004, 300, 36),
            rect(0, 0, 300, 36),
            // Full width: only above or below is left.
            rect(0, 600, 1920, 36),
        ] {
            let label = put(
                &Answer {
                    near: Some(field),
                    ..answer()
                },
                (320, 80),
                SCREEN,
                &[PILL, OPEN],
            );
            assert!(!overlap(label, field), "{label:?} covers {field:?}");
            let reach = rect(
                field.x - 9,
                field.y - 9,
                field.width + 18,
                field.height + 18,
            );
            assert!(overlap(label, reach), "{label:?} is far from {field:?}");
        }
    }

    #[test]
    fn a_field_under_the_bar_never_pulls_the_label_onto_the_bar() {
        let field = rect(700, 70, 300, 30);
        let label = put(
            &Answer {
                near: Some(field),
                ..answer()
            },
            (320, 80),
            SCREEN,
            &[PILL, OPEN],
        );
        assert!(!overlap(label, field));
    }

    #[test]
    fn without_a_spot_the_label_stays_out_of_a_small_active_window() {
        for window in [
            rect(560, 100, 800, 600),
            rect(0, 0, 900, 700),
            rect(1020, 340, 900, 700),
        ] {
            let label = put(
                &Answer {
                    window: Some(window),
                    ..answer()
                },
                (320, 80),
                SCREEN,
                &[PILL, OPEN],
            );
            assert!(!overlap(label, window), "{label:?} covers {window:?}");
        }
    }

    /// Text-like stripes everywhere except one flat region.
    fn busy(bounds: Rect, empty: Rect) -> Clutter {
        let frame = RgbaImage::from_fn(bounds.width, bounds.height, |x, y| {
            let (dx, dy) = (x as i32 + bounds.x, y as i32 + bounds.y);
            let dark = !empty.contains(dx, dy) && (x / 3 + y / 3) % 2 == 0;
            image::Rgba(if dark { [0, 0, 0, 255] } else { [255; 4] })
        });
        Clutter::new(bounds, &frame)
    }

    #[test]
    fn over_a_maximised_window_the_label_takes_the_emptiest_place() {
        let empty = rect(1300, 600, 560, 380);
        let label = put(
            &Answer {
                window: Some(SCREEN),
                clutter: Some(busy(SCREEN, empty)),
                ..answer()
            },
            (320, 80),
            SCREEN,
            &[PILL, OPEN],
        );
        assert_eq!(intersection(label, empty), Some(label), "{label:?}");
    }

    #[test]
    fn a_field_filling_the_screen_falls_back_to_the_emptiest_place() {
        let empty = rect(60, 560, 700, 420);
        let label = put(
            &Answer {
                near: Some(SCREEN),
                window: Some(SCREEN),
                clutter: Some(busy(SCREEN, empty)),
                ..answer()
            },
            (320, 80),
            SCREEN,
            &[PILL, OPEN],
        );
        assert_eq!(intersection(label, empty), Some(label), "{label:?}");
    }

    #[test]
    fn with_no_information_the_label_goes_below_the_bar() {
        let label = put(&answer(), (320, 80), SCREEN, &[PILL, OPEN]);
        assert_eq!(label, rect(800, 72, 320, 80));
        // A bar at the bottom leaves only the space above it.
        let low = rect(736, 980, 448, 44);
        let label = place(
            &answer(),
            (320, 80),
            &Space {
                area: SCREEN,
                gap: 8,
                pill: low,
                keep_out: &[low],
            },
        );
        assert_eq!(label, rect(800, 892, 320, 80));
    }

    fn monitor(id: &str, bounds: Rect, primary: bool) -> MonitorInfo {
        MonitorInfo {
            id: id.into(),
            bounds,
            scale_factor: 1.,
            primary,
            work_area: None,
        }
    }

    #[test]
    fn the_label_opens_on_the_display_where_the_work_happened() {
        let left = rect(-1280, 0, 1280, 1024);
        let displays = [monitor("left", left, false), monitor("main", SCREEN, true)];
        let on = |answer: &Answer| host(answer, &displays, PILL).unwrap().id.clone();
        assert_eq!(on(&answer()), "main");
        let spot = Answer {
            near: Some(rect(-600, 400, 200, 30)),
            window: Some(SCREEN),
            ..answer()
        };
        assert_eq!(on(&spot), "left");
        let window = Answer {
            window: Some(rect(-1200, 100, 800, 600)),
            ..answer()
        };
        assert_eq!(on(&window), "left");
        // Signed coordinates place the same way as positive ones.
        let label = put(&spot, (320, 80), left, &[]);
        assert_eq!(label, rect(-392, 400, 320, 80));
        // The bar is on the other display, so there is no "below the bar".
        let label = put(&answer(), (320, 80), left, &[]);
        assert_eq!(label, rect(-800, 0, 320, 80));
    }

    #[test]
    fn a_label_as_large_as_the_screen_still_stays_on_it() {
        let area = rect(0, 0, 400, 300);
        let label = place(
            &answer(),
            (400, 300),
            &Space {
                area,
                gap: 8,
                pill: rect(100, 0, 200, 44),
                keep_out: &[rect(100, 0, 200, 44)],
            },
        );
        assert_eq!(label, area);
    }

    #[test]
    fn the_shown_text_is_cut_but_the_copied_text_is_whole() {
        let long = format!("**Xong** `{}`", "ă".repeat(900));
        let answer = Answer::new(&long).unwrap();
        assert_eq!(answer.text.chars().count(), 601);
        assert!(answer.text.ends_with('…'));
        assert_eq!(answer.full, format!("Xong {}", "ă".repeat(900)));
        assert_eq!(Answer::new("  ** ** "), None);
        let short = Answer::new("Nhập mật khẩu").unwrap();
        assert_eq!(short.text, short.full);
    }
}
