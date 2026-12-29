//! Tarkov Gym Auto — a screen-reading autoclicker for the hideout gym QTE.
//!
//! The tool never opens, patches, attaches to, or injects into the game.  It
//! reads a few hundred pixels per frame from the desktop with GDI and sends
//! ordinary mouse input through Windows SendInput.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod capture;
mod cli;
mod core;
mod logger;
mod safety;
mod settings;

use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use capture::{
    foreground_game_client, foreground_is, key_down, move_cursor, GdiCapture, SystemMouse,
    KEY_ESCAPE, KEY_F12, KEY_F8,
};
use cli::CliArgs;
use core::{
    detect_qte, GymPhase, GymTracker, RoiFrame, ScanFrame, TrackerAction, TrackerEvent,
    TrackerOptions, MAX_REPS,
};
use eframe::egui::{self, Color32, RichText};
use logger::{open_logs_folder, Logger};
use safety::SafeClicker;
use settings::{load_settings, save_manual_offset, OFFSET_LIMIT_MS, OFFSET_STEP_MS};
use windows_sys::Win32::Foundation::HWND;

const INITIAL_LEAD_MS: f64 = 22.0;
const MIN_LEAD_MS: f64 = 6.0;
const MAX_LEAD_MS: f64 = 80.0;
const CLICK_HOLD_MS: f64 = 32.0;
const MAX_SESSION_MS: f64 = 180_000.0;

// ---------------------------------------------------------------------------
// Shared state between the UI thread and the automation worker
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Idle,
    Armed,
    Running,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Idle,
    Armed,
    Running,
    Good,
    Bad,
}

struct Shared {
    headline: String,
    detail: String,
    tone: Tone,
    mode: Mode,
    clicks: usize,
    hits: usize,
    misses: usize,
    auto_lead_ms: f64,
    manual_offset_ms: f64,
    calibrated: bool,

    // One-shot UI commands, consumed by the worker.
    toggle_req: bool,
    stop_req: bool,
    shutdown: bool,
}

impl Shared {
    fn new(offset: f64) -> Self {
        Self {
            headline: "READY".to_string(),
            detail: "Arm with F8, then press F at the gym equipment.".to_string(),
            tone: Tone::Idle,
            mode: Mode::Idle,
            clicks: 0,
            hits: 0,
            misses: 0,
            auto_lead_ms: INITIAL_LEAD_MS,
            manual_offset_ms: offset,
            calibrated: false,
            toggle_req: false,
            stop_req: false,
            shutdown: false,
        }
    }
}

#[derive(Clone)]
struct View {
    headline: String,
    detail: String,
    tone: Tone,
    mode: Mode,
    clicks: usize,
    hits: usize,
    misses: usize,
    auto_lead_ms: f64,
    calibrated: bool,
    dirty: bool,
}

impl View {
    fn new() -> Self {
        Self {
            headline: "READY".to_string(),
            detail: "Arm with F8, then press F at the gym equipment.".to_string(),
            tone: Tone::Idle,
            mode: Mode::Idle,
            clicks: 0,
            hits: 0,
            misses: 0,
            auto_lead_ms: INITIAL_LEAD_MS,
            calibrated: false,
            dirty: true,
        }
    }

    fn status(&mut self, headline: &str, detail: String, tone: Tone) {
        if self.headline != headline || self.detail != detail || self.tone != tone {
            self.headline = headline.to_string();
            self.detail = detail;
            self.tone = tone;
            self.dirty = true;
        }
    }

    fn flush(&mut self, shared: &Arc<Mutex<Shared>>) {
        if !self.dirty {
            return;
        }
        if let Ok(mut s) = shared.lock() {
            s.headline = self.headline.clone();
            s.detail = self.detail.clone();
            s.tone = self.tone;
            s.mode = self.mode;
            s.clicks = self.clicks;
            s.hits = self.hits;
            s.misses = self.misses;
            s.auto_lead_ms = self.auto_lead_ms;
            s.calibrated = self.calibrated;
            self.dirty = false;
        }
    }
}

/// Locks the shared state, recovering the data if a panic poisoned the mutex.
/// Used by the UI and by shutdown/panic handling; the worker's abort check
/// deliberately treats a poisoned lock as a stop instead.
fn lock_shared(shared: &Arc<Mutex<Shared>>) -> MutexGuard<'_, Shared> {
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// Hotkey edge detection
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Edge {
    down: bool,
}

impl Edge {
    fn pressed(&mut self, down: bool) -> bool {
        let rising = down && !self.down;
        self.down = down;
        rising
    }
}

// ---------------------------------------------------------------------------
// Screen-reading helpers
// ---------------------------------------------------------------------------

