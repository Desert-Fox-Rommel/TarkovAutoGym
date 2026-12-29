//! Pure, platform-independent QTE reading and timing logic.
//!
//! Nothing in this module touches the game process.  It only consumes pixels
//! captured from the screen and decides when a mouse click should be sent.

use std::collections::VecDeque;

/// Maximum number of clicks in one gym set (the QTE has 15 reps).  The worker
/// passes this to the safe-input gate as well, so a session can never click
/// more than 15 times even if the tracker were to ask again.
pub const MAX_REPS: usize = 15;

/// Tunables used by the tracker and the locator.
#[derive(Clone, Debug)]
pub struct TrackerOptions {
    pub max_clicks: usize,

    // Brightness thresholds (0..255) for the white QTE hexagons.
    pub low_white: f32,
    pub min_peak_white: f32,

    // The shrinking outer frame is often a dim, translucent grey line while
    // the target border is bright white.  These looser thresholds are only
    // used for that moving outline.
    pub line_low_white: f32,
    pub line_min_peak: f32,
    pub line_min_contrast: f32,

    // Geometry, as fractions of the game client height.
    pub min_target_radius: f64,
    pub max_target_radius: f64,
    pub max_scan_radius: f64,
    pub max_band_width: f64,
    pub acquire_stable_px: f64,
    pub acquire_frames: u32,

    // Motion validation (pixels per millisecond).
    pub min_speed: f64,
    pub max_speed: f64,
    pub max_residual: f64,
    pub horizon_ms: f64,
    pub fit_samples: usize,
    pub max_sample_gap_ms: f64,
    pub max_samples: usize,

    // Clicking, results, and automatic latency learning.
    pub initial_lead_ms: f64,
    pub min_lead_ms: f64,
    pub max_lead_ms: f64,
    pub max_latency_sample_ms: f64,
    /// How much of the estimated visual frame time to subtract from the
    /// observed click-to-feedback delay (colour feedback is quantised to game
    /// frames, so part of that delay is random tick waiting).
    pub frame_phase_compensation: f64,
    pub result_wait_ms: f64,
    pub next_round_delay_ms: f64,
    pub lost_timeout_ms: f64,
    pub result_streak_frames: u32,
    pub auto_calibrate: bool,

    // Result colour thresholds.
    pub green_chroma: f32,
    pub red_chroma: f32,
    pub min_colour_white: f32,
    pub colour_fraction: f32,
}

impl Default for TrackerOptions {
    fn default() -> Self {
        Self {
            max_clicks: MAX_REPS,
            low_white: 98.0,
            min_peak_white: 158.0,
            line_low_white: 84.0,
            line_min_peak: 98.0,
            line_min_contrast: 20.0,
            min_target_radius: 0.036,
            max_target_radius: 0.145,
            max_scan_radius: 0.195,
            max_band_width: 0.034,
            acquire_stable_px: 1.2,
            acquire_frames: 2,
            min_speed: 0.045,
            max_speed: 4.0,
            max_residual: 0.0025,
            horizon_ms: 38.0,
            fit_samples: 9,
            max_sample_gap_ms: 70.0,
            max_samples: 24,
            initial_lead_ms: 22.0,
            min_lead_ms: 6.0,
            max_lead_ms: 80.0,
            max_latency_sample_ms: 90.0,
            frame_phase_compensation: 0.30,
            result_wait_ms: 460.0,
            next_round_delay_ms: 190.0,
            lost_timeout_ms: 5000.0,
            result_streak_frames: 2,
            auto_calibrate: true,
            green_chroma: 14.0,
            red_chroma: 18.0,
            min_colour_white: 48.0,
            colour_fraction: 0.55,
        }
    }
}

/// One horizontal scan line through the centre of the gym QTE, plus the chroma
/// channels needed for green/red result feedback.  Radii are measured from
/// `center_index` in pixels.
#[derive(Clone, Debug)]
pub struct ScanFrame {
    pub width: usize,
    pub center_index: usize,
    pub client_height: f64,
    pub time_ms: f64,
    pub white: Vec<f32>,
    pub green: Vec<f32>,
    pub red: Vec<f32>,
}

