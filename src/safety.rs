//! Safe-input invariants.
//!
//! This module is platform-independent and has no Windows dependencies so the
//! rules can be unit-tested with a fake mouse backend.  `SafeClicker` is the
//! only place in the application that decides whether the left mouse button
//! may be pressed, and it guarantees the button is released again on every
//! exit path, including unwinding during a panic.
//!
//! Invariants enforced before every synthetic press:
//!
//! 1. the app is armed (an explicit F8 / button press in this process),
//! 2. a session is active,
//! 3. the tracker actually planned a click,
//! 4. fewer than the per-session rep limit have been sent,
//! 5. the game window that owns the session is the foreground window,
//! 6. the physical left mouse button is not already held.
//!
//! The armed state lives only in memory.  Ending a session always disarms the
//! clicker, so nothing auto-rearms after a set, an abort, or a restart.

/// A refusal reason returned by [`SafeClicker::try_click`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickRefusal {
    NotArmed,
    SessionAlreadyActive,
    NoActiveSession,
    NoPlannedClick,
    RepLimitReached,
    NotForeground,
    ButtonAlreadyHeld,
    InputRefused,
}

impl ClickRefusal {
    /// Short machine-readable code for the local diagnostics log.
    pub fn code(self) -> &'static str {
        match self {
            ClickRefusal::NotArmed => "not_armed",
            ClickRefusal::SessionAlreadyActive => "session_already_active",
            ClickRefusal::NoActiveSession => "no_active_session",
            ClickRefusal::NoPlannedClick => "no_planned_click",
            ClickRefusal::RepLimitReached => "rep_limit_reached",
            ClickRefusal::NotForeground => "not_foreground",
            ClickRefusal::ButtonAlreadyHeld => "button_already_held",
            ClickRefusal::InputRefused => "input_refused",
        }
    }

    /// Human-readable explanation shown in the panel when a click is refused.
    pub fn message(self) -> &'static str {
        match self {
            ClickRefusal::NotArmed => "Not armed.",
            ClickRefusal::SessionAlreadyActive => "A session is already active.",
            ClickRefusal::NoActiveSession => "No active session.",
            ClickRefusal::NoPlannedClick => "No click was planned.",
            ClickRefusal::RepLimitReached => "Rep limit reached for this set.",
            ClickRefusal::NotForeground => "The game lost focus.",
            ClickRefusal::ButtonAlreadyHeld => "Left mouse button was already held.",
            ClickRefusal::InputRefused => "Windows refused the mouse input.",
        }
    }
}

/// The minimal platform surface needed to press and release the mouse safely.
/// The real implementation lives in `capture.rs`; tests use a fake.
pub trait MouseBackend {
    /// Opaque handle to the game window that owns the current session.
    type Window: Copy;

    /// True when `window` is the current foreground window.
    fn foreground_is(&self, window: Self::Window) -> bool;
    /// True when the physical (or synthetic) left mouse button is down.
    fn left_button_down(&self) -> bool;
    /// Sends a left-button press.  Returns false if Windows refused it.
    fn press_left(&mut self) -> bool;
    /// Sends a left-button release.  Returns false if Windows refused it.
    fn release_left(&mut self) -> bool;
}

/// The single gate that owns the synthetic left mouse button.
pub struct SafeClicker<B: MouseBackend> {
    backend: B,
    armed: bool,
    session_active: bool,
    holding: bool,
    clicks_this_session: usize,
    max_clicks_per_session: usize,
}

impl<B: MouseBackend> SafeClicker<B> {
    pub fn new(backend: B, max_clicks_per_session: usize) -> Self {
        Self {
            backend,
            armed: false,
            session_active: false,
            holding: false,
            clicks_this_session: 0,
            max_clicks_per_session,
        }
    }

    // State accessors are used by the regression tests and are kept as part
    // of the public safety surface.
    #[allow(dead_code)]
    pub fn is_armed(&self) -> bool {
        self.armed
    }

    #[allow(dead_code)]
    pub fn is_session_active(&self) -> bool {
        self.session_active
    }

    #[allow(dead_code)]
    pub fn is_holding(&self) -> bool {
        self.holding
    }

    #[allow(dead_code)]
    pub fn clicks_this_session(&self) -> usize {
        self.clicks_this_session
    }

