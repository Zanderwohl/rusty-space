//! The view of a timeline strip: which instant sits at which pixel, how the wheel zooms it,
//! where ruler ticks fall, and which marks are too close to draw apart.
//!
//! Times are `f64` seconds from whatever origin the caller uses. Pixels are measured from
//! the left edge of the strip. A position is always `(time - center) / seconds_per_px`
//! computed in `f64` and narrowed last, so a second is still a pixel when the center is
//! centuries from the origin.

const DAY: f64 = 86_400.0;
const YEAR: f64 = 365.0 * DAY;

/// Tick spacings, seconds. Past a week they are whole days chosen to sit near a month, a
/// quarter and a year, so a calendar ruler can round them to those.
const STEPS: [f64; 32] = [
    0.01, 0.05, 0.1, 0.5,
    1.0, 5.0, 15.0, 60.0, 300.0, 900.0,
    3_600.0, 3.0 * 3_600.0, 6.0 * 3_600.0, 12.0 * 3_600.0,
    DAY, 2.0 * DAY, 7.0 * DAY, 14.0 * DAY, 30.0 * DAY, 90.0 * DAY, 180.0 * DAY,
    YEAR, 2.0 * YEAR, 5.0 * YEAR, 10.0 * YEAR, 20.0 * YEAR, 50.0 * YEAR, 100.0 * YEAR,
    200.0 * YEAR, 500.0 * YEAR, 1_000.0 * YEAR, 10_000.0 * YEAR,
];

/// One wheel notch multiplies the span by `10^ZOOM_PER_NOTCH`, at every scale.
const ZOOM_PER_NOTCH: f64 = 0.12;

/// How fast the shown scale closes on the target, per second. About 0.2 s to settle.
const ZOOM_EASE_RATE: f64 = 14.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// The instant at the middle of the strip.
    pub center: f64,
    /// `log10` of seconds per pixel, as drawn.
    pub log_scale: f64,
    /// Where `log_scale` is easing to.
    pub target_log_scale: f64,
    /// The instant and pixel the zoom in progress holds still.
    anchor: Option<(f64, f32)>,
}

impl View {
    /// 0.01 s to 10 years a pixel.
    pub const LOG_SCALE_RANGE: (f64, f64) = (-2.0, 8.5);

    pub fn new(center: f64, seconds_per_px: f64) -> Self {
        let log_scale = seconds_per_px.log10().clamp(Self::LOG_SCALE_RANGE.0, Self::LOG_SCALE_RANGE.1);
        Self { center, log_scale, target_log_scale: log_scale, anchor: None }
    }

    pub fn seconds_per_px(&self) -> f64 {
        10f64.powf(self.log_scale)
    }

    pub fn x_of(&self, time: f64, width: f32) -> f32 {
        ((time - self.center) / self.seconds_per_px()) as f32 + 0.5 * width
    }

    pub fn time_at(&self, x: f32, width: f32) -> f64 {
        self.center + (x - 0.5 * width) as f64 * self.seconds_per_px()
    }

    /// Zoom by wheel notches, positive inward, holding the instant under `anchor_x` still.
    /// The scale eases there over the next calls to [`Self::advance`].
    pub fn zoom(&mut self, notches: f32, anchor_x: f32, width: f32) {
        self.target_log_scale = (self.target_log_scale - notches as f64 * ZOOM_PER_NOTCH)
            .clamp(Self::LOG_SCALE_RANGE.0, Self::LOG_SCALE_RANGE.1);
        self.anchor = Some((self.time_at(anchor_x, width), anchor_x));
    }

    pub fn pan(&mut self, dx_px: f32) {
        self.center -= dx_px as f64 * self.seconds_per_px();
        self.anchor = None;
    }

    /// Ease the scale toward its target over `dt` seconds.
    pub fn advance(&mut self, dt: f32, width: f32) {
        let gap = self.target_log_scale - self.log_scale;
        if gap.abs() < 1e-4 {
            self.log_scale = self.target_log_scale;
        } else {
            self.log_scale += gap * (1.0 - (-ZOOM_EASE_RATE * dt as f64).exp());
        }
        if let Some((time, x)) = self.anchor {
            self.center = time - (x - 0.5 * width) as f64 * self.seconds_per_px();
            if self.log_scale == self.target_log_scale {
                self.anchor = None;
            }
        }
    }

    /// Show `from..to` with a margin either side.
    pub fn frame(&mut self, from: f64, to: f64, width: f32) {
        let span = (to - from).max(1.0) * 1.15;
        *self = Self::new(0.5 * (from + to), span / width.max(1.0) as f64);
    }

    /// Page the view when `time`, moving in the direction of `forward`, comes within
    /// `margin` (a fraction of the width) of the edge it is heading for, so it lands the
    /// same margin from the other edge. Does nothing while `time` is out of view.
    pub fn follow(&mut self, time: f64, forward: bool, margin: f32, width: f32) {
        let x = self.x_of(time, width);
        if !(0.0..=width).contains(&x) || self.anchor.is_some() {
            return;
        }
        let (leading, landing) = if forward {
            (x > width * (1.0 - margin), width * margin)
        } else {
            (x < width * margin, width * (1.0 - margin))
        };
        if leading {
            self.center = time - (landing - 0.5 * width) as f64 * self.seconds_per_px();
        }
    }
}

