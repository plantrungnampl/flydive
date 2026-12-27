//! The way a pointer takes across the screen, in desktop pixels.

use std::time::Duration;

type Point = (i32, i32);

/// Pieces between two given points. Enough for a smooth line at full screen size.
const PIECES: usize = 32;
/// How far our own pointer bends away from the straight line.
const BEND: f64 = 0.07;
const MAX_BEND: f64 = 45.0;

/// Short straight pieces, each end with its distance from the start.
#[derive(Clone, Debug)]
pub(super) struct Path {
    ends: Vec<(f64, f64, f64)>,
    /// The points that were asked for, with their distance from the start.
    given: Vec<(Point, f64)>,
    to: Point,
}

fn wide((x, y): Point) -> (f64, f64) {
    (f64::from(x), f64::from(y))
}

impl Path {
    fn new(from: Point, to: Point) -> Self {
        let (x, y) = wide(from);
        Self {
            ends: vec![(x, y, 0.0)],
            given: vec![],
            to,
        }
    }

    fn push(&mut self, (x, y): (f64, f64)) {
        let &(px, py, before) = self.ends.last().unwrap();
        self.ends.push((x, y, before + (x - px).hypot(y - py)));
    }

    /// A slightly bent way to `to`, like that of a hand.
    pub fn arc(from: Point, to: Point) -> Self {
        let mut path = Self::new(from, to);
        let ((x, y), (tx, ty)) = (wide(from), wide(to));
        let (dx, dy) = (tx - x, ty - y);
        let length = dx.hypot(dy);
        if length > 0.0 {
            let bend = (length * BEND).min(MAX_BEND) / length;
            // Always towards the top of the screen, whichever way it goes.
            let side = if dx < 0.0 { -bend } else { bend };
            for i in 1..=PIECES {
                let t = i as f64 / PIECES as f64;
                let out = 4.0 * t * (1.0 - t) * side;
                path.push((x + dx * t + dy * out, y + dy * t - dx * out));
            }
        }
        path
    }

    /// A smooth curve that meets every point in order. A repeated point is a
    /// corner, where the curve starts afresh.
    pub fn through(points: &[Point]) -> Self {
        let mut path = Self::new(points[0], points[points.len() - 1]);
        for part in points.chunk_by(|a, b| a != b) {
            let closed = part.len() > 3 && part[0] == part[part.len() - 1];
            for i in 1..part.len() {
                let (b, c) = (wide(part[i - 1]), wide(part[i]));
                // Past the ends, go round a closed shape, or go on as the
                // neighbouring piece came.
                let mirror =
                    |at: (f64, f64), of: (f64, f64)| (2.0 * at.0 - of.0, 2.0 * at.1 - of.1);
                let a = match i.checked_sub(2) {
                    Some(n) => wide(part[n]),
                    None if closed => wide(part[part.len() - 2]),
                    None => mirror(b, c),
                };
                let d = match part.get(i + 1) {
                    Some(&p) => wide(p),
                    None if closed => wide(part[1]),
                    None => mirror(c, b),
                };
                for piece in 1..=PIECES {
                    path.push(spline([a, b, c, d], piece as f64 / PIECES as f64));
                }
                path.given.push((part[i], path.length()));
            }
        }
        path
    }

    pub fn length(&self) -> f64 {
        self.ends[self.ends.len() - 1].2
    }

    pub fn to(&self) -> Point {
        self.to
    }

    /// Where to go in this many steps of equal time. The nearest step lands on
    /// each given point, so that no corner is cut.
    pub fn steps(&self, steps: usize) -> Vec<Point> {
        let share = |i: usize| stroke(i as f64 / steps as f64);
        let mut way: Vec<Point> = (1..=steps).map(|i| self.at(share(i))).collect();
        let mut next = 1;
        for &(point, distance) in &self.given {
            let off = |i: usize| (share(i) * self.length() - distance).abs();
            while next < steps && off(next + 1) <= off(next) {
                next += 1;
            }
            way[next - 1] = point;
        }
        way
    }

    /// The point after this share of the whole length.
    pub fn at(&self, share: f64) -> Point {
        if share >= 1.0 {
            return self.to;
        }
        let distance = share.max(0.0) * self.length();
        let next = self.ends.partition_point(|end| end.2 <= distance);
        let (Some(&(ax, ay, start)), Some(&(bx, by, end))) =
            (self.ends.get(next.wrapping_sub(1)), self.ends.get(next))
        else {
            return self.to;
        };
        let t = (distance - start) / (end - start);
        (
            (ax + (bx - ax) * t).round() as i32,
            (ay + (by - ay) * t).round() as i32,
        )
    }
}

/// Between `b` and `c`. The centripetal form makes no loops where the points
/// are unevenly spaced.
fn spline([a, b, c, d]: [(f64, f64); 4], t: f64) -> (f64, f64) {
    let gap = |p: (f64, f64), q: (f64, f64)| (q.0 - p.0).hypot(q.1 - p.1).sqrt().max(1e-6);
    let t1 = gap(a, b);
    let t2 = t1 + gap(b, c);
    let t3 = t2 + gap(c, d);
    let t = t1 + (t2 - t1) * t;
    let mix = |p: (f64, f64), q: (f64, f64), from: f64, to: f64| {
        let share = (t - from) / (to - from);
        (p.0 + (q.0 - p.0) * share, p.1 + (q.1 - p.1) * share)
    };
    let (ab, bc, cd) = (mix(a, b, 0.0, t1), mix(b, c, t1, t2), mix(c, d, t2, t3));
    mix(mix(ab, bc, 0.0, t2), mix(bc, cd, t1, t3), t1, t2)
}

