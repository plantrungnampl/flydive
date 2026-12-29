//! Screen evidence local to a pointer press. Never expose these probes as model
//! observations and never move an old click to a newer screenshot.
use super::{CheckResult, Observation, Rect};
use crate::frame::{FrameGate, RoiComparison, frame_roi};
use image::RgbaImage;

pub(crate) fn region(screen: Rect, at: (i32, i32)) -> Option<Rect> {
    neighborhood(screen, at, 48)
}

fn neighborhood(screen: Rect, at: (i32, i32), radius: i32) -> Option<Rect> {
    if !screen.contains(at.0, at.1) {
        return None;
    }
    // Intersect in signed desktop coordinates, including a negative origin.
    let axis = |start: i32, size: u32, point: i32| {
        let left = point.saturating_sub(radius).max(start);
        let end =
            (i64::from(point) + i64::from(radius) + 1).min(i64::from(start) + i64::from(size));
        (left, (end - i64::from(left)) as u32)
    };
    let (x, width) = axis(screen.x, screen.width, at.0);
    let (y, height) = axis(screen.y, screen.height, at.1);
    Some(Rect {
        x,
        y,
        width,
        height,
    })
}

/// At admission the pointer has not moved yet. Reuse the clean risk sample,
/// including for backends that cannot take a small probe during a gesture.
pub(crate) fn check(before: &Observation, now: &Observation, point: (i32, i32)) -> CheckResult {
    let Some(roi) = region(before.bounds, point) else {
        return CheckResult::Unavailable;
    };
    fn window(o: &Observation) -> Option<(&str, Option<&str>, Option<Rect>)> {
        o.active_window
            .as_ref()
            .map(|w| (w.id.as_str(), w.app.as_deref(), w.bounds))
    }
    if window(before) != window(now)
        || before.bounds != now.bounds
        || before.monitors != now.monitors
    {
        tracing::warn!(target: "flydive::control", what = "window", "press_refused");
        return CheckResult::Changed;
    }
    let same_grid = before.frame.dimensions() == now.frame.dimensions();
    if same_grid {
        match FrameGate::default().compare_roi(before, now, roi) {
            RoiComparison::Unchanged | RoiComparison::CursorFlickerOnly => {
                return CheckResult::Matched;
            }
            RoiComparison::Inconclusive => return CheckResult::Unavailable,
            RoiComparison::MeaningfulChange => {}
        }
    } else if now.frame.dimensions() != (now.bounds.width, now.bounds.height) {
        // A reduced client screenshot can be checked against a physical sample.
        // Two different reductions do not provide that guarantee.
        return CheckResult::Unavailable;
    }
    // Small changes are normal while the model thinks: a page that finishes
    // loading, an animation, a counter. A stricter rule refused a third of all
    // clicks in real use.
    let grid = PixelGrid::new(now.frame.dimensions(), &before.frame, (0, 0));
    covers(before, roi, point, &grid, &now.frame, Probe::Screenshot)
}

/// Compare the probe on the original screenshot's pixel grid. Resizing just
/// a 97px crop on its own would shift fine text and look like a new target.
/// Use the same triangle filter and pixel centers as observe_inner. Samples
/// needing neighbors outside this probe are omitted, not filled with black.
struct PixelGrid {
    physical: (u32, u32),
    scale: (f64, f64),
    origin: (u32, u32),
}

impl PixelGrid {
    fn new(physical: (u32, u32), frame: &RgbaImage, origin: (u32, u32)) -> Self {
        Self {
            physical,
            scale: (
                f64::from(physical.0) / f64::from(frame.width()),
                f64::from(physical.1) / f64::from(frame.height()),
            ),
            origin,
        }
    }