    /// Arms the clicker for one upcoming set.  Cannot arm while a session is
    /// already active.
    pub fn arm(&mut self) {
        if !self.session_active {
            self.armed = true;
        }
    }

    /// Cancels an armed-but-not-yet-started state.
    pub fn disarm(&mut self) {
        if !self.session_active {
            self.armed = false;
        }
    }

    /// Starts a session.  Requires an explicit prior `arm()`; a session never
    /// begins or re-arms itself.
    pub fn begin_session(&mut self) -> Result<(), ClickRefusal> {
        if self.session_active {
            return Err(ClickRefusal::SessionAlreadyActive);
        }
        if !self.armed {
            return Err(ClickRefusal::NotArmed);
        }
        self.session_active = true;
        self.clicks_this_session = 0;
        Ok(())
    }

    /// Ends a session for any reason (finished, lost, aborted, focus loss,
    /// shutdown).  Always releases the button, clears the armed flag, and
    /// never re-arms.  Returns false only if Windows refused the release.
    pub fn end_session(&mut self) -> bool {
        let released = self.release();
        self.session_active = false;
        self.armed = false;
        released
    }

    /// Releases the left button if this clicker is currently holding it.
    /// Returns false only if Windows refused the release.
    pub fn release(&mut self) -> bool {
        if !self.holding {
            return true;
        }
        self.holding = false;
        self.backend.release_left()
    }

    /// Attempts one synthetic left click.  Every invariant is re-checked here
    /// immediately before the press, including foreground ownership and the
    /// physical button state.
    pub fn try_click(
        &mut self,
        window: B::Window,
        click_planned: bool,
    ) -> Result<(), ClickRefusal> {
        if !self.armed {
            return Err(ClickRefusal::NotArmed);
        }
        if !self.session_active {
            return Err(ClickRefusal::NoActiveSession);
        }
        if !click_planned {
            return Err(ClickRefusal::NoPlannedClick);
        }
        if self.clicks_this_session >= self.max_clicks_per_session {
            return Err(ClickRefusal::RepLimitReached);
        }
        if !self.backend.foreground_is(window) {
            return Err(ClickRefusal::NotForeground);
        }
        if self.holding || self.backend.left_button_down() {
            return Err(ClickRefusal::ButtonAlreadyHeld);
        }
        if !self.backend.press_left() {
            return Err(ClickRefusal::InputRefused);
        }
        self.holding = true;
        self.clicks_this_session += 1;
        Ok(())
    }
}

impl<B: MouseBackend> Drop for SafeClicker<B> {
    fn drop(&mut self) {
        // Best-effort release.  With the release profile using unwind (see
        // Cargo.toml) this also runs when a worker thread panics mid-hold.
        let _ = self.release();
    }
}