/// Speeds up, then slows down, with no jerk at either end.
pub(super) fn glide(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

/// Even speed on the way, so that a drawn line has its points evenly spaced.
pub(super) fn stroke(t: f64) -> f64 {
    const RAMP: f64 = 0.12;
    let t = t.clamp(0.0, 1.0);
    let covered = if t < RAMP {
        t * t / (2.0 * RAMP)
    } else if t > 1.0 - RAMP {
        1.0 - RAMP - (1.0 - t) * (1.0 - t) / (2.0 * RAMP)
    } else {
        t - RAMP / 2.0
    };
    covered / (1.0 - RAMP)
}

/// Our own pointer to a target.
pub(super) fn glide_time(length: f64) -> Duration {
    Duration::from_secs_f64((120.0 + 0.25 * length).min(360.0) / 1000.0)
}

/// A drag through points. Programs read the mouse about once per drawn frame,
/// so every piece needs time for several of them.
pub(super) fn stroke_time(length: f64, points: usize) -> Duration {
    let pieces = points.saturating_sub(1) as f64;
    Duration::from_secs_f64((150.0 + 0.6 * length).max(70.0 * pieces).min(4500.0) / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn walk(path: &Path, steps: usize) -> Vec<Point> {
        (0..=steps)
            .map(|i| path.at(i as f64 / steps as f64))
            .collect()
    }

    fn apart(a: Point, b: Point) -> f64 {
        f64::from(a.0 - b.0).hypot(f64::from(a.1 - b.1))
    }

    #[test]
    fn an_arc_bends_a_little_towards_the_top_and_lands_on_the_target() {
        for (from, to) in [((100, 500), (900, 500)), ((900, 500), (100, 500))] {
            let points = walk(&Path::arc(from, to), 100);
            assert_eq!((points[0], points[100]), (from, to));
            assert!(points.iter().all(|p| (455..=500).contains(&p.1)));
            assert_eq!(points[50], (500, 455));
        }
        for to in [(100, 101), (103, 96), (-900, -900)] {
            assert_eq!(Path::arc((100, 100), to).at(1.0), to);
        }
        assert_eq!(Path::arc((5, 5), (5, 5)).at(0.3), (5, 5));
    }

    #[test]
    fn a_curve_meets_every_point_and_rounds_the_way_between_them() {
        // Eight points of a circle around (500, 500).
        let points: Vec<Point> = (0..=8)
            .map(|i| {
                let angle = f64::from(i % 8) * std::f64::consts::FRAC_PI_4;
                (
                    (500.0 + 200.0 * angle.cos()).round() as i32,
                    (500.0 + 200.0 * angle.sin()).round() as i32,
                )
            })
            .collect();
        let path = Path::through(&points);
        let way = walk(&path, 400);
        for point in &points {
            assert!(way.iter().any(|w| apart(*w, *point) <= 3.0), "{point:?}");
        }
        for point in &way {
            assert!(
                (196.0..=203.0).contains(&apart(*point, (500, 500))),
                "{point:?}"
            );
        }
        assert!((path.length() - 1256.0).abs() < 20.0, "{}", path.length());
        assert_eq!(way[400], points[8]);
    }

    #[test]
    fn a_repeated_point_is_a_sharp_corner() {
        let (a, b, c) = ((0, 0), (100, 0), (100, 100));
        let off = |points: &[Point]| {
            walk(&Path::through(points), 200)
                .iter()
                .map(|p| p.1.abs().min((p.0 - 100).abs()))
                .max()
                .unwrap()
        };
        assert_eq!(off(&[a, b, b, c]), 0);
        assert!(off(&[a, b, c]) > 3);
        // The steps are far apart, and still one of them is on the corner.
        for steps in [7, 10, 33] {
            assert!(Path::through(&[a, b, b, c]).steps(steps).contains(&b));
        }
        // Nothing but one place, however often it is given.
        assert_eq!(Path::through(&[a, a, a]).at(0.5), a);
    }

    #[test]
    fn speed_curves_start_at_zero_end_at_one_and_never_go_back() {
        for curve in [glide, stroke] {
            assert_eq!((curve(0.0), curve(1.0)), (0.0, 1.0));
            assert!((curve(0.5) - 0.5).abs() < 1e-9);
            let steps: Vec<f64> = (0..=100).map(|i| curve(f64::from(i) / 100.0)).collect();
            assert!(steps.windows(2).all(|w| w[1] > w[0]));
            // Slow at both ends.
            assert!(steps[1] < 0.01 && steps[99] > 0.99);
        }
        assert!(glide_time(5000.0) <= Duration::from_millis(360));
        assert!(stroke_time(9000.0, 66) <= Duration::from_millis(4500));
    }
}