fn elapsed_ms(start: &Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

/// Square ROI reused while armed, waiting for the gym QTE to appear.
struct ArmCapture {
    cap: GdiCapture,
    size: usize,
    half: usize,
    client_width: i32,
    client_height: i32,
}

/// State for one armed observation loop.  Nothing here outlives the worker
/// thread or touches the game process beyond reading desktop pixels.
struct ActiveSession {
    tracker: GymTracker,
    stripe: GdiCapture,
    hwnd: HWND,
    stripe_left: i32,
    stripe_top: i32,
    center_index: usize,
    client_height: f64,
    hold_ms: f64,
    started_ms: f64,
    cursor_x: i32,
    cursor_y: i32,
    debug_roi: Option<DebugRoi>,
}

/// Optional QTE-region capture retained only when `--save-frames` is used.
struct DebugRoi {
    cap: GdiCapture,
    left: i32,
    top: i32,
    width: usize,
    height: usize,
}

enum StepOutcome {
    Continue,
    Finished,
    Lost,
    Aborted(String),
}

/// Returns a human-readable reason if an in-progress click/session must stop.
fn abort_requested(shared: &Arc<Mutex<Shared>>, hwnd: HWND) -> Option<String> {
    let foreground = foreground_is(hwnd);
    let esc = key_down(KEY_ESCAPE);
    let f12 = key_down(KEY_F12);
    match shared.lock() {
        Ok(s) => safety::stop_reason(foreground, esc, f12, s.stop_req, s.shutdown, false)
            .map(str::to_string),
        // A poisoned lock means the UI/worker state is not trustworthy: stop
        // for safety rather than continuing to click.
        Err(_) => Some("Internal state error.".to_string()),
    }
}

fn capture_frame(active: &ActiveSession, start: &Instant) -> Option<ScanFrame> {
    let t0 = elapsed_ms(start);
    if !active.stripe.capture(active.stripe_left, active.stripe_top) {
        return None;
    }
    let t1 = elapsed_ms(start);
    let frame_time = (t0 + t1) * 0.5;
    Some(ScanFrame::from_bgr_pixels(
        active.stripe.pixels(),
        active.center_index,
        active.client_height,
        frame_time,
    ))
}

fn handle_scheduled_click(
    active: &mut ActiveSession,
    due_ms: f64,
    start: &Instant,
    shared: &Arc<Mutex<Shared>>,
    logger: &mut Logger,
    input: &mut SafeClicker<SystemMouse>,
) -> StepOutcome {
    // Park the pointer at the QTE centre before the click.  This guarantees
    // the synthetic click lands on the game and cannot hit this always-on-top
    // panel if the real cursor was left over it.  Doing it now (tens of ms
    // before the click) keeps SetCursorPos out of the final timing loop.
    let _ = move_cursor(active.cursor_x, active.cursor_y);

    // Wait for due_ms with sub-millisecond precision.  Only the last couple
    // of milliseconds are spun; the rest yields to the OS.
    loop {
        let now = elapsed_ms(start);
        if now >= due_ms {
            break;
        }
        if let Some(reason) = abort_requested(shared, active.hwnd) {
            return StepOutcome::Aborted(reason);
        }
        let left = due_ms - now;
        if left > 2.0 {
            thread::sleep(Duration::from_millis(1));
        } else {
            std::hint::spin_loop();
        }
    }

    if let Some(reason) = abort_requested(shared, active.hwnd) {
        return StepOutcome::Aborted(reason);
    }

    // The only mouse press in the program.  SafeClicker re-checks every
    // invariant immediately before pressing: armed, active session, planned
    // click, rep limit, game window foreground, and left button not already
    // held.  Its Drop guard plus the panic hook release the button on every
    // exit path, including a panic while the button is down.
    if let Err(refusal) = input.try_click(active.hwnd, true) {
        logger.write(&format!("click_refused reason={}", refusal.code()));
        return StepOutcome::Aborted(refusal.message().to_string());
    }
    let click_at = elapsed_ms(start);
    active.tracker.notify_click_sent(click_at);
    let clicks = active.tracker.clicks_sent();
    let target = active.tracker.target();
    logger.write(&format!(
        "click_sent click={} at_ms={:.2} due_ms={:.2} wake_late_ms={:+.2} target_center={:.2} target_width={:.2}",
        clicks,
        click_at,
        due_ms,
        click_at - due_ms,
        target.map(|t| t.center).unwrap_or(f64::NAN),
        target.map(|t| t.width).unwrap_or(f64::NAN),
    ));
    log_debug_frame(active, logger, &format!("click{:02}_sent", clicks));

    // Keep sampling while the button is held.  Fast feedback can become
    // visible inside this window, and its first-seen time calibrates the
    // timing for subsequent reps.  An abort while held breaks out, releases
    // the button explicitly below, and then reports the abort.
    let up_at = click_at + active.hold_ms;
    let mut hold_abort: Option<String> = None;
    loop {
        let now = elapsed_ms(start);
        if now >= up_at {
            break;
        }
        if let Some(reason) = abort_requested(shared, active.hwnd) {
            hold_abort = Some(reason);
            break;
        }
        if let Some(frame) = capture_frame(active, start) {
            let _ = active.tracker.process(&frame);
        }
        thread::sleep(Duration::from_millis(1));
    }
    if !input.release() {
        logger.write("mouse_release_failed");
    }
    if let Some(reason) = hold_abort {
        return StepOutcome::Aborted(reason);
    }
    StepOutcome::Continue
}

fn process_session_step(
    active: &mut ActiveSession,
    start: &Instant,
    shared: &Arc<Mutex<Shared>>,
    logger: &mut Logger,
    input: &mut SafeClicker<SystemMouse>,
) -> StepOutcome {
    if let Some(reason) = abort_requested(shared, active.hwnd) {
        return StepOutcome::Aborted(reason);
    }
    if elapsed_ms(start) - active.started_ms > MAX_SESSION_MS {
        return StepOutcome::Aborted("Session time limit reached.".to_string());
    }

    let frame = match capture_frame(active, start) {
        Some(f) => f,
        None => return StepOutcome::Aborted("Screen capture failed.".to_string()),
    };
    let action: TrackerAction = active.tracker.process(&frame);
    // Log target/planning events before a click is sent so the click_sent
    // line follows its click_planned line in the log.
    log_tracker_events(logger, &mut active.tracker);

    if action.click && active.tracker.phase() == GymPhase::ClickScheduled {
        let outcome = handle_scheduled_click(active, action.due_ms, start, shared, logger, input);
        log_tracker_events(logger, &mut active.tracker);
        match outcome {
            StepOutcome::Continue => {}
            other => return other,
        }
    }

    match active.tracker.phase() {
        GymPhase::Finished => StepOutcome::Finished,
        GymPhase::Lost => StepOutcome::Lost,
        _ => StepOutcome::Continue,
    }
}

fn build_stripe(
    client_left: i32,
    client_top: i32,
    client_width: i32,
    client_height: i32,
    offset_y: f64,
) -> Option<(GdiCapture, i32, i32, usize, usize)> {
    let h = client_height as f64;
    let base_cx = client_width / 2;
    let base_cy = (h * 0.75).round() as i32;
    let half = (h * 0.21).ceil() as i32;
    let width = (half * 2 + 1) as usize;
    let left_rel = (base_cx - half).clamp(0, (client_width - width as i32).max(0));
    let center_index = (base_cx - left_rel).clamp(0, width as i32 - 1) as usize;
    let scan_y_rel = (base_cy + offset_y.round() as i32).clamp(0, client_height - 1);
    let cap = GdiCapture::new(width, 1)?;
    Some((
        cap,
        client_left + left_rel,
        client_top + scan_y_rel,
        center_index,
        scan_y_rel as usize,
    ))
}

/// Captures the square search area and looks for the hexagonal QTE.
fn capture_qte(
    arm: &mut Option<ArmCapture>,
    client: capture::ClientInfo,
) -> Option<core::QteDetection> {
    let h = client.height as f64;
    let half = (h * 0.235).ceil() as i32;
    let size = (half * 2 + 1) as usize;
    let need_new = match arm {
        Some(a) => {
            a.client_width != client.width || a.client_height != client.height || a.size != size
        }
        None => true,
    };
    if need_new {
        let cap = GdiCapture::new(size, size)?;
        *arm = Some(ArmCapture {
            cap,
            size,
            half: half as usize,
            client_width: client.width,
            client_height: client.height,
        });
    }
    let a = arm.as_mut()?;
    if a.size != size || a.half != half as usize {
        return None;
    }

    let base_cx = client.width / 2;
    let base_cy = (h * 0.75).round() as i32;
    let size_i = size as i32;
    let left_rel = (base_cx - half).clamp(0, (client.width - size_i).max(0));
    let top_rel = (base_cy - half).clamp(0, (client.height - size_i).max(0));
    if !a.cap.capture(client.left + left_rel, client.top + top_rel) {
        return None;
    }

    let pixels = a.cap.pixels();
    if pixels.len() != size * size {
        return None;
    }
    let mut white = Vec::with_capacity(pixels.len());
    for &p in pixels {
        let b = (p & 255) as u8;
        let g = ((p >> 8) & 255) as u8;
        let r = ((p >> 16) & 255) as u8;
        white.push(r.min(g).min(b) as f32);
    }
    let roi = RoiFrame {
        width: size,
        height: size,
        center_x: (base_cx - left_rel) as usize,
        center_y: (base_cy - top_rel) as usize,
        client_height: h,
        white,
    };
    let det = detect_qte(&roi);
    if det.found {
        Some(det)
    } else {
        None
    }
}

fn build_debug_roi(client: capture::ClientInfo) -> Option<DebugRoi> {
    let h = client.height as f64;
    let half = (h * 0.235).ceil() as i32;
    let size = (half * 2 + 1) as usize;
    let base_cx = client.width / 2;
    let base_cy = (h * 0.75).round() as i32;
    let size_i = size as i32;
    let left_rel = (base_cx - half).clamp(0, (client.width - size_i).max(0));
    let top_rel = (base_cy - half).clamp(0, (client.height - size_i).max(0));
    let cap = GdiCapture::new(size, size)?;
    Some(DebugRoi {
        cap,
        left: client.left + left_rel,
        top: client.top + top_rel,
        width: size,
        height: size,
    })
}

fn log_debug_frame(active: &mut ActiveSession, logger: &mut Logger, label: &str) {
    if let Some(roi) = active.debug_roi.as_ref() {
        if roi.cap.capture(roi.left, roi.top) {
            logger.frame(label, roi.width, roi.height, roi.cap.pixels());
        }
    }
}

fn log_tracker_events(logger: &mut Logger, tracker: &mut GymTracker) {
    for event in tracker.drain_events() {
        match event {
            TrackerEvent::TargetAcquired {
                time_ms,
                center,
                width,
                inner,
                outer,
            } => logger.write(&format!(
                "target_acquired time_ms={:.2} center={:.2} width={:.2} inner={:.2} outer={:.2}",
                time_ms, center, width, inner, outer
            )),
            TrackerEvent::ClickPlanned {
                time_ms,
                due_ms,
                crossing_ms,
                target_center,
                target_width,
                slope,
                x_now,
                samples,
                span_ms,
                late_fallback,
            } => logger.write(&format!(
                "click_planned time_ms={:.2} due_ms={:.2} crossing_ms={:.2} target_center={:.2} target_width={:.2} slope_px_per_ms={:.4} x_now={:.2} samples={} span_ms={:.2} late_fallback={}",
                time_ms, due_ms, crossing_ms, target_center, target_width, slope, x_now, samples, span_ms, late_fallback
            )),
            TrackerEvent::Result {
                time_ms,
                hit,
                latency_ms,
                clicks,
                auto_lead_ms,
                calibrated,
            } => logger.write(&format!(
                "result time_ms={:.2} outcome={} latency_ms={:.2} clicks={} auto_lead_ms={:.3} calibrated={}",
                time_ms,
                if hit { "green" } else { "red" },
                latency_ms,
                clicks,
                auto_lead_ms,
                calibrated
            )),
            TrackerEvent::Unconfirmed { time_ms, clicks } => logger.write(&format!(
                "result_unconfirmed time_ms={:.2} clicks={} (no green/red within the result wait)",
                time_ms, clicks
            )),
            TrackerEvent::Lost { time_ms } => {
                logger.write(&format!("tracker_lost time_ms={:.2}", time_ms))
            }
        }
    }
}

fn log_session_end(
    logger: &mut Logger,
    tracker: &GymTracker,
    reason: &str,
    detail: &str,
    manual_offset: f64,
) {
    logger.write(&format!(
        "session_end reason={} clicks={} hits={} misses={} unconfirmed={} auto_lead_ms={:.3} manual_offset_ms={:.3} effective_lead_ms={:.3} calibrated={} detail={:?}",
        reason,
        tracker.clicks_sent(),
        tracker.hits(),
        tracker.misses(),
        tracker.unconfirmed(),
        tracker.learned_latency_ms(),
        manual_offset,
        tracker.effective_lead_ms(),
        tracker.has_calibration(),
        detail
    ));
}

// ---------------------------------------------------------------------------
// Automation worker
// ---------------------------------------------------------------------------

fn worker(shared: Arc<Mutex<Shared>>, args: CliArgs) {
    let _timer = capture::TimerResolution::new();
    let start = Instant::now();
    let logging_enabled = !args.no_logs;
    let save_frames = args.save_frames && logging_enabled;
    let mut logger = Logger::new(logging_enabled, save_frames);
    let mut input: SafeClicker<SystemMouse> = SafeClicker::new(SystemMouse, MAX_REPS);
    let mut saved_offset = load_settings().manual_offset_ms;
    logger.write(&format!("elevated={}", capture::is_elevated()));
    logger.write(&format!("manual_offset_ms={:.3}", saved_offset));

    let mut view = View::new();
    view.auto_lead_ms = INITIAL_LEAD_MS;
    view.flush(&shared);

    let mut f8_edge = Edge::default();
    let mut f12_edge = Edge::default();
    let mut esc_edge = Edge::default();
    let mut armed = false;
    let mut session: Option<ActiveSession> = None;
    let mut arm_capture: Option<ArmCapture> = None;

    loop {
        // Hotkeys are edge-triggered. Poll both edges even if the first is
        // already true so a second key press is not missed.
        let f8_now = f8_edge.pressed(key_down(KEY_F8));
        let f12_now = f12_edge.pressed(key_down(KEY_F12));
        let esc_now = esc_edge.pressed(key_down(KEY_ESCAPE));
        let stop_key = f12_now || esc_now;

        let (ui_toggle, ui_stop, shutdown, offset) = match shared.lock() {
            Ok(mut s) => {
                let t = std::mem::take(&mut s.toggle_req);
                let st = std::mem::take(&mut s.stop_req);
                (t, st, s.shutdown, s.manual_offset_ms)
            }
            Err(_) => {
                logger.write("state_lock_error");
                break;
            }
        };
        if shutdown {
            logger.write("shutdown requested");
            break;
        }

        let toggle = f8_now || ui_toggle;
        let stop = stop_key || ui_stop;

        if (offset - saved_offset).abs() > 1e-9 {
            saved_offset = offset;
            save_manual_offset(offset);
            logger.write(&format!("manual_offset_ms={:.3}", offset));
            if let Some(s) = session.as_mut() {
                s.tracker.lead_offset_ms = offset;
            }
        }

        // An active session owns the loop until it finishes, loses the QTE,
        // or is stopped/focus is lost.
        if let Some(mut active) = session.take() {
            if stop || toggle {
                active.tracker.abort();
                log_tracker_events(&mut logger, &mut active.tracker);
                log_session_end(&mut logger, &active.tracker, "aborted", "Stopped.", offset);
                if !input.end_session() {
                    logger.write("mouse_release_failed");
                }
                finish_stopped(&active, "Stopped.".to_string(), &shared, &mut view);
                armed = false;
                view.flush(&shared);
                continue;
            }

            let outcome =
                process_session_step(&mut active, &start, &shared, &mut logger, &mut input);
            match outcome {
                StepOutcome::Continue => {
                    sync_session_view(&mut view, &active);
                    view.flush(&shared);
                    session = Some(active);
                    thread::sleep(Duration::from_millis(1));
                }
                StepOutcome::Finished => {
                    let detail = final_summary(&active.tracker, "Workout complete.");
                    log_session_end(&mut logger, &active.tracker, "completed", &detail, offset);
                    if !input.end_session() {
                        logger.write("mouse_release_failed");
                    }
                    finish_completed(&active, &shared, &mut view);
                    armed = false;
                    view.flush(&shared);
                }
                StepOutcome::Lost => {
                    let detail = final_summary(
                        &active.tracker,
                        "The QTE disappeared before the set finished.",
                    );
                    log_session_end(&mut logger, &active.tracker, "qte_lost", &detail, offset);
                    if !input.end_session() {
                        logger.write("mouse_release_failed");
                    }
                    finish_lost(&active, &shared, &mut view);
                    armed = false;
                    view.flush(&shared);
                }
                StepOutcome::Aborted(reason) => {
                    active.tracker.abort();
                    log_session_end(&mut logger, &active.tracker, "aborted", &reason, offset);
                    if !input.end_session() {
                        logger.write("mouse_release_failed");
                    }
                    finish_stopped(&active, reason, &shared, &mut view);
                    armed = false;
                    view.flush(&shared);
                }
            }
            continue;
        }

        if armed {
            if stop || toggle {
                armed = false;
                input.disarm();
                logger.write("disarmed reason=cancel");
                view.mode = Mode::Idle;
                view.clicks = 0;
                view.hits = 0;
                view.misses = 0;
                view.auto_lead_ms = INITIAL_LEAD_MS;
                view.calibrated = false;
                view.status(
                    "READY",
                    "Arm with F8, then press F at the gym equipment.".to_string(),
                    Tone::Idle,
                );
                view.dirty = true;
                view.flush(&shared);
                thread::sleep(Duration::from_millis(8));
                continue;
            }

            let client = match foreground_game_client() {
                Some(c) => c,
                None => {
                    view.mode = Mode::Armed;
                    view.status(
                        "ARMED",
                        "Switch to Escape from Tarkov, then press F at the gym equipment."
                            .to_string(),
                        Tone::Armed,
                    );
                    view.dirty = true;
                    view.flush(&shared);
                    thread::sleep(Duration::from_millis(20));
                    continue;
                }
            };

            if let Some(det) = capture_qte(&mut arm_capture, client) {
                if let Some((stripe, stripe_left, stripe_top, center_index, _scan_y)) = build_stripe(
                    client.left,
                    client.top,
                    client.width,
                    client.height,
                    det.offset_y,
                ) {
                    // Arm -> active session transition lives in SafeClicker so
                    // no click can be sent without an explicit armed session.
                    if let Err(refusal) = input.begin_session() {
                        logger.write(&format!("session_start_refused reason={}", refusal.code()));
                        let _ = input.end_session();
                        armed = false;
                        view.mode = Mode::Idle;
                        view.status("READY", refusal.message().to_string(), Tone::Idle);
                        view.dirty = true;
                        view.flush(&shared);
                        continue;
                    }

                    let options = TrackerOptions {
                        auto_calibrate: true,
                        ..TrackerOptions::default()
                    };
                    let mut tracker = GymTracker::new(options);
                    tracker.lead_offset_ms = offset;
                    let now = elapsed_ms(&start);
                    tracker.begin(now);

                    let h = client.height as f64;
                    let debug_roi = if save_frames {
                        build_debug_roi(client)
                    } else {
                        None
                    };
                    let mut active = ActiveSession {
                        tracker,
                        stripe,
                        hwnd: client.hwnd,
                        stripe_left,
                        stripe_top,
                        center_index,
                        client_height: h,
                        hold_ms: CLICK_HOLD_MS,
                        started_ms: now,
                        cursor_x: client.left + client.width / 2,
                        cursor_y: client.top + (h * 0.75).round() as i32,
                        debug_roi,
                    };
                    logger.write(&format!(
                        "session_start client={}x{} locator_score={:.3} locator_offset_y={:.2} initial_lead_ms={:.3} manual_offset_ms={:.3} save_frames={}",
                        client.width,
                        client.height,
                        det.score,
                        det.offset_y,
                        INITIAL_LEAD_MS,
                        offset,
                        save_frames
                    ));
                    if save_frames {
                        if active.debug_roi.is_some() {
                            log_debug_frame(&mut active, &mut logger, "qte_detect");
                        } else {
                            logger.write("frame_capture_unavailable");
                        }
                    }

                    view.mode = Mode::Running;
                    view.clicks = 0;
                    view.hits = 0;
                    view.misses = 0;
                    view.auto_lead_ms = INITIAL_LEAD_MS;
                    view.calibrated = false;
                    view.status(
                        "RUNNING",
                        "QTE detected. Let it complete the set.".to_string(),
                        Tone::Running,
                    );
                    view.dirty = true;
                    view.flush(&shared);

                    arm_capture = None;
                    session = Some(active);
                    continue;
                }
            }

            view.mode = Mode::Armed;
            view.status(
                "ARMED",
                "Waiting for the QTE — press F at the gym equipment.".to_string(),
                Tone::Armed,
            );
            view.dirty = true;
            view.flush(&shared);
            thread::sleep(Duration::from_millis(12));
            continue;
        }

        // Idle.
        if toggle {
            armed = true;
            input.arm();
            logger.write(&format!(
                "armed manual_offset_ms={:.3} initial_lead_ms={:.3}",
                offset, INITIAL_LEAD_MS
            ));
            view.mode = Mode::Armed;
            view.clicks = 0;
            view.hits = 0;
            view.misses = 0;
            view.auto_lead_ms = INITIAL_LEAD_MS;
            view.calibrated = false;
            let detail = if foreground_game_client().is_some() {
                "Waiting for the QTE — press F at the gym equipment."
            } else {
                "Switch to Escape from Tarkov, then press F at the gym equipment."
            };
            view.status("ARMED", detail.to_string(), Tone::Armed);
            view.dirty = true;
            view.flush(&shared);
            thread::sleep(Duration::from_millis(8));
            continue;
        }

        // Keep the effective-lead tile fresh when the nudge is changed while
        // idle (the worker still owns saving and applying it).
        view.flush(&shared);
        thread::sleep(Duration::from_millis(8));
    }

    // Every exit from the loop (shutdown, state-lock error, ...) disarms and
    // releases the button.  The armed state is never persisted or restored;
    // restarting always begins disarmed.
    if !input.end_session() {
        logger.write("mouse_release_failed");
    }
    logger.write("shutdown");
    drop(logger);
    drop(session.take());
}

fn sync_session_view(view: &mut View, active: &ActiveSession) {
    let t = &active.tracker;
    let clicks = t.clicks_sent();
    let hits = t.hits();
    let misses = t.misses();
    let mut changed = view.mode != Mode::Running
        || view.clicks != clicks
        || view.hits != hits
        || view.misses != misses;
    view.mode = Mode::Running;

    if t.has_calibration() {
        let lead = t.learned_latency_ms();
        if (view.auto_lead_ms - lead).abs() > 0.01 || !view.calibrated {
            view.auto_lead_ms = lead;
            view.calibrated = true;
            changed = true;
        }
    }

    let detail = match t.phase() {
        GymPhase::AwaitingResult => {
            if clicks > 0 {
                format!("Rep {}/15 — click sent, reading the result.", clicks)
            } else {
                "Click sent, reading the result.".to_string()
            }
        }
        GymPhase::WaitingForTarget => {
            if clicks == 0 {
                "Rep 1 — locating the target hexagon.".to_string()
            } else {
                format!("Rep {}/15 — waiting for the next rep.", clicks + 1)
            }
        }
        GymPhase::Tracking => {
            format!("Rep {}/15 — tracking the shrinking outline.", clicks + 1)
        }
        GymPhase::ClickScheduled => {
            format!("Rep {}/15 — timing the click.", clicks + 1)
        }
        GymPhase::Finished => "Set complete.".to_string(),
        GymPhase::Lost => "QTE lost.".to_string(),
    };
    if view.headline != "RUNNING" || view.detail != detail || view.tone != Tone::Running {
        view.headline = "RUNNING".to_string();
        view.detail = detail;
        view.tone = Tone::Running;
        changed = true;
    }
    if changed {
        view.dirty = true;
    }
}

fn final_summary(t: &GymTracker, prefix: &str) -> String {
    let clicks = t.clicks_sent();
    let hits = t.hits();
    let misses = t.misses();
    let unconfirmed = t.unconfirmed();
    if clicks == 0 {
        return prefix.to_string();
    }
    let mut text = format!(
        "{} {} clicks · {} green · {} red",
        prefix, clicks, hits, misses
    );
    if unconfirmed > 0 {
        text.push_str(&format!(" · {} unconfirmed", unconfirmed));
    }
    text
}

fn finish_completed(active: &ActiveSession, shared: &Arc<Mutex<Shared>>, view: &mut View) {
    let t = &active.tracker;
    view.mode = Mode::Idle;
    view.clicks = t.clicks_sent();
    view.hits = t.hits();
    view.misses = t.misses();
    view.auto_lead_ms = t.learned_latency_ms();
    view.calibrated = t.has_calibration();
    let detail = final_summary(t, "Workout complete.");
    view.status("COMPLETE", detail, Tone::Good);
    view.dirty = true;
    let _ = shared;
}

fn finish_lost(active: &ActiveSession, shared: &Arc<Mutex<Shared>>, view: &mut View) {
    let t = &active.tracker;
    view.mode = Mode::Idle;
    view.clicks = t.clicks_sent();
    view.hits = t.hits();
    view.misses = t.misses();
    view.auto_lead_ms = t.learned_latency_ms();
    view.calibrated = t.has_calibration();
    let detail = final_summary(t, "The QTE disappeared before the set finished.");
    view.status("QTE LOST", detail, Tone::Bad);
    view.dirty = true;
    let _ = shared;
}

fn finish_stopped(
    active: &ActiveSession,
    reason: String,
    shared: &Arc<Mutex<Shared>>,
    view: &mut View,
) {
    let t = &active.tracker;
    view.mode = Mode::Idle;
    view.clicks = t.clicks_sent();
    view.hits = t.hits();
    view.misses = t.misses();
    view.auto_lead_ms = t.learned_latency_ms();
    view.calibrated = t.has_calibration();
    let detail = final_summary(t, &reason);
    view.status("STOPPED", detail, Tone::Bad);
    view.dirty = true;
    let _ = shared;
}

// ---------------------------------------------------------------------------
// egui front end
// ---------------------------------------------------------------------------

const BG: Color32 = Color32::from_rgb(11, 15, 20);
const CARD: Color32 = Color32::from_rgb(20, 27, 35);
const CARD_SOFT: Color32 = Color32::from_rgb(26, 34, 43);
const BORDER: Color32 = Color32::from_rgb(42, 54, 67);
const TEXT: Color32 = Color32::from_rgb(233, 240, 245);
const MUTED: Color32 = Color32::from_rgb(144, 160, 174);
const DIM: Color32 = Color32::from_rgb(98, 114, 128);
const ACCENT: Color32 = Color32::from_rgb(98, 226, 179);
const GREEN: Color32 = Color32::from_rgb(118, 235, 160);
const RED: Color32 = Color32::from_rgb(255, 116, 116);
const AMBER: Color32 = Color32::from_rgb(255, 196, 92);
const INK: Color32 = Color32::from_rgb(7, 15, 17);
const BTN: Color32 = Color32::from_rgb(33, 44, 56);

fn tone_color(tone: Tone) -> Color32 {
    match tone {
        Tone::Idle => MUTED,
        Tone::Armed => AMBER,
        Tone::Running => ACCENT,
        Tone::Good => GREEN,
        Tone::Bad => RED,
    }
}

struct GymApp {
    shared: Arc<Mutex<Shared>>,
    worker: Option<JoinHandle<()>>,
    no_logs: bool,
}

impl GymApp {
    fn new(cc: &eframe::CreationContext<'_>, args: CliArgs) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        cc.egui_ctx.all_styles_mut(|style| {
            style.spacing.item_spacing = egui::vec2(10.0, 8.0);
            style.spacing.button_padding = egui::vec2(12.0, 6.0);
            style.visuals.panel_fill = BG;
            style.visuals.window_fill = BG;
            style.visuals.extreme_bg_color = BG;
            style.visuals.selection.bg_fill = ACCENT.linear_multiply(0.35);
            style.visuals.hyperlink_color = ACCENT;
        });

        let offset = load_settings().manual_offset_ms;
        let shared = Arc::new(Mutex::new(Shared::new(offset)));
        let worker_shared = Arc::clone(&shared);
        let panic_shared = Arc::clone(&shared);
        let spawn_result = thread::Builder::new()
            .name("tarkov-gym-worker".to_string())
            .spawn(move || {
                // A panic in the worker must never leave the mouse button
                // down or leave the panel claiming it is still running.
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    worker(worker_shared, args)
                }));
                if outcome.is_err() {
                    capture::emergency_release_button();
                    let mut s = lock_shared(&panic_shared);
                    s.headline = "ERROR".to_string();
                    s.detail =
                        "The automation worker stopped unexpectedly. Nothing is being clicked."
                            .to_string();
                    s.tone = Tone::Bad;
                    s.mode = Mode::Idle;
                }
            });
        let worker = match spawn_result {
            Ok(handle) => Some(handle),
            Err(_) => {
                let mut s = lock_shared(&shared);
                s.headline = "ERROR".to_string();
                s.detail =
                    "The automation worker could not start. Nothing is being clicked.".to_string();
                s.tone = Tone::Bad;
                s.mode = Mode::Idle;
                drop(s);
                None
            }
        };
        Self {
            shared,
            worker,
            no_logs: args.no_logs,
        }
    }
}