    fn pixel(&self, image: &RgbaImage, x: u32, y: u32) -> Option<[u8; 4]> {
        let (sx, sy) = self.scale;
        let (ox, oy) = self.origin;
        if sx == 1.0 && sy == 1.0 {
            return Some(image.get_pixel(x - ox, y - oy).0);
        }
        let cx = (f64::from(x) + 0.5) * sx - f64::from(ox);
        let cy = (f64::from(y) + 0.5) * sy - f64::from(oy);
        let clipped = |center: f64, radius: f64, start: u32, len: u32, full: u32| {
            (start != 0 && center - radius < -0.5)
                || (start + len < full && center + radius > f64::from(len) + 0.5)
        };
        if clipped(cx, sx, ox, image.width(), self.physical.0)
            || clipped(cy, sy, oy, image.height(), self.physical.1)
        {
            return None;
        }
        let mut sum = [0.0; 3];
        let mut total = 0.0;
        for j in (cy - sy) as u32..((cy + sy).ceil() as u32).min(image.height()) {
            let wy = (1.0 - (f64::from(j) + 0.5 - cy).abs() / sy).max(0.0);
            for i in (cx - sx) as u32..((cx + sx).ceil() as u32).min(image.width()) {
                let wx = (1.0 - (f64::from(i) + 0.5 - cx).abs() / sx).max(0.0);
                let weight = wx * wy;
                let sample = image.get_pixel(i, j);
                for c in 0..3 {
                    sum[c] += f64::from(sample[c]) * weight;
                }
                total += weight;
            }
        }
        if total == 0.0 {
            return None;
        }
        let [r, g, b] = sum.map(|c| (c / total).round() as u8);
        Some([r, g, b, 255])
    }
}

/// A real hover or the first click may highlight a row. A new surface normally
/// covers more than the row under the pointer. Compare the surrounding pixels
/// too, so a normal selection does not break double-click.
pub(super) fn covered(before: &Observation, point: (i32, i32), live: &RgbaImage) -> CheckResult {
    let Some(area) = region(before.bounds, point) else {
        return CheckResult::Unavailable;
    };
    if live.dimensions() != (area.width, area.height) {
        return CheckResult::Unavailable;
    }
    let grid = PixelGrid::new(
        (before.bounds.width, before.bounds.height),
        &before.frame,
        (
            area.x.abs_diff(before.bounds.x),
            area.y.abs_diff(before.bounds.y),
        ),
    );
    covers(before, area, point, &grid, live, Probe::Press)
}

enum Probe {
    Screenshot,
    Press,
}

fn covers(
    before: &Observation,
    area: Rect,
    point: (i32, i32),
    grid: &PixelGrid,
    live: &RgbaImage,
    probe: Probe,
) -> CheckResult {
    let Some((x, y, width, height)) = frame_roi(before, area) else {
        return CheckResult::Unavailable;
    };
    // A compact overlay can cover the exact click with no change around it.
    // Map the physical point independently of the crop center near screen edges.
    let Some((cx, cy, cw, ch)) =
        neighborhood(before.bounds, point, 7).and_then(|r| frame_roi(before, r))
    else {
        return CheckResult::Unavailable;
    };
    let mut center = 0;
    let mut compared = 0;
    let mut changed = 0;
    let mut rows = 0;
    let mut compact_rows = 0;
    let mut ink_rows = 0;
    for j in 0..height {
        let mut central = 0;
        let mut different = 0;
        let mut strong = 0;
        let mut edges = 0;
        let mut last_delta = 0i16;
        for i in 0..width {
            let a = before.frame.get_pixel(x + i, y + j);
            let Some(b) = grid.pixel(live, x + i, y + j) else {
                continue;
            };
            compared += 1;
            let delta = (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0);
            if delta > 12 {
                different += 1;
            }
            if delta > 96 {
                strong += 1;
            }
            if delta > 32 && (cx..cx + cw).contains(&(x + i)) && (cy..cy + ch).contains(&(y + j)) {
                central += 1;
            }
            // Several new edges in a row can be text on a same-color popup.
            if i != 0 && (i16::from(delta) - last_delta).abs() > 72 {
                edges += 1;
            }
            last_delta = i16::from(delta);
        }
        changed += different;
        if different * 16 >= width {
            rows += 1;
        }
        // Only during a gesture can our own hover or first click explain
        // a full-width highlight. Before moving, it can be a dropdown row.
        let narrow = different * 4 < width * 3;
        if narrow || matches!(probe, Probe::Screenshot) {
            center += central;
        }
        if narrow && strong * 6 >= width {
            compact_rows += 1;
        }
        if edges >= 6 {
            ink_rows += 1;
        }
    }
    if compared * 2 < width * height {
        return CheckResult::Unavailable;
    }
    if center * 3 >= cw * ch * 2
        || (rows * 2 >= height && changed * 12 >= width * height)
        || compact_rows * 5 >= height
        || (ink_rows * 10 >= height && changed * 40 >= width * height)
    {
        let at = match probe {
            Probe::Screenshot => "screenshot",
            Probe::Press => "press",
        };
        tracing::warn!(target: "flydive::control",
            what = "pixels", at, changed, compared, "press_refused");
        CheckResult::Changed
    } else {
        CheckResult::Matched
    }
}