/// Pure decision for whether an in-progress step must stop.  `state_error`
/// is true when the shared UI/worker state could not be read; the worker
/// treats that as a stop for safety.
pub fn stop_reason(
    foreground: bool,
    esc_down: bool,
    f12_down: bool,
    stop_requested: bool,
    shutdown_requested: bool,
    state_error: bool,
) -> Option<&'static str> {
    if !foreground {
        return Some("The game lost focus.");
    }
    if esc_down || f12_down {
        return Some("Stopped with Esc / F12.");
    }
    if shutdown_requested {
        return Some("Application closed.");
    }
    if stop_requested {
        return Some("Stopped.");
    }
    if state_error {
        return Some("Internal state error.");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct FakeState {
        foreground: bool,
        physical_down: bool,
        held_by_app: bool,
        presses: usize,
        releases: usize,
        fail_press: bool,
        fail_release: bool,
    }

    #[derive(Clone)]
    struct FakeMouse(Arc<Mutex<FakeState>>);

    impl FakeMouse {
        fn new() -> (Self, Arc<Mutex<FakeState>>) {
            let state = Arc::new(Mutex::new(FakeState {
                foreground: true,
                ..FakeState::default()
            }));
            (FakeMouse(Arc::clone(&state)), state)
        }
    }

    impl MouseBackend for FakeMouse {
        type Window = u32;

        fn foreground_is(&self, _window: u32) -> bool {
            self.0.lock().map(|s| s.foreground).unwrap_or(false)
        }

        fn left_button_down(&self) -> bool {
            self.0
                .lock()
                .map(|s| s.physical_down || s.held_by_app)
                .unwrap_or(true)
        }

        fn press_left(&mut self) -> bool {
            match self.0.lock() {
                Ok(mut s) => {
                    if s.fail_press {
                        return false;
                    }
                    s.presses += 1;
                    s.held_by_app = true;
                    true
                }
                Err(_) => false,
            }
        }

        fn release_left(&mut self) -> bool {
            match self.0.lock() {
                Ok(mut s) => {
                    s.held_by_app = false;
                    if s.fail_release {
                        return false;
                    }
                    s.releases += 1;
                    true
                }
                Err(_) => false,
            }
        }
    }

    fn armed_session() -> (SafeClicker<FakeMouse>, Arc<Mutex<FakeState>>) {
        let (mouse, state) = FakeMouse::new();
        let mut clicker = SafeClicker::new(mouse, 15);
        clicker.arm();
        assert_eq!(clicker.begin_session(), Ok(()));
        (clicker, state)
    }

    #[test]
    fn refuses_click_when_not_foreground() {
        let (mut clicker, state) = armed_session();
        state.lock().unwrap().foreground = false;
        assert_eq!(clicker.try_click(1, true), Err(ClickRefusal::NotForeground));
        {
            let s = state.lock().unwrap();
            assert_eq!(s.presses, 0);
            assert!(!s.held_by_app);
        }
        // Regaining focus allows exactly the planned click.
        state.lock().unwrap().foreground = true;
        assert_eq!(clicker.try_click(1, true), Ok(()));
        assert_eq!(state.lock().unwrap().presses, 1);
    }

    #[test]
    fn refuses_click_after_abort_and_never_auto_rearms() {
        let (mut clicker, state) = armed_session();
        assert_eq!(clicker.try_click(1, true), Ok(()));
        assert!(clicker.is_holding());
        assert!(clicker.end_session());
        {
            let s = state.lock().unwrap();
            assert_eq!(s.presses, 1);
            assert_eq!(s.releases, 1);
            assert!(!s.held_by_app, "button must be released on abort");
        }
        assert!(!clicker.is_armed());
        assert!(!clicker.is_session_active());
        assert!(!clicker.is_holding());

        // Even with the game in the foreground and a click planned, the
        // aborted session cannot click again without an explicit re-arm.
        state.lock().unwrap().foreground = true;
        assert_eq!(clicker.try_click(1, true), Err(ClickRefusal::NotArmed));
        assert_eq!(
            clicker.begin_session(),
            Err(ClickRefusal::NotArmed),
            "a new session must be armed explicitly"
        );
        assert_eq!(state.lock().unwrap().presses, 1);
    }

    #[test]
    fn stops_after_fifteen_reps() {
        let (mut clicker, state) = armed_session();
        for rep in 0..15 {
            assert_eq!(clicker.try_click(1, true), Ok(()), "rep {}", rep + 1);
            assert!(clicker.release());
        }
        assert_eq!(clicker.clicks_this_session(), 15);
        // A 16th planned click in the same session is refused.
        assert_eq!(
            clicker.try_click(1, true),
            Err(ClickRefusal::RepLimitReached)
        );
        {
            let s = state.lock().unwrap();
            assert_eq!(s.presses, 15);
            assert_eq!(s.releases, 15);
            assert!(!s.held_by_app);
        }
        // Ending the session disarms; only an explicit re-arm starts a new set.
        let _ = clicker.end_session();
        assert_eq!(clicker.try_click(1, true), Err(ClickRefusal::NotArmed));
        assert_eq!(state.lock().unwrap().presses, 15);
    }

    #[test]
    fn refuses_click_without_planned_click() {
        let (mut clicker, state) = armed_session();
        assert_eq!(
            clicker.try_click(1, false),
            Err(ClickRefusal::NoPlannedClick)
        );
        assert_eq!(state.lock().unwrap().presses, 0);
    }

    #[test]
    fn refuses_click_when_not_armed_or_without_session() {
        let (mouse, state) = FakeMouse::new();
        let mut clicker = SafeClicker::new(mouse, 15);
        assert_eq!(clicker.try_click(1, true), Err(ClickRefusal::NotArmed));
        assert_eq!(clicker.begin_session(), Err(ClickRefusal::NotArmed));

        clicker.arm();
        assert!(clicker.is_armed());
        assert_eq!(
            clicker.try_click(1, true),
            Err(ClickRefusal::NoActiveSession)
        );
        assert_eq!(state.lock().unwrap().presses, 0);

        clicker.disarm();
        assert_eq!(clicker.begin_session(), Err(ClickRefusal::NotArmed));
    }

    #[test]
    fn refuses_click_when_left_button_already_held() {
        let (mut clicker, state) = armed_session();
        state.lock().unwrap().physical_down = true;
        assert_eq!(
            clicker.try_click(1, true),
            Err(ClickRefusal::ButtonAlreadyHeld)
        );
        {
            let s = state.lock().unwrap();
            assert_eq!(s.presses, 0);
            assert!(!s.held_by_app);
        }
        state.lock().unwrap().physical_down = false;

        // A second press without releasing the first is refused too.
        assert_eq!(clicker.try_click(1, true), Ok(()));
        assert_eq!(
            clicker.try_click(1, true),
            Err(ClickRefusal::ButtonAlreadyHeld)
        );
        assert_eq!(state.lock().unwrap().presses, 1);
    }

    #[test]
    fn refuses_click_when_windows_rejects_input() {
        let (mut clicker, state) = armed_session();
        state.lock().unwrap().fail_press = true;
        assert_eq!(clicker.try_click(1, true), Err(ClickRefusal::InputRefused));
        assert!(!clicker.is_holding());
        assert_eq!(clicker.clicks_this_session(), 0);
        assert_eq!(state.lock().unwrap().presses, 0);
    }

    #[test]
    fn begin_session_cannot_nest_and_arm_is_ignored_while_active() {
        let (mut clicker, _state) = armed_session();
        assert_eq!(
            clicker.begin_session(),
            Err(ClickRefusal::SessionAlreadyActive)
        );
        clicker.disarm();
        assert!(
            clicker.is_armed(),
            "cannot disarm while a session is active"
        );
        assert_eq!(clicker.try_click(1, true), Ok(()));
    }

    #[test]
    fn drop_releases_held_button() {
        let (mouse, state) = FakeMouse::new();
        {
            let mut clicker = SafeClicker::new(mouse, 15);
            clicker.arm();
            assert_eq!(clicker.begin_session(), Ok(()));
            assert_eq!(clicker.try_click(1, true), Ok(()));
            assert!(state.lock().unwrap().held_by_app);
        }
        let s = state.lock().unwrap();
        assert!(!s.held_by_app);
        assert_eq!(s.presses, 1);
        assert_eq!(s.releases, 1);
    }

    #[test]
    fn unwind_during_hold_still_releases_button() {
        let (mouse, state) = FakeMouse::new();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut clicker = SafeClicker::new(mouse, 15);
            clicker.arm();
            let _ = clicker.begin_session();
            let _ = clicker.try_click(1, true);
            assert!(clicker.is_holding());
            panic!("simulated worker panic while the mouse button is held");
        }));
        assert!(result.is_err(), "the simulated panic must unwind");
        let s = state.lock().unwrap();
        assert_eq!(s.presses, 1);
        assert_eq!(s.releases, 1, "Drop must release the button on unwind");
        assert!(!s.held_by_app);
    }

    #[test]
    fn failed_release_is_reported_but_never_leaves_clicker_holding() {
        let (mut clicker, state) = armed_session();
        state.lock().unwrap().fail_release = true;
        assert_eq!(clicker.try_click(1, true), Ok(()));
        assert!(!clicker.release(), "release failure must be reported");
        assert!(!clicker.is_holding());
        assert!(!state.lock().unwrap().held_by_app);
    }

    #[test]
    fn stop_reason_prefers_focus_loss_and_stop_keys() {
        assert_eq!(
            stop_reason(false, false, false, false, false, false),
            Some("The game lost focus.")
        );
        assert_eq!(
            stop_reason(true, true, false, false, false, false),
            Some("Stopped with Esc / F12.")
        );
        assert_eq!(
            stop_reason(true, false, true, false, false, false),
            Some("Stopped with Esc / F12.")
        );
        assert_eq!(
            stop_reason(true, false, false, false, true, false),
            Some("Application closed.")
        );
        assert_eq!(
            stop_reason(true, false, false, true, false, false),
            Some("Stopped.")
        );
        assert_eq!(
            stop_reason(true, false, false, false, false, true),
            Some("Internal state error.")
        );
        assert_eq!(stop_reason(true, false, false, false, false, false), None);
    }
}