impl eframe::App for GymApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        BG.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // Ask for a repaint even when no input arrives, so worker status
        // changes appear promptly.
        ui.ctx().request_repaint_after(Duration::from_millis(45));

        ui.painter().rect_filled(ui.max_rect(), 0.0, BG);

        let snapshot = {
            let s = lock_shared(&self.shared);
            (
                s.headline.clone(),
                s.detail.clone(),
                s.tone,
                s.mode,
                s.clicks,
                s.hits,
                s.misses,
                s.auto_lead_ms,
                s.manual_offset_ms,
                s.calibrated,
            )
        };
        let (
            headline,
            detail,
            tone,
            mode,
            clicks,
            hits,
            misses,
            auto_lead,
            manual_offset,
            calibrated,
        ) = snapshot;
        let accent = tone_color(tone);

        egui::Frame::new()
            .fill(BG)
            .inner_margin(egui::Margin::same(18))
            .show(ui, |ui| {
                let width = ui.available_width();

                // Header -------------------------------------------------
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(
                        RichText::new("TARKOV GYM")
                            .size(25.0)
                            .strong()
                            .color(TEXT),
                    );
                    ui.label(RichText::new("AUTO").size(25.0).strong().color(ACCENT));
                });
                ui.label(
                    RichText::new(format!(
                        "Hideout workout QTE assistant  ·  v{}",
                        env!("CARGO_PKG_VERSION")
                    ))
                    .size(12.5)
                    .color(MUTED),
                );
                ui.add_space(6.0);

                // Status card --------------------------------------------
                egui::Frame::new()
                    .fill(CARD)
                    .stroke(egui::Stroke::new(1.0, BORDER))
                    .corner_radius(14)
                    .inner_margin(egui::Margin::same(15))
                    .show(ui, |ui| {
                        ui.set_width(width - 32.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 9.0;
                            let (rect, _) =
                                ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
                            ui.painter().circle_filled(rect.center(), 5.0, accent);
                            ui.label(
                                RichText::new(&headline)
                                    .size(21.0)
                                    .strong()
                                    .color(accent),
                            );
                        });
                        ui.add_space(1.0);
                        ui.label(RichText::new(&detail).size(13.0).color(MUTED));
                    });
                ui.add_space(7.0);

                // Progress ----------------------------------------------
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("SET PROGRESS")
                            .size(10.5)
                            .strong()
                            .color(DIM),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{}/15", clicks))
                                .size(11.5)
                                .strong()
                                .color(MUTED),
                        );
                    });
                });
                let (bar_rect, _) =
                    ui.allocate_exact_size(egui::vec2(width, 9.0), egui::Sense::hover());
                let bar_radius = egui::CornerRadius::same(5);
                ui.painter().rect_filled(bar_rect, bar_radius, CARD_SOFT);
                let fraction = (clicks as f32 / 15.0).clamp(0.0, 1.0);
                if fraction > 0.0 {
                    let fill = if tone == Tone::Bad {
                        RED
                    } else if tone == Tone::Good {
                        GREEN
                    } else {
                        ACCENT
                    };
                    let fill_rect = egui::Rect::from_min_max(
                        bar_rect.min,
                        egui::pos2(bar_rect.left() + bar_rect.width() * fraction, bar_rect.bottom()),
                    );
                    ui.painter().rect_filled(fill_rect, bar_radius, fill);
                }
                ui.add_space(1.0);

                // Stat tiles --------------------------------------------
                let gap = 8.0;
                let tile_w = ((width - gap * 2.0) / 3.0).max(60.0);
                let effective_lead = (auto_lead + manual_offset)
                    .clamp(MIN_LEAD_MS, MAX_LEAD_MS);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    stat_tile(ui, tile_w, "GREEN", &hits.to_string(), GREEN);
                    stat_tile(ui, tile_w, "RED", &misses.to_string(), RED);
                    stat_tile(
                        ui,
                        tile_w,
                        "LEAD",
                        &format!("{:.1} ms", effective_lead),
                        ACCENT,
                    );
                });
                ui.add_space(1.0);

                // Primary action ---------------------------------------
                let (primary_label, primary_fill, primary_text) = match mode {
                    Mode::Idle => (
                        "ARM AUTO-GYM   ·   F8",
                        ACCENT,
                        INK,
                    ),
                    Mode::Armed => (
                        "CANCEL   ·   F8",
                        AMBER,
                        INK,
                    ),
                    Mode::Running => (
                        "STOP SESSION   ·   F8",
                        RED,
                        INK,
                    ),
                };
                let primary = egui::Button::new(
                    RichText::new(primary_label)
                        .size(15.0)
                        .strong()
                        .color(primary_text),
                )
                .fill(primary_fill)
                .corner_radius(12.0)
                .min_size(egui::vec2(width, 46.0));
                if ui.add(primary).clicked() {
                    if let Ok(mut s) = self.shared.lock() {
                        s.toggle_req = true;
                    }
                }

                // Secondary controls -----------------------------------
                let gap2 = 8.0;
                let stop_w = (width - gap2 * 2.0) * 0.42;
                let nudges_w = ((width - gap2 * 2.0) - stop_w) / 2.0;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap2;
                    let stop_btn = egui::Button::new(
                        RichText::new("STOP  ·  F12 / ESC").size(12.0).color(TEXT),
                    )
                    .fill(BTN)
                    .corner_radius(9.0)
                    .min_size(egui::vec2(stop_w, 34.0));
                    let enabled = mode != Mode::Idle;
                    let click = ui.add_enabled(enabled, stop_btn).clicked();
                    if click {
                        if let Ok(mut s) = self.shared.lock() {
                            s.stop_req = true;
                        }
                    }

                    let minus = egui::Button::new(
                        RichText::new(format!("− {:.1} ms", OFFSET_STEP_MS))
                            .size(12.0)
                            .color(TEXT),
                    )
                    .fill(BTN)
                    .corner_radius(9.0)
                    .min_size(egui::vec2(nudges_w, 34.0));
                    if ui.add(minus).clicked() {
                        nudge_offset(&self.shared, -OFFSET_STEP_MS);
                    }

                    let plus = egui::Button::new(
                        RichText::new(format!("+ {:.1} ms", OFFSET_STEP_MS))
                            .size(12.0)
                            .color(TEXT),
                    )
                    .fill(BTN)
                    .corner_radius(9.0)
                    .min_size(egui::vec2(nudges_w, 34.0));
                    if ui.add(plus).clicked() {
                        nudge_offset(&self.shared, OFFSET_STEP_MS);
                    }
                });
                ui.add_space(1.0);
                let nudge_text = if calibrated {
                    format!(
                        "Timing nudge {:+.1} ms (saved). Auto-lead is learning from result colour.",
                        manual_offset
                    )
                } else {
                    format!(
                        "Timing nudge {:+.1} ms (saved). Lead auto-calibrates after the first rep.",
                        manual_offset
                    )
                };
                ui.label(RichText::new(nudge_text).size(11.0).color(DIM));
                ui.add_space(3.0);

                // How to use -------------------------------------------
                egui::Frame::new()
                    .fill(CARD_SOFT)
                    .stroke(egui::Stroke::new(1.0, BORDER))
                    .corner_radius(12)
                    .inner_margin(egui::Margin::same(14))
                    .show(ui, |ui| {
                        ui.set_width(width - 28.0);
                        ui.label(
                            RichText::new("HOW TO USE")
                                .size(10.5)
                                .strong()
                                .color(DIM),
                        );
                        ui.add_space(2.0);
                        for line in [
                            "1   Stand at the gym and arm with F8.",
                            "2   Press F on the gym equipment.",
                            "3   Let it finish the 15 reps. F12 or Esc stops instantly.",
                        ] {
                            ui.label(RichText::new(line).size(12.5).color(TEXT));
                        }
                    });
                ui.add_space(4.0);

                // Footer ------------------------------------------------
                ui.label(
                    RichText::new("READS SCREEN PIXELS ONLY  ·  no memory access, injection or hooks")
                        .size(10.0)
                        .strong()
                        .color(ACCENT.linear_multiply(0.85)),
                );
                ui.label(
                    RichText::new(
                        "Use windowed / borderless mode and keep this panel clear of the QTE. Automation may violate game rules — use at your own risk.",
                    )
                    .size(10.0)
                    .color(DIM),
                );
                let (log_note, log_tip) = if self.no_logs {
                    (
                        "Logging disabled (--no-logs). Nothing is written to disk.",
                        "Started with --no-logs: no text log and no QTE frames are saved for this run.",
                    )
                } else {
                    (
                        "Logs save locally for bug reports.",
                        "Logs contain timing and geometry telemetry only and are never uploaded. QTE-region screenshots are saved only when launched with --save-frames.",
                    )
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.label(RichText::new(log_note).size(10.0).color(DIM))
                        .on_hover_text(log_tip);
                    if ui.link(RichText::new("Open logs").size(10.0)).clicked() {
                        open_logs_folder();
                    }
                });
            });
    }
}