/// Look across the whole capture, including menus opening away from the click.
/// This only selects the feedback frame. It never certifies the requested effect.
pub(crate) fn surface_changed(
    before: &Observation,
    live: &RgbaImage,
    point: Option<(i32, i32)>,
) -> bool {
    let (w, h) = before.frame.dimensions();
    if w == 0 || h == 0 || live.width() == 0 || live.height() == 0 {
        return true;
    }
    // Sample a bounded grid and ignore isolated changes such as text carets.
    let grid = PixelGrid::new(live.dimensions(), &before.frame, (0, 0));
    let target = point
        .and_then(|p| region(before.bounds, p))
        .and_then(|area| frame_roi(before, area));
    let sx = w.div_ceil(320);
    let sy = h.div_ceil(180);
    let mut rows = 0;
    let mut distant_rows = 0;
    for y in (sy / 2..h).step_by(sy as usize) {
        let mut changed = 0;
        let mut distant = 0;
        for x in (sx / 2..w).step_by(sx as usize) {
            let a = before.frame.get_pixel(x, y);
            let Some(b) = grid.pixel(live, x, y) else {
                continue;
            };
            if (0..3).any(|c| a[c].abs_diff(b[c]) > 16) {
                changed += 1;
                if target.is_none_or(|(left, top, width, height)| {
                    x < left || x >= left + width || y < top || y >= top + height
                }) {
                    distant += 1;
                }
                if distant >= 12 {
                    break;
                }
            }
        }
        if changed >= 6.min(w) {
            rows += 1;
        }
        // A single menu row or short toast can be much thinner than a
        // dialog. Count broad changes away from the button on adjacent rows
        // to catch it without stopping on the button's own click highlight.
        distant_rows = if distant >= 12 { distant_rows + 1 } else { 0 };
        if rows >= 9.min(h) || distant_rows >= 3 {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, imageops};
    use std::sync::Arc;

    fn sample() -> Observation {
        Observation {
            observation_id: 1,
            captured_at: tokio::time::Instant::now(),
            bounds: Rect {
                x: -1280,
                y: -100,
                width: 1280,
                height: 720,
            },
            frame: Arc::new(RgbaImage::from_pixel(640, 360, Rgba([240, 240, 240, 255]))),
            active_window: None,
            pointer: None,
            monitors: vec![],
        }
    }

    #[test]
    fn clipped_negative_origin_and_scaled_capture() {
        let before = sample();
        assert_eq!(region(before.bounds, (0, 0)), None);
        for point in [(-1280, -100), (-640, 260), (-1, 619)] {
            let area = region(before.bounds, point).unwrap();
            assert!(area.contains(point.0, point.1));
            let mut image =
                RgbaImage::from_pixel(area.width, area.height, Rgba([240, 240, 240, 255]));
            assert_eq!(covered(&before, point, &image), CheckResult::Matched);
            for pixel in image.pixels_mut() {
                *pixel = Rgba([20, 30, 40, 255]);
            }
            assert_eq!(covered(&before, point, &image), CheckResult::Changed);
            assert_eq!(
                covered(&before, point, &RgbaImage::new(1, 1)),
                CheckResult::Unavailable
            );
        }
    }

    #[test]
    fn a_downscaled_page_keeps_subpixel_alignment_in_a_native_probe() {
        let mut before = sample();
        let source = RgbaImage::from_fn(1280, 720, |x, y| {
            let v = if (x / 3 + y / 5) % 2 == 0 { 0 } else { 255 };
            Rgba([v, v, v, 255])
        });
        for (w, h) in [(640, 360), (854, 480)] {
            before.frame = Arc::new(imageops::resize(
                &source,
                w,
                h,
                imageops::FilterType::Triangle,
            ));
            assert!(!surface_changed(&before, &source, None));
            let mut full = before.clone();
            full.frame = Arc::new(source.clone());
            assert_eq!(check(&before, &full, (-640, 260)), CheckResult::Matched);
            for y in 340..380 {
                for x in 620..660 {
                    Arc::make_mut(&mut full.frame).put_pixel(x, y, Rgba([45, 65, 80, 255]));
                }
            }
            assert_eq!(check(&before, &full, (-640, 260)), CheckResult::Changed);
            for point in [(-640, 260), (-641, 262), (-1280, -100), (-1, 619)] {
                let area = region(before.bounds, point).unwrap();
                let mut patch = imageops::crop_imm(
                    &source,
                    area.x.abs_diff(before.bounds.x),
                    area.y.abs_diff(before.bounds.y),
                    area.width,
                    area.height,
                )
                .to_image();
                assert_eq!(
                    covered(&before, point, &patch),
                    CheckResult::Matched,
                    "{point:?} {w}"
                );
                for pixel in patch.pixels_mut() {
                    *pixel = Rgba([15, 85, 135, 255]);
                }
                assert_eq!(covered(&before, point, &patch), CheckResult::Changed);
            }
        }
    }

    #[test]
    fn small_changes_near_the_target_are_no_popup() {
        let before = sample();
        let paint = |x: std::ops::Range<u32>, y: std::ops::Range<u32>| {
            let mut after = before.clone();
            let frame = Arc::make_mut(&mut after.frame);
            for y in y {
                for x in x.clone() {
                    frame.put_pixel(x, y, Rgba([0, 0, 0, 255]));
                }
            }
            check(&before, &after, (-640, 260))
        };
        // The area around the target is 49 pixels wide and high here.
        for (x, y) in [
            (320..322, 180..181),
            (320..321, 175..190),
            (300..308, 160..168),
        ] {
            assert_eq!(paint(x, y), CheckResult::Matched);
        }
        assert_eq!(paint(5..200, 5..100), CheckResult::Matched);
        assert_eq!(paint(300..330, 160..200), CheckResult::Changed);
        assert_eq!(paint(200..500, 100..300), CheckResult::Changed);
        let mut after = before.clone();
        after.frame = Arc::new(RgbaImage::new(320, 180));
        assert_eq!(
            check(&before, &after, (-640, 260)),
            CheckResult::Unavailable
        );
    }

    #[test]
    fn compact_cover_follows_the_point_on_scaled_and_clipped_probes() {
        let before = sample();
        for point in [(-640, 260), (-1280, -100), (-1, 619)] {
            let area = region(before.bounds, point).unwrap();
            let mut image =
                RgbaImage::from_pixel(area.width, area.height, Rgba([240, 240, 240, 255]));
            let (x, y) = (point.0.abs_diff(area.x), point.1.abs_diff(area.y));
            for (i, j, pixel) in image.enumerate_pixels_mut() {
                if i.abs_diff(x) <= 12 && j.abs_diff(y) <= 10 {
                    *pixel = Rgba([165, 165, 165, 255]);
                }
            }
            assert_eq!(
                covered(&before, point, &image),
                CheckResult::Changed,
                "{point:?}"
            );
        }
    }

    #[test]
    fn wait_past_a_button_flash_but_pick_up_a_distant_menu() {
        let before = sample();
        let mut frame = before.frame.as_ref().clone();
        for y in 172..187 {
            for x in 300..340 {
                frame.put_pixel(x, y, Rgba([10, 110, 230, 255]));
            }
        }
        let point = Some((-640, 260));
        assert!(!surface_changed(&before, &frame, point));
        let mut outside = before.frame.as_ref().clone();
        for y in 12..21 {
            for x in 540..615 {
                outside.put_pixel(x, y, Rgba([40, 40, 40, 255]));
            }
        }
        assert!(surface_changed(&before, &outside, point));
        for y in 12..73 {
            for x in 540..615 {
                frame.put_pixel(x, y, Rgba([40, 40, 40, 255]));
            }
        }
        assert!(surface_changed(&before, &frame, point));
    }
}