impl ScanFrame {
    /// Build from one row of 32-bit BGRX pixels (the layout produced by GDI).
    pub fn from_bgr_pixels(
        pixels: &[u32],
        center_index: usize,
        client_height: f64,
        time_ms: f64,
    ) -> Self {
        let width = pixels.len();
        let mut white = Vec::with_capacity(width);
        let mut green = Vec::with_capacity(width);
        let mut red = Vec::with_capacity(width);
        for &p in pixels {
            let b = (p & 255) as f32;
            let g = ((p >> 8) & 255) as f32;
            let r = ((p >> 16) & 255) as f32;
            white.push(r.min(g).min(b));
            green.push(g - r.max(b));
            red.push(r - g.max(b));
        }
        Self {
            width,
            center_index,
            client_height,
            time_ms,
            white,
            green,
            red,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Band {
    pub inner: f64,
    pub outer: f64,
    pub center: f64,
    pub width: f64,
}

/// Finds bright horizontal runs on the right half of the scan line.  Bands are
/// returned sorted from the centre outward.
pub fn find_bands(
    f: &ScanFrame,
    min_radius: f64,
    max_radius: f64,
    o: &TrackerOptions,
) -> Vec<Band> {
    find_bands_ex(
        f,
        min_radius,
        max_radius,
        o,
        o.low_white,
        o.min_peak_white,
        0.0,
    )
}

/// Finds bright runs with explicit thresholds.  `min_contrast` rejects a run
/// whose peak is not sufficiently brighter than the local background.
fn find_bands_ex(
    f: &ScanFrame,
    min_radius: f64,
    max_radius: f64,
    o: &TrackerOptions,
    low: f32,
    min_peak: f32,
    min_contrast: f32,
) -> Vec<Band> {
    let mut list = Vec::new();
    if f.width < 3 {
        return list;
    }
    let h = f.client_height;
    // Start at the first pixel centre strictly inside the requested range.
    // Rounding the start outward (floor) can catch the antialiased tail of a
    // nearby band and turn it into a phantom second band.
    let start_i = f.center_index as isize + min_radius.ceil() as isize;
    let end_i = f.center_index as isize + max_radius.floor() as isize;
    let start = start_i.max(0) as usize;
    let end = end_i.min(f.width as isize - 1).max(-1);
    if end < start as isize || end < 0 {
        return list;
    }
    let end = end as usize;
    let max_width = (o.max_band_width * h + 2.0) as usize;

    let mut i = start;
    while i <= end {
        while i <= end && f.white[i] < low {
            i += 1;
        }
        if i > end {
            break;
        }
        let a = i;
        let mut peak = 0.0f32;
        while i <= end && f.white[i] >= low {
            if f.white[i] > peak {
                peak = f.white[i];
            }
            i += 1;
        }
        let b = i - 1;
        if peak < min_peak {
            continue;
        }
        if b - a + 1 > max_width {
            continue;
        }

        // Estimate the true background on both sides (a few pixels beyond the
        // antialiased skirt), then integrate the band's brightness profile.
        // This gives a reliable sub-pixel centre even for a one-pixel-wide
        // outline, where a full-width-half-maximum edge would round to zero.
        let mut bg = 255.0f32;
        let bg_from = a.saturating_sub(7);
        for k in bg_from..a.saturating_sub(2) {
            if f.white[k] < bg {
                bg = f.white[k];
            }
        }
        let bg_to = (b + 7).min(f.width - 1);
        for k in (b + 3)..=bg_to {
            if f.white[k] < bg {
                bg = f.white[k];
            }
        }
        if bg > low {
            bg = low;
        }
        if min_contrast > 0.0 && peak - bg < min_contrast {
            continue;
        }

        let from = a.saturating_sub(2);
        let to = (b + 2).min(f.width - 1);
        let mut weight_sum = 0.0f64;
        let mut weighted_pos = 0.0f64;
        for k in from..=to {
            let wt = (f.white[k] - bg).max(0.0) as f64;
            if wt > 0.5 {
                weight_sum += wt;
                weighted_pos += wt * k as f64;
            }
        }
        if weight_sum <= 1.0 {
            continue;
        }
        let effective_width = weight_sum / ((peak - bg).max(1.0) as f64);
        if effective_width > (o.max_band_width * h + 4.0) {
            continue;
        }
        let center_abs = weighted_pos / weight_sum;
        let inner = center_abs - effective_width * 0.5;
        let outer = center_abs + effective_width * 0.5;

        list.push(Band {
            inner: inner - f.center_index as f64,
            outer: outer - f.center_index as f64,
            center: center_abs - f.center_index as f64,
            width: effective_width,
        });
    }

    list.sort_by(|a, b| {
        a.inner
            .partial_cmp(&b.inner)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    list
}

/// Reads the colour of the target band on both sides of the hexagon.
/// Returns 1 for green, -1 for red, 0 for neither.
pub fn result_colour(f: &ScanFrame, target: Band, o: &TrackerOptions) -> i32 {
    let inner = (target.inner - 0.3).ceil() as isize;
    let mut outer = (target.outer + 0.3).floor() as isize;
    if outer < inner {
        outer = inner;
    }

    let mut green = 0i32;
    let mut red = 0i32;
    let mut total = 0i32;
    let mut green_sum = 0.0f32;
    let mut red_sum = 0.0f32;

    for side in 0..2 {
        for r in inner..=outer {
            let idx = if side == 0 {
                f.center_index as isize + r
            } else {
                f.center_index as isize - r
            };
            if idx < 0 || idx >= f.width as isize {
                continue;
            }
            let idx = idx as usize;
            if f.white[idx] < o.min_colour_white {
                continue;
            }
            total += 1;
            let g = f.green[idx];
            let rd = f.red[idx];
            green_sum += g;
            red_sum += rd;
            if g >= o.green_chroma {
                green += 1;
            }
            if rd >= o.red_chroma {
                red += 1;
            }
        }
    }
    if total < 2 {
        return 0;
    }

    let gf = green as f32 / total as f32;
    let rf = red as f32 / total as f32;
    let gm = green_sum / total as f32;
    let rm = red_sum / total as f32;
    if gf >= o.colour_fraction && gm >= o.green_chroma * 1.1 {
        return 1;
    }
    if rf >= o.colour_fraction && rm >= o.red_chroma * 1.1 {
        return -1;
    }
    0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GymPhase {
    WaitingForTarget,
    Tracking,
    ClickScheduled,
    AwaitingResult,
    Finished,
    Lost,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TrackerAction {
    pub click: bool,
    pub due_ms: f64,
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    t: f64,
    x: f64,
}

/// Diagnostic events emitted by the tracker for logs and bug reports.  They
/// carry geometry and timing only — never pixels or game data.
#[derive(Clone, Debug)]
pub enum TrackerEvent {
    TargetAcquired {
        time_ms: f64,
        center: f64,
        width: f64,
        inner: f64,
        outer: f64,
    },
    ClickPlanned {
        time_ms: f64,
        due_ms: f64,
        crossing_ms: f64,
        target_center: f64,
        target_width: f64,
        slope: f64,
        x_now: f64,
        samples: usize,
        span_ms: f64,
        late_fallback: bool,
    },
    Result {
        time_ms: f64,
        hit: bool,
        latency_ms: f64,
        clicks: usize,
        auto_lead_ms: f64,
        calibrated: bool,
    },
    Unconfirmed {
        time_ms: f64,
        clicks: usize,
    },
    Lost {
        time_ms: f64,
    },
}

/// State machine for one gym workout (up to 15 QTEs).  It consumes scan frames,
/// predicts when the shrinking outline reaches the target band, requests a
/// click, reads green/red feedback, and learns the effective click-to-feedback
/// latency from the feedback onset.
pub struct GymTracker {
    o: TrackerOptions,
    h: f64,
    phase: GymPhase,
    clicks_sent: usize,
    hits: usize,
    misses: usize,
    unconfirmed: usize,
    target: Option<Band>,
    pub lead_offset_ms: f64,

    latencies: VecDeque<f64>,
    samples: Vec<Sample>,
    events: Vec<TrackerEvent>,

    // Target acquisition
    cand_active: bool,
    cand_center: f64,
    cand_frames: u32,
    wait_start: f64,

    // Tracking
    last_sample_time: f64,
    last_line_seen: f64,
    last_target_seen: f64,

    // Click / result
    click_sent_at: f64,
    first_colour_time: f64,
    colour_streak: u32,
    colour_seen: i32,
    phase_start: f64,
}

impl GymTracker {
    pub fn new(o: TrackerOptions) -> Self {
        Self {
            o,
            h: 0.0,
            phase: GymPhase::WaitingForTarget,
            clicks_sent: 0,
            hits: 0,
            misses: 0,
            unconfirmed: 0,
            target: None,
            lead_offset_ms: 0.0,
            latencies: VecDeque::new(),
            samples: Vec::with_capacity(16),
            events: Vec::new(),
            cand_active: false,
            cand_center: 0.0,
            cand_frames: 0,
            wait_start: 0.0,
            last_sample_time: -1e9,
            last_line_seen: -1e9,
            last_target_seen: -1e9,
            click_sent_at: 0.0,
            first_colour_time: 0.0,
            colour_streak: 0,
            colour_seen: 0,
            phase_start: 0.0,
        }
    }

    pub fn phase(&self) -> GymPhase {
        self.phase
    }
    /// Current target band (useful for diagnostics and tests).
    #[allow(dead_code)]
    pub fn target(&self) -> Option<Band> {
        self.target
    }
    pub fn clicks_sent(&self) -> usize {
        self.clicks_sent
    }
    pub fn hits(&self) -> usize {
        self.hits
    }
    pub fn misses(&self) -> usize {
        self.misses
    }
    pub fn unconfirmed(&self) -> usize {
        self.unconfirmed
    }
    pub fn has_calibration(&self) -> bool {
        !self.latencies.is_empty()
    }
    pub fn learned_latency_ms(&self) -> f64 {
        if self.latencies.is_empty() {
            return self.o.initial_lead_ms;
        }
        let mut a: Vec<f64> = self.latencies.iter().copied().collect();
        a.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
        let n = a.len();
        if n % 2 == 1 {
            a[n / 2]
        } else {
            (a[n / 2 - 1] + a[n / 2]) * 0.5
        }
    }
    pub fn effective_lead_ms(&self) -> f64 {
        let mut lead = if self.o.auto_calibrate {
            self.learned_latency_ms()
        } else {
            self.o.initial_lead_ms
        };
        lead += self.lead_offset_ms;
        lead.clamp(self.o.min_lead_ms, self.o.max_lead_ms)
    }

    pub fn begin(&mut self, now_ms: f64) {
        self.phase = GymPhase::WaitingForTarget;
        self.clicks_sent = 0;
        self.hits = 0;
        self.misses = 0;
        self.unconfirmed = 0;
        self.target = None;
        self.latencies.clear();
        self.samples.clear();
        self.events.clear();
        self.wait_start = now_ms;
        self.phase_start = now_ms;
        self.cand_active = false;
        self.cand_frames = 0;
        self.h = 0.0;
        self.reset_colour();
    }

    fn reset_colour(&mut self) {
        self.first_colour_time = 0.0;
        self.colour_streak = 0;
        self.colour_seen = 0;
    }

    /// Returns and clears the diagnostic events emitted since the last call.
    pub fn drain_events(&mut self) -> Vec<TrackerEvent> {
        std::mem::take(&mut self.events)
    }

    /// Called by the input loop at the instant the left mouse button goes down.
    pub fn notify_click_sent(&mut self, click_ms: f64) {
        if self.phase != GymPhase::ClickScheduled {
            return;
        }
        self.clicks_sent += 1;
        self.click_sent_at = click_ms;
        self.phase_start = click_ms;
        self.first_colour_time = 0.0;
        self.colour_streak = 0;
        self.colour_seen = 0;
        self.phase = GymPhase::AwaitingResult;
    }

    pub fn process(&mut self, f: &ScanFrame) -> TrackerAction {
        let mut action = TrackerAction::default();
        if self.h <= 0.0 {
            self.h = f.client_height;
        }
        if matches!(
            self.phase,
            GymPhase::Finished | GymPhase::Lost | GymPhase::ClickScheduled
        ) {
            return action;
        }
        let now = f.time_ms;
        match self.phase {
            GymPhase::WaitingForTarget => self.process_waiting(f, now),
            GymPhase::Tracking => action = self.process_tracking(f, now),
            GymPhase::AwaitingResult => self.process_awaiting_result(f, now),
            _ => {}
        }
        action
    }

    fn process_waiting(&mut self, f: &ScanFrame, now: f64) {
        if now < self.phase_start {
            return;
        }
        let bands = find_bands(
            f,
            self.o.min_target_radius * self.h,
            self.o.max_target_radius * self.h,
            &self.o,
        );
        if bands.is_empty() {
            self.cand_active = false;
            self.cand_frames = 0;
            if now - self.wait_start > self.o.lost_timeout_ms {
                self.phase = GymPhase::Lost;
                self.events.push(TrackerEvent::Lost { time_ms: now });
            }
            return;
        }

        // The inner white hexagon is the target.  The moving outline starts
        // outside it, so the innermost valid white band is the target.
        let cand = bands[0];
        if !self.cand_active || (cand.center - self.cand_center).abs() > self.o.acquire_stable_px {
            self.cand_active = true;
            self.cand_center = cand.center;
            self.cand_frames = 1;
            return;
        }
        self.cand_center = (self.cand_center + cand.center) * 0.5;
        self.cand_frames += 1;
        if self.cand_frames < self.o.acquire_frames {
            return;
        }

        self.target = Some(cand);
        self.cand_active = false;
        self.cand_frames = 0;
        self.samples.clear();
        self.last_sample_time = -1e9;
        self.last_line_seen = -1e9;
        self.last_target_seen = now;
        self.phase_start = now;
        self.phase = GymPhase::Tracking;
        self.events.push(TrackerEvent::TargetAcquired {
            time_ms: now,
            center: cand.center,
            width: cand.width,
            inner: cand.inner,
            outer: cand.outer,
        });
    }

    fn process_tracking(&mut self, f: &ScanFrame, now: f64) -> TrackerAction {
        let mut action = TrackerAction::default();
        let mut target = match self.target {
            Some(t) => t,
            None => {
                self.phase = GymPhase::WaitingForTarget;
                return action;
            }
        };

        // Keep track of whether the target band is still present and white.
        let inside = find_bands(
            f,
            self.o.min_target_radius * self.h,
            self.o.max_target_radius * self.h,
            &self.o,
        );
        let mut target_visible = false;
        for b in &inside {
            if (b.center - target.center).abs() <= 2.5 {
                target_visible = true;
                // Refresh the target edges slightly, but never let a merged
                // moving outline move the target.
                if b.width <= self.o.max_band_width * self.h * 0.9 {
                    target.inner = b.inner;
                    target.outer = b.outer;
                    target.center = b.center;
                    target.width = b.width;
                    self.target = Some(target);
                }
                break;
            }
        }

        if !target_visible {
            if now - self.last_target_seen > self.o.lost_timeout_ms {
                self.phase = GymPhase::Lost;
                self.events.push(TrackerEvent::Lost { time_ms: now });
                return action;
            }
        } else {
            self.last_target_seen = now;
        }

        // Stay clearly outside the target's antialiased skirt, otherwise its
        // own outer pixels can be mistaken for the moving outline.
        let min_line = target.center + (target.width * 0.5).max(0.8) + 1.0;
        let outside = find_bands_ex(
            f,
            min_line,
            self.o.max_scan_radius * self.h,
            &self.o,
            self.o.line_low_white,
            self.o.line_min_peak,
            self.o.line_min_contrast,
        );
        let line = outside
            .iter()
            .copied()
            .filter(|b| b.inner >= min_line - 0.25)
            .min_by(|a, b| {
                a.center
                    .partial_cmp(&b.center)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        if let Some(l) = line {
            self.last_line_seen = now;
            self.add_sample(now, l.center);
        }

        if self.samples.len() < 3 {
            return action;
        }

        // Use up to the newest distinct positions. More points make the slope
        // estimate much less sensitive to sub-pixel measurement noise.
        let n = self.samples.len().min(self.o.fit_samples.max(3));
        let start = self.samples.len() - n;
        let mut mean_t = 0.0;
        let mut mean_x = 0.0;
        for s in &self.samples[start..] {
            mean_t += s.t - now;
            mean_x += s.x;
        }
        mean_t /= n as f64;
        mean_x /= n as f64;
        let mut sxx = 0.0;
        let mut sxy = 0.0;
        for s in &self.samples[start..] {
            let dt = (s.t - now) - mean_t;
            let dx = s.x - mean_x;
            sxx += dt * dt;
            sxy += dt * dx;
        }
        if sxx < 0.5 {
            return action;
        }
        let slope = sxy / sxx; // px per ms (negative = closing)
        let x_now = mean_x - slope * mean_t;
        // Speeds are authored for a 1440p client.  The QTE scales with the
        // client height, so scale the allowed px/ms range too.
        let speed_scale = self.h / 1440.0;
        if slope >= -self.o.min_speed * speed_scale || slope < -self.o.max_speed * speed_scale {
            return action;
        }

        let max_residual = self.o.max_residual * self.h;
        for s in &self.samples[start..] {
            let predicted = x_now + slope * (s.t - now);
            if (predicted - s.x).abs() > max_residual {
                return action;
            }
        }

        let span = self.samples[self.samples.len() - 1].t - self.samples[start].t;
        if span < 2.0 {
            return action;
        }

        let target_x = target.center;
        if x_now <= target_x + 0.2 {
            return action;
        }
        let crossing = now + (target_x - x_now) / slope;
        let due = crossing - self.effective_lead_ms();
        let remain = due - now;

        if remain > self.o.horizon_ms {
            return action;
        }
        if remain >= -1.0 {
            let due_at = due.max(now);
            self.events.push(TrackerEvent::ClickPlanned {
                time_ms: now,
                due_ms: due_at,
                crossing_ms: crossing,
                target_center: target_x,
                target_width: target.width,
                slope,
                x_now,
                samples: self.samples.len(),
                span_ms: span,
                late_fallback: false,
            });
            self.phase_start = now;
            self.phase = GymPhase::ClickScheduled;
            action.click = true;
            action.due_ms = due_at;
            return action;
        }

        // Last chance: the loop stalled and the outline is already inside or
        // extremely close to the target band.  Click immediately only if it is
        // still within the band.
        let tolerance = (target.width * 0.45).max(0.55);
        if (x_now - target_x).abs() <= tolerance {
            self.events.push(TrackerEvent::ClickPlanned {
                time_ms: now,
                due_ms: now,
                crossing_ms: crossing,
                target_center: target_x,
                target_width: target.width,
                slope,
                x_now,
                samples: self.samples.len(),
                span_ms: span,
                late_fallback: true,
            });
            self.phase_start = now;
            self.phase = GymPhase::ClickScheduled;
            action.click = true;
            action.due_ms = now;
        }
        action
    }

    fn add_sample(&mut self, now: f64, x: f64) {
        if self.samples.is_empty() {
            self.samples.push(Sample { t: now, x });
            self.last_sample_time = now;
            return;
        }
        // Drop the old approach if the animation paused for a long time.
        if now - self.last_sample_time > self.o.max_sample_gap_ms {
            self.samples.clear();
        }
        if let Some(last) = self.samples.last().copied() {
            if (x - last.x).abs() < 0.12 {
                return;
            }
            if x > last.x + 0.25 {
                // A new outline (or a visual reset) started farther out.
                self.samples.clear();
            }
        }
        self.samples.push(Sample { t: now, x });
        self.last_sample_time = now;
        while self.samples.len() > self.o.max_samples {
            self.samples.remove(0);
        }
    }

    fn process_awaiting_result(&mut self, f: &ScanFrame, now: f64) {
        let target = match self.target {
            Some(t) => t,
            None => return,
        };
        let colour = result_colour(f, target, &self.o);
        if colour != 0 {
            if self.colour_seen == colour {
                self.colour_streak += 1;
            } else {
                self.colour_seen = colour;
                self.colour_streak = 1;
                self.first_colour_time = now;
            }
            if self.colour_streak >= self.o.result_streak_frames {
                self.record_result(colour, now);
                return;
            }
        } else {
            self.colour_seen = 0;
            self.colour_streak = 0;
        }

        if now - self.click_sent_at >= self.o.result_wait_ms {
            self.unconfirmed += 1;
            self.events.push(TrackerEvent::Unconfirmed {
                time_ms: now,
                clicks: self.clicks_sent,
            });
            self.finish_or_next(now);
        }
    }

    /// Median interval between distinct positions of the shrinking outline.
    /// With display refresh quantisation this is the game's visual frame time.
    fn estimated_frame_ms(&self) -> Option<f64> {
        if self.samples.len() < 3 {
            return None;
        }
        let mut deltas: Vec<f64> = Vec::new();
        let start = self.samples.len().saturating_sub(11);
        for i in (start + 1)..self.samples.len() {
            let d = self.samples[i].t - self.samples[i - 1].t;
            if d >= 1.5 && d <= 60.0 {
                deltas.push(d);
            }
        }
        if deltas.len() < 2 {
            return None;
        }
        deltas.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        Some(deltas[deltas.len() / 2])
    }

    fn record_result(&mut self, colour: i32, now: f64) {
        if colour > 0 {
            self.hits += 1;
        } else {
            self.misses += 1;
        }
        if self.o.auto_calibrate && self.first_colour_time > 0.0 {
            let sample = self.first_colour_time - self.click_sent_at;
            if sample >= 3.0 && sample <= self.o.max_latency_sample_ms {
                // Feedback becomes visible one or more full frames after the
                // click.  On average that includes half a frame of waiting for
                // the next game tick; that wait is timing jitter, not a fixed
                // offset, so remove it from the learned lead.
                let frame = self.estimated_frame_ms().unwrap_or(0.0);
                let adjusted = (sample - frame * self.o.frame_phase_compensation).max(1.0);
                self.latencies.push_back(adjusted);
                while self.latencies.len() > 5 {
                    self.latencies.pop_front();
                }
            }
        }
        let latency = if self.first_colour_time > 0.0 {
            self.first_colour_time - self.click_sent_at
        } else {
            -1.0
        };
        self.events.push(TrackerEvent::Result {
            time_ms: now,
            hit: colour > 0,
            latency_ms: latency,
            clicks: self.clicks_sent,
            auto_lead_ms: self.learned_latency_ms(),
            calibrated: self.has_calibration(),
        });
        self.finish_or_next(now);
    }

    fn finish_or_next(&mut self, now: f64) {
        if self.clicks_sent >= self.o.max_clicks {
            self.phase = GymPhase::Finished;
            self.phase_start = now;
            return;
        }
        self.phase = GymPhase::WaitingForTarget;
        self.target = None;
        self.samples.clear();
        self.cand_active = false;
        self.cand_frames = 0;
        self.wait_start = now;
        self.phase_start = now + self.o.next_round_delay_ms;
        self.reset_colour();
    }

    /// Forces the session to end (focus loss, user stop, or input error).
    pub fn abort(&mut self) {
        if !matches!(self.phase, GymPhase::Finished | GymPhase::Lost) {
            self.phase = GymPhase::Lost;
        }
    }
}

/// A square, white-channel snapshot of the QTE area for arming.
#[derive(Clone, Debug)]
pub struct RoiFrame {
    pub width: usize,
    pub height: usize,
    pub center_x: usize,
    pub center_y: usize,
    pub client_height: f64,
    pub white: Vec<f32>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct QteDetection {
    pub found: bool,
    pub offset_y: f64,
    pub score: f64,
}

/// Resolution-independent hexagon presence check.  Samples brightness along all
/// six sides for a range of radii; a bright hexagonal band shows up as a
/// high-coverage plateau in the radial profile.  Both 0 and 30 degree hexagon
/// orientations are tried.
pub fn detect_qte(roi: &RoiFrame) -> QteDetection {
    let none = QteDetection::default();
    let h = roi.client_height;
    if h < 100.0 || roi.white.is_empty() {
        return none;
    }
    let dys = [0.0, -0.010, 0.010, -0.020, 0.020];
    for &dy in &dys {
        let mut best: Option<QteDetection> = None;
        for orient in 0..2 {
            if let Some(mut d) = try_profile(roi, dy * h, orient) {
                if best.map_or(true, |b| d.score > b.score) {
                    d.offset_y = dy * h;
                    best = Some(d);
                }
            }
        }
        if let Some(d) = best {
            return d;
        }
    }
    none
}

fn try_profile(roi: &RoiFrame, dy: f64, orient: usize) -> Option<QteDetection> {
    let h = roi.client_height;
    let step = (h / 2880.0).max(0.5);
    let r_min = 0.032 * h;
    let r_max = 0.170 * h;
    let count = ((r_max - r_min) / step).floor() as usize + 1;
    if count < 4 {
        return None;
    }
    let mut coverage = vec![0.0f64; count];
    let mut mean = vec![0.0f64; count];
    let per_side = 12usize;
    let total = (per_side * 6) as f64;
    let offset = if orient == 0 {
        0.0
    } else {
        std::f64::consts::FRAC_PI_6
    };

    for (ri, (cov, mn)) in coverage.iter_mut().zip(mean.iter_mut()).enumerate() {
        let r = r_min + ri as f64 * step;
        let mut hits = 0i32;
        let mut sum = 0.0;
        for s in 0..6 {
            let a = s as f64 * std::f64::consts::PI / 3.0 + offset;
            let ca = a.cos();
            let sa = a.sin();
            for j in 0..per_side {
                let t = (j as f64 + 0.5) / per_side as f64 - 0.5;
                let x = roi.center_x as f64 + r * (ca - t * sa);
                let y = roi.center_y as f64 + dy + r * (sa + t * ca);
                let ix = x.round() as isize;
                let iy = y.round() as isize;
                if ix < 0 || iy < 0 || ix >= roi.width as isize || iy >= roi.height as isize {
                    continue;
                }
                let w = roi.white[iy as usize * roi.width + ix as usize];
                if w >= 140.0 {
                    hits += 1;
                }
                sum += w as f64;
            }
        }
        *cov = hits as f64 / total;
        *mn = sum / total;
    }

    // Find the strongest valid bright plateau.
    let mut best_start: Option<usize> = None;
    let mut best_end: Option<usize> = None;
    let mut best_score = 0.0f64;
    let mut i = 0usize;
    while i < count {
        while i < count && coverage[i] < 0.55 {
            i += 1;
        }
        if i >= count {
            break;
        }
        let a = i;
        while i < count && coverage[i] >= 0.55 {
            i += 1;
        }
        let b = i - 1;
        let width = (b - a + 1) as f64 * step;
        if width < 0.8 || width > 0.045 * h {
            continue;
        }
        let mut cov = 0.0;
        let mut mn = 0.0;
        let mut peak = 0.0f64;
        for k in a..=b {
            cov += coverage[k];
            mn += mean[k];
            peak = peak.max(coverage[k]);
        }
        let n = (b - a + 1) as f64;
        cov /= n;
        mn /= n;
        if peak < 0.72 || mn < 148.0 {
            continue;
        }
        let score = width * cov * (mn / 255.0);
        if score > best_score {
            best_score = score;
            best_start = Some(a);
            best_end = Some(b);
        }
    }

    let a = best_start?;
    let b = best_end?;
    let _ = (a, b);
    Some(QteDetection {
        found: true,
        offset_y: dy,
        score: best_score,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn render_scanline(
        h: f64,
        span_frac: f64,
        target_r: f64,
        target_w: f64,
        ring_r: f64,
        ring_w: f64,
        feedback: Option<i32>,
        show_ring: bool,
    ) -> ScanFrame {
        render_scanline_ring(
            h,
            span_frac,
            target_r,
            target_w,
            ring_r,
            ring_w,
            feedback,
            show_ring,
            [232.0, 231.0, 225.0],
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_scanline_ring(
        h: f64,
        span_frac: f64,
        target_r: f64,
        target_w: f64,
        ring_r: f64,
        ring_w: f64,
        feedback: Option<i32>,
        show_ring: bool,
        ring_color: [f32; 3],
    ) -> ScanFrame {
        let half = (h * span_frac).ceil() as isize;
        let width = (half * 2 + 1) as usize;
        let center = half as usize;
        let mut pixels = vec![0u32; width];

        let white = [232.0f32, 231.0, 225.0];
        let green = [72.0f32, 224.0, 96.0];
        let red = [232.0f32, 64.0, 56.0];

        for i in 0..width {
            let x = i as f64 - center as f64;
            let radial = x.abs();
            // Dark, slightly noisy backdrop.
            let noise = (((i as u64 * 2654435761u64) % 7) as f32) - 3.0;
            let mut rgb = [31.0 + noise, 32.0 + noise, 35.0 + noise];
            if radial <= 0.022 * h {
                rgb = [186.0, 185.0, 180.0]; // painted mouse icon at the centre
            }

            let cov_t = band_cov(radial, target_r, target_w);
            if cov_t > 0.0 {
                let color = match feedback {
                    Some(1) => green,
                    Some(-1) => red,
                    _ => white,
                };
                for c in 0..3 {
                    rgb[c] = rgb[c] * (1.0 - cov_t as f32) + color[c] * cov_t as f32;
                }
            }

            if show_ring && feedback.is_none() {
                let cov_l = band_cov(radial, ring_r, ring_w);
                if cov_l > 0.0 {
                    for c in 0..3 {
                        rgb[c] = rgb[c] * (1.0 - cov_l as f32) + ring_color[c] * cov_l as f32;
                    }
                }
            }

            let r = rgb[0].round().clamp(0.0, 255.0) as u32;
            let g = rgb[1].round().clamp(0.0, 255.0) as u32;
            let b = rgb[2].round().clamp(0.0, 255.0) as u32;
            pixels[i] = (r << 16) | (g << 8) | b;
        }

        ScanFrame::from_bgr_pixels(&pixels, center, h, 0.0)
    }

    fn band_cov(x: f64, r: f64, w: f64) -> f64 {
        let inner = r - w * 0.5;
        let outer = r + w * 0.5;
        ((x + 0.5).min(outer) - (x - 0.5).max(inner)).clamp(0.0, 1.0)
    }

    #[test]
    fn detects_target_and_moving_band() {
        let o = TrackerOptions::default();
        let h = 1440.0;
        let f = render_scanline(h, 0.21, 0.100 * h, 12.0, 0.160 * h, 2.0, None, true);
        let bands = find_bands(&f, 0.036 * h, 0.195 * h, &o);
        assert!(bands.len() >= 2, "bands: {:?}", bands);
        assert!(
            (bands[0].center - 0.100 * h).abs() < 0.6,
            "target {:?}",
            bands[0]
        );
        assert!((bands[0].width - 12.0).abs() < 1.2, "width {:?}", bands[0]);
        assert!(
            (bands[1].center - 0.160 * h).abs() < 0.6,
            "ring {:?}",
            bands[1]
        );
        assert!(bands.iter().all(|b| b.center > 0.03 * h));
    }

    #[test]
    fn reads_feedback_colour() {
        let o = TrackerOptions::default();
        let h = 1440.0;
        let target = Band {
            inner: 0.100 * h - 5.0,
            outer: 0.100 * h + 5.0,
            center: 0.100 * h,
            width: 10.0,
        };
        for &(col, expect) in &[(1, 1), (-1, -1)] {
            let f = render_scanline(h, 0.21, 0.100 * h, 10.0, 0.160 * h, 2.0, Some(col), false);
            assert_eq!(result_colour(&f, target, &o), expect);
        }
        let f = render_scanline(h, 0.21, 0.100 * h, 10.0, 0.160 * h, 2.0, None, true);
        assert_eq!(result_colour(&f, target, &o), 0);

        // A target like the tracker's measured band on the first simulated rep.
        let target2 = Band {
            inner: 98.0,
            outer: 109.0,
            center: 103.5,
            width: 11.0,
        };
        for &(col, expect) in &[(1, 1), (-1, -1)] {
            let f = render_scanline(h, 0.21, 0.072 * h, 12.0, 0.160 * h, 2.0, Some(col), false);
            assert_eq!(result_colour(&f, target2, &o), expect);
        }
    }

    fn synthetic_roi(
        h: f64,
        target_r: f64,
        thickness: f64,
        actual_dy: f64,
        orient: usize,
    ) -> RoiFrame {
        let half = (0.235 * h).ceil() as usize;
        let size = half * 2 + 1;
        let mut white = vec![0.0f32; size * size];
        let offset = if orient == 0 {
            0.0
        } else {
            std::f64::consts::FRAC_PI_6
        };
        let mut normals = [0.0f64; 6];
        for s in 0..6 {
            let a = s as f64 * std::f64::consts::PI / 3.0 + offset;
            normals[s] = a;
        }
        for iy in 0..size {
            for ix in 0..size {
                let x = ix as f64 - half as f64;
                let y = iy as f64 - half as f64 - actual_dy;
                if x * x + y * y <= (0.022 * h) * (0.022 * h) {
                    white[iy * size + ix] = 186.0;
                    continue;
                }
                let mut m = 0.0f64;
                for &a in &normals {
                    let v = (x * a.cos() + y * a.sin()).abs();
                    if v > m {
                        m = v;
                    }
                }
                let d = (m - target_r).abs();
                if d <= thickness * 0.5 {
                    white[iy * size + ix] = 230.0;
                } else {
                    white[iy * size + ix] = 31.0;
                }
            }
        }
        RoiFrame {
            width: size,
            height: size,
            center_x: half,
            center_y: half,
            client_height: h,
            white,
        }
    }

    #[test]
    fn locates_hexagon_at_multiple_sizes() {
        for &h in &[720.0, 1080.0, 1440.0, 2160.0] {
            let dy = 0.0;
            let roi = synthetic_roi(h, 0.085 * h, 0.010 * h, dy, 0);
            let d = detect_qte(&roi);
            assert!(d.found, "not found at h={}", h);
            assert!(
                (d.offset_y - dy).abs() < 0.5,
                "h={} dy offset {}",
                h,
                d.offset_y
            );
        }
    }

    #[test]
    fn locator_finds_shifted_and_rotated_hexagon() {
        let h = 1440.0;
        let roi = synthetic_roi(h, 0.085 * h, 0.010 * h, 0.012 * h, 1);
        let d = detect_qte(&roi);
        assert!(d.found);
        assert!(
            (d.offset_y - 0.012 * h).abs() < 0.004 * h,
            "offset {}",
            d.offset_y
        );
    }

    struct RoundSpec {
        target_r: f64,
        target_w: f64,
        speed: f64,
        start_r: f64,
    }

    struct SimRound {
        target_r: f64,
        target_w: f64,
        speed: f64,
        start_r: f64,
        ring_start_at: f64,
        result_at: Option<f64>,
        result_colour: Option<i32>,
        result_recorded: bool,
        feedback_started_at: Option<f64>,
        next_round_at: Option<f64>,
    }

    impl SimRound {
        fn ring_x(&self, t: f64) -> f64 {
            if t <= self.ring_start_at {
                return self.start_r;
            }
            let x = self.start_r - self.speed * (t - self.ring_start_at);
            x.max(self.target_r - 0.06 * 1440.0)
        }
    }

    struct SimOutcome {
        clicks: usize,
        tracker_hits: usize,
        tracker_misses: usize,
        game_hits: usize,
        game_misses: usize,
        calibrated_lead: f64,
        elapsed_s: f64,
        final_phase: GymPhase,
    }

    #[allow(clippy::too_many_arguments)]
    fn simulate(
        h: f64,
        fps: f64,
        result_delay: f64,
        sample_ms: f64,
        start_delay: f64,
        result_hold: f64,
        accept_fraction: f64,
        ring_peak: f32,
        specs: &[RoundSpec],
    ) -> SimOutcome {
        let frame_ms = 1000.0 / fps;
        let mut tracker = GymTracker::new(TrackerOptions::default());
        let mut round_idx = 0usize;
        let mut t = 0.0f64;
        tracker.begin(t);
        let mut round = make_round(&specs[0], 0.0, start_delay);
        let mut pending_due: Option<f64> = None;
        let mut game_hits = 0usize;
        let mut game_misses = 0usize;
        let mut clicks = 0usize;
        let mut guard = 0u64;

        while t < 120_000.0 && guard < 2_000_000 {
            t += sample_ms;
            guard += 1;

            // Deliver a scheduled click to the game at its exact due time.
            if let Some(due) = pending_due {
                if t >= due {
                    tracker.notify_click_sent(due);
                    pending_due = None;
                    clicks += 1;
                    if round.result_at.is_none() {
                        // Input is evaluated on the next rendered frame.
                        let eval_t = ((due + result_delay) / frame_ms).ceil() * frame_ms;
                        let x_eval = round.ring_x(eval_t);
                        // Hit when the shrinking outline overlaps the target
                        // border (both borders have thickness).
                        let hit = (x_eval - round.target_r).abs()
                            <= round.target_w * accept_fraction + 1.0;
                        round.result_at = Some(eval_t);
                        round.result_colour = Some(if hit { 1 } else { -1 });
                    }
                }
            }

            // Feedback becomes visible when the game has processed the click.
            if round.result_at.map_or(false, |r| t >= r) && !round.result_recorded {
                round.result_recorded = true;
                round.feedback_started_at = round.result_at;
                round.next_round_at = Some(round.result_at.unwrap() + result_hold);
                if round.result_colour == Some(1) {
                    game_hits += 1;
                } else {
                    game_misses += 1;
                }
            }

            // If far too late without a click, the QTE fails and the next one starts.
            if round.result_at.is_none() && round.ring_x(t) < round.target_r - 0.045 * h - 1.0 {
                round.result_at = Some(t);
                round.result_colour = Some(-1);
                round.next_round_at = Some(t + result_hold);
            }

            // Start the next QTE.
            if let Some(next) = round.next_round_at {
                if t >= next && round.feedback_started_at.is_some() {
                    // Only advance after the feedback has been displayed for its hold.
                    if t >= round.feedback_started_at.unwrap() + result_hold {
                        if round_idx + 1 < specs.len() && round_idx + 1 < 15 {
                            round_idx += 1;
                            round = make_round(&specs[round_idx], t, start_delay);
                        } else {
                            // No more rounds: leave the last feedback up.
                            round.next_round_at = None;
                        }
                    }
                }
            }

            let feedback = if round.result_recorded {
                round.result_colour
            } else {
                None
            };
            let ring_x = if round.result_recorded {
                round.target_r
            } else {
                round.ring_x((t / frame_ms).floor() * frame_ms)
            };
            let frame = render_scanline_ring(
                h,
                0.21,
                round.target_r,
                round.target_w,
                ring_x,
                2.0,
                feedback,
                !round.result_recorded,
                [ring_peak, ring_peak, ring_peak],
            );
            let frame = ScanFrame {
                time_ms: t,
                ..frame
            };
            let action = tracker.process(&frame);
            if action.click && pending_due.is_none() && tracker.phase() == GymPhase::ClickScheduled
            {
                pending_due = Some(action.due_ms);
            }
            if tracker.phase() == GymPhase::Finished {
                break;
            }
            if tracker.phase() == GymPhase::Lost {
                break;
            }
        }
        let elapsed_s = t / 1000.0;
        SimOutcome {
            clicks,
            tracker_hits: tracker.hits(),
            tracker_misses: tracker.misses(),
            game_hits,
            game_misses,
            calibrated_lead: tracker.effective_lead_ms(),
            elapsed_s,
            final_phase: tracker.phase(),
        }
    }

    fn make_round(spec: &RoundSpec, started_at: f64, start_delay: f64) -> SimRound {
        SimRound {
            target_r: spec.target_r,
            target_w: spec.target_w,
            speed: spec.speed,
            start_r: spec.start_r,
            ring_start_at: started_at + start_delay,
            result_at: None,
            result_colour: None,
            result_recorded: false,
            feedback_started_at: None,
            next_round_at: None,
        }
    }

    fn hard_specs(h: f64) -> Vec<RoundSpec> {
        let s = h / 1440.0;
        let widths = [
            12.0, 11.0, 10.0, 9.0, 8.0, 7.0, 6.0, 5.0, 4.5, 4.0, 3.6, 3.4, 3.2, 3.0, 2.8,
        ];
        let radii = [
            0.072, 0.080, 0.064, 0.094, 0.076, 0.086, 0.068, 0.100, 0.083, 0.091, 0.075, 0.097,
            0.079, 0.089, 0.081,
        ];
        let speeds = [
            0.22, 0.24, 0.26, 0.27, 0.29, 0.31, 0.33, 0.35, 0.37, 0.39, 0.41, 0.43, 0.45, 0.47,
            0.49,
        ];
        (0..15)
            .map(|i| RoundSpec {
                target_r: radii[i] * h,
                target_w: widths[i] * s,
                speed: speeds[i] * s,
                start_r: 0.155 * h,
            })
            .collect()
    }

    #[test]
    fn simulation_1440p_144hz_like() {
        let h = 1440.0;
        let specs = hard_specs(h);
        let out = simulate(h, 144.0, 14.0, 0.7, 350.0, 320.0, 0.5, 230.0, &specs);
        eprintln!(
            "1440p: clicks={} hits={} misses={} game_hits={} game_misses={} lead={:.2} t={:.1}s",
            out.clicks,
            out.tracker_hits,
            out.tracker_misses,
            out.game_hits,
            out.game_misses,
            out.calibrated_lead,
            out.elapsed_s
        );
        assert_eq!(out.clicks, 15);
        assert_eq!(out.tracker_hits + out.tracker_misses, 15);
        assert!(out.tracker_hits >= 13, "hits {}", out.tracker_hits);
        assert_eq!(
            out.final_phase,
            GymPhase::Finished,
            "the tracker must finish after 15 reps"
        );
    }

    #[test]
    fn simulation_resolutions_and_feedback_delays() {
        for &(h, fps, delay) in &[
            (720.0, 60.0, 20.0),
            (1080.0, 144.0, 17.0),
            (1440.0, 144.0, 14.0),
            (1440.0, 60.0, 24.0),
            (2160.0, 144.0, 12.0),
            (2160.0, 240.0, 30.0),
        ] {
            let specs = hard_specs(h);
            let out = simulate(h, fps, delay, 0.7, 350.0, 320.0, 0.5, 230.0, &specs);
            eprintln!(
                "h={} delay={}: clicks={} hits={} misses={} game_hits={} game_misses={} lead={:.2}",
                h,
                delay,
                out.clicks,
                out.tracker_hits,
                out.tracker_misses,
                out.game_hits,
                out.game_misses,
                out.calibrated_lead
            );
            assert_eq!(out.clicks, 15, "h={} delay={}", h, delay);
            assert_eq!(out.tracker_hits + out.tracker_misses, 15);
            assert_eq!(
                out.final_phase,
                GymPhase::Finished,
                "h={} delay={}",
                h,
                delay
            );
            assert!(
                out.tracker_hits >= 12,
                "h={} delay={} hits={}",
                h,
                delay,
                out.tracker_hits
            );
        }
    }

    #[test]
    fn dim_moving_outline_is_detected() {
        let o = TrackerOptions::default();
        let h = 1440.0;
        // The real game draws the shrinking frame much dimmer than the target
        // border, especially at lower resolutions.
        let f = render_scanline_ring(
            h,
            0.21,
            0.072 * h,
            12.0,
            0.160 * h,
            2.0,
            None,
            true,
            [118.0, 118.0, 118.0],
        );
        let outside = find_bands_ex(
            &f,
            0.072 * h + 6.0 + 1.0,
            0.195 * h,
            &o,
            o.line_low_white,
            o.line_min_peak,
            o.line_min_contrast,
        );
        assert!(
            outside.iter().any(|b| (b.center - 0.160 * h).abs() < 0.8),
            "dim outline not found: {:?}",
            outside
        );
    }

    #[test]
    fn simulation_with_dim_outline_completes() {
        let h = 1440.0;
        let specs = hard_specs(h);
        let out = simulate(h, 144.0, 14.0, 0.7, 350.0, 320.0, 0.5, 118.0, &specs);
        eprintln!(
            "dim 1440p: clicks={} hits={} misses={} lead={:.2}",
            out.clicks, out.tracker_hits, out.tracker_misses, out.calibrated_lead
        );
        assert_eq!(out.clicks, 15);
        assert_eq!(out.tracker_hits + out.tracker_misses, 15);
        assert!(out.tracker_hits >= 12, "hits {}", out.tracker_hits);
        assert_eq!(out.final_phase, GymPhase::Finished);
    }

    #[test]
    fn emits_diagnostic_events() {
        let h = 1440.0;
        let target_r = 0.072 * h;
        let target_w = 12.0;
        let start_r = 0.16 * h;
        let speed = 0.4; // px per ms
        let mut tracker = GymTracker::new(TrackerOptions::default());
        tracker.begin(0.0);
        let mut due = None;
        for i in 0..600 {
            let t = i as f64;
            let ring_r = if t <= 50.0 {
                start_r
            } else {
                (start_r - speed * (t - 50.0)).max(target_r - 50.0)
            };
            let f = render_scanline(h, 0.21, target_r, target_w, ring_r, 2.0, None, true);
            let f = ScanFrame { time_ms: t, ..f };
            let action = tracker.process(&f);
            if action.click {
                due = Some(action.due_ms);
                break;
            }
        }
        let due = due.expect("click was never planned");
        let events = tracker.drain_events();
        assert!(events
            .iter()
            .any(|e| matches!(e, TrackerEvent::TargetAcquired { .. })));
        assert!(events
            .iter()
            .any(|e| matches!(e, TrackerEvent::ClickPlanned { .. })));

        tracker.notify_click_sent(due);
        for i in 0..4 {
            let t = due + 2.0 + i as f64;
            let f = render_scanline(h, 0.21, target_r, target_w, target_r, 2.0, Some(1), false);
            let f = ScanFrame { time_ms: t, ..f };
            tracker.process(&f);
        }
        let events = tracker.drain_events();
        assert!(events.iter().any(|e| matches!(
            e,
            TrackerEvent::Result {
                hit: true,
                latency_ms,
                ..
            } if *latency_ms > 0.0
        )));
    }
}