impl Drop for GymApp {
    fn drop(&mut self) {
        {
            let mut s = lock_shared(&self.shared);
            s.shutdown = true;
            s.stop_req = true;
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        // Final belt-and-braces release after the worker has joined.
        capture::emergency_release_button();
    }
}

fn stat_tile(ui: &mut egui::Ui, width: f32, label: &str, value: &str, color: Color32) {
    egui::Frame::new()
        .fill(CARD)
        .stroke(egui::Stroke::new(1.0, BORDER))
        .corner_radius(11)
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(width - 24.0);
            ui.label(RichText::new(value).size(21.0).strong().color(color));
            ui.label(RichText::new(label).size(10.0).strong().color(DIM));
        });
}

fn nudge_offset(shared: &Arc<Mutex<Shared>>, delta: f64) {
    let mut s = lock_shared(shared);
    s.manual_offset_ms = (s.manual_offset_ms + delta).clamp(-OFFSET_LIMIT_MS, OFFSET_LIMIT_MS);
}

/// Installs a panic hook that releases a synthetic mouse hold before the
/// default hook prints the panic.  This runs for panics on any thread and
/// covers the release requirement even if unwinding is interrupted.
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        capture::emergency_release_button();
        previous(info);
    }));
}

fn main() -> eframe::Result<()> {
    // 1. Strict allowlist argument parsing.  Unknown or unsafe arguments are
    //    rejected before UAC relaunch, logging, or the UI starts.
    let args = match cli::parse_args(std::env::args_os().skip(1)) {
        Ok(a) => a,
        Err(err) => {
            capture::show_error("Tarkov Gym Auto", err.message());
            std::process::exit(2);
        }
    };

    install_panic_hook();

    // 2. Elevation.  Windows blocks synthetic input from a lower-integrity
    //    process to an elevated game window, so relaunch elevated unless
    //    already elevated or explicitly told not to (development only).
    if !capture::is_elevated() && !args.no_elevate {
        // Do not trigger a UAC prompt when a copy is already running.
        if capture::instance_exists(capture::INSTANCE_MUTEX_NAME) {
            capture::show_error(
                "Tarkov Gym Auto",
                "Tarkov Gym Auto is already running. Close the existing panel before starting another copy.",
            );
            std::process::exit(0);
        }
        capture::relaunch_elevated(&args);
    }

    // 3. Single-instance guard.  Held for the lifetime of the process so two
    //    copies can never arm and click at the same time.
    let _instance = match capture::SingleInstance::acquire(capture::INSTANCE_MUTEX_NAME) {
        Ok(guard) => guard,
        Err(capture::InstanceError::AlreadyRunning) => {
            capture::show_error(
                "Tarkov Gym Auto",
                "Tarkov Gym Auto is already running. Close the existing panel before starting another copy.",
            );
            std::process::exit(0);
        }
        Err(capture::InstanceError::Unavailable) => {
            capture::show_error(
                "Tarkov Gym Auto",
                "The single-instance guard could not be created, so Tarkov Gym Auto was not started.",
            );
            std::process::exit(1);
        }
    };

    capture::enable_dpi_awareness();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([436.0, 640.0])
            .with_min_inner_size([400.0, 580.0])
            .with_position([24.0, 24.0])
            .with_resizable(false)
            .with_always_on_top()
            .with_title(format!("Tarkov Gym Auto v{}", env!("CARGO_PKG_VERSION"))),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Tarkov Gym Auto",
        options,
        Box::new(move |cc| Ok(Box::new(GymApp::new(cc, args)))),
    );
    // Final safety net after the UI loop ends for any reason.
    capture::emergency_release_button();
    result
}

#[cfg(test)]
mod testutil {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Creates a unique, writable directory for tests.  Tries the standard
    /// temp directory first, then `%LOCALAPPDATA%\Temp`, then `target\tmp`.
    pub fn unique_temp_dir(tag: &str) -> PathBuf {
        let mut candidates: Vec<PathBuf> = vec![std::env::temp_dir()];
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            candidates.push(PathBuf::from(local).join("Temp"));
        }
        candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"));
        for base in candidates {
            if base.as_os_str().is_empty() {
                continue;
            }
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let dir = base.join(format!(
                "tarkov-gym-auto-test-{}-{}-{}",
                std::process::id(),
                tag,
                n
            ));
            if std::fs::create_dir_all(&dir).is_err() {
                continue;
            }
            let probe = dir.join(".probe");
            if std::fs::write(&probe, b"ok").is_ok() {
                let _ = std::fs::remove_file(&probe);
                return dir;
            }
        }
        std::env::temp_dir().join(format!(
            "tarkov-gym-auto-test-{}-{}",
            std::process::id(),
            tag
        ))
    }
}