/// The smallest tick spacing, seconds, that keeps ticks at least `min_px` apart.
pub fn tick_step(seconds_per_px: f64, min_px: f32) -> f64 {
    let least = seconds_per_px * min_px as f64;
    STEPS.iter().copied().find(|step| *step >= least).unwrap_or(STEPS[STEPS.len() - 1])
}

/// Every multiple of `step`, counted from `origin`, between the strip's edges.
pub fn ticks(view: &View, width: f32, step: f64, origin: f64) -> Vec<f64> {
    let from = view.time_at(0.0, width);
    let to = view.time_at(width, width);
    let first = ((from - origin) / step).ceil() as i64;
    let last = ((to - origin) / step).floor() as i64;
    (first..=last).map(|n| origin + n as f64 * step).collect()
}

/// Runs of marks closer than `merge_px` to the mark before them, as `(first, count)` into
/// `xs`, which is in ascending order.
pub fn clusters(xs: &[f32], merge_px: f32) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (index, x) in xs.iter().enumerate() {
        match runs.last_mut() {
            Some((first, count)) if x - xs[*first + *count - 1] < merge_px => *count += 1,
            _ => runs.push((index, 1)),
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: f32 = 1000.0;

    fn settle(view: &mut View) {
        for _ in 0..600 {
            view.advance(1.0 / 60.0, WIDTH);
        }
    }

    #[test]
    fn zoom_holds_the_instant_under_the_cursor_all_the_way_in() {
        let mut view = View::new(5.0e9, 3_600.0);
        let held = view.time_at(730.0, WIDTH);
        view.zoom(20.0, 730.0, WIDTH);
        for _ in 0..30 {
            view.advance(1.0 / 60.0, WIDTH);
            assert!((view.x_of(held, WIDTH) - 730.0).abs() < 0.01);
        }
        settle(&mut view);
        assert!((view.log_scale - (3_600f64.log10() - 20.0 * ZOOM_PER_NOTCH)).abs() < 1e-9);
        assert!((view.x_of(held, WIDTH) - 730.0).abs() < 0.01);
    }

    #[test]
    fn a_notch_scales_the_span_by_the_same_factor_at_any_zoom() {
        let factor = |seconds_per_px: f64| {
            let mut view = View::new(0.0, seconds_per_px);
            view.zoom(-1.0, 500.0, WIDTH);
            settle(&mut view);
            view.seconds_per_px() / seconds_per_px
        };
        assert!((factor(1.0) - factor(1.0e6)).abs() < 1e-9);
    }

    #[test]
    fn a_second_is_a_pixel_centuries_from_the_origin() {
        let view = View::new(1.0e10, 1.0);
        assert_eq!(view.x_of(1.0e10 + 1.0, WIDTH) - view.x_of(1.0e10, WIDTH), 1.0);
        assert_eq!(view.time_at(501.0, WIDTH), 1.0e10 + 1.0);
    }

    #[test]
    fn the_scale_stops_at_its_limits() {
        let mut view = View::new(0.0, 1.0);
        view.zoom(1.0e4, 0.0, WIDTH);
        settle(&mut view);
        assert_eq!(view.log_scale, View::LOG_SCALE_RANGE.0);
        view.zoom(-1.0e4, 0.0, WIDTH);
        settle(&mut view);
        assert_eq!(view.log_scale, View::LOG_SCALE_RANGE.1);
    }

    #[test]
    fn ticks_are_round_and_far_enough_apart() {
        let view = View::new(100_000.0, 40.0);
        let step = tick_step(view.seconds_per_px(), 80.0);
        assert_eq!(step, 3_600.0);
        let ticks = ticks(&view, WIDTH, step, 0.0);
        assert!(ticks.iter().all(|t| t % 3_600.0 == 0.0));
        assert_eq!(ticks.len(), 11);
        assert!(view.x_of(ticks[0], WIDTH) >= 0.0 && view.x_of(ticks[10], WIDTH) <= WIDTH);
    }

    #[test]
    fn marks_merge_by_their_gap_to_the_mark_before() {
        assert_eq!(clusters(&[0.0, 3.0, 6.0, 30.0, 31.0, 80.0], 5.0), [(0, 3), (3, 2), (5, 1)]);
        assert!(clusters(&[], 5.0).is_empty());
    }

    #[test]
    fn the_view_pages_ahead_of_a_moving_head() {
        let mut view = View::new(0.0, 1.0);
        view.follow(300.0, true, 0.1, WIDTH);
        assert_eq!(view.center, 0.0);
        view.follow(420.0, true, 0.1, WIDTH);
        assert_eq!(view.x_of(420.0, WIDTH), 100.0);
        view.follow(5_000.0, true, 0.1, WIDTH);
        assert_eq!(view.x_of(420.0, WIDTH), 100.0, "a head out of view is left alone");
    }
}
