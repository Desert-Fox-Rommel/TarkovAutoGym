# Tarkov Gym Auto

A small **Rust** Windows app that completes the Escape from Tarkov hideout gym QTE for you.

> ## Read this first
>
> - **Automation may violate Escape from Tarkov's rules.** This project contains no anti-cheat evasion, stealth, input humanization/randomization, process hiding, obfuscation, or detection bypass. **Detection and ban risk exist.** You use it at your own risk. It is not undetectable and not "ban safe".
> - **A failed rep can break your character's limb.** Before any live test, have a splint ready and confirm the normal QTE is visible: a **separate target border plus the shrinking outline** (see [If the gym looks broken](#if-the-gym-looks-broken)).
> - **Live-tested on Tarkov 1.4.0.0.49581 (PvP S), 2560×1440, on 2026-12-29:** one full set completed with **15/15 green** clicks, 0 red, 0 unconfirmed. Other resolutions, refresh rates, upscaling/overlay setups, and future game updates remain unverified. A failed rep can still break a limb, and automation may still violate the game's rules.
> - The app is **screen-reading only** and **never connects to the network**. Administrator rights are requested only because Windows otherwise silently blocks synthetic mouse input from a lower-privilege process to an elevated game window.

It is **screen-reading only**:

- captures a strip of pixels from the desktop with GDI (`BitBlt`),
- tracks the shrinking white hexagon against the target hexagon,
- predicts the click moment from several recent positions,
- sends an ordinary left click through Windows `SendInput`.

It does **not** attach to, inject into, hook, patch, or read/write memory of the game, and it does not touch game files or the network. Before each click it parks the cursor at the QTE centre so the synthetic click cannot land on this panel or another window.

## Quick start

1. Start Tarkov in **Windowed** or **Borderless Fullscreen** mode. Exclusive Fullscreen can return black frames from the desktop capture.
2. Make sure the gym is built and you have at least **60 Energy and 60 Hydration**.
3. Run `TarkovGymAuto.exe` and accept the **UAC prompt**. The app relaunches itself elevated because Windows requires it for synthetic mouse input to reach an elevated game. The panel then opens in the top-left corner, always on top. Only one copy can run at a time.
4. Stand at the gym equipment and press **F8** to arm.
   - The panel says `ARMED`.
   - Switch to Tarkov if needed.
5. Confirm the QTE shows the normal target border plus the shrinking outline while it is still large. A failed rep can break a limb — keep a splint ready.
6. Press **F** ("Use gym") and let the QTE start. The app detects the QTE, parks the cursor at the QTE centre, clicks the reps, and shows the result.

Do not click the panel while a run is active: that takes focus away from the game and cancels the run (use **F8**, **F12**, or **Esc** instead). If you arm from the panel with the mouse button, that is fine: the cursor is moved into the game before the first click.

Each press of F8 handles **one set** (up to 15 reps). Press F8 again, F12, or Esc to stop. The app only clicks while the game window it started watching is the foreground window. It never re-arms itself after a set, abort, or restart.

| Key | Action |
| --- | --- |
| **F8** | Arm / cancel / stop scanning |
| **F12** or **Esc** | Stop immediately |
| **Close window** | Close the panel and stop the worker |

### Command-line flags

Only these exact flags are accepted. Any other argument opens an error dialog and the app exits without starting (nothing is forwarded through the UAC relaunch).

| Flag | Purpose |
| --- | --- |
| `--save-frames` | Opt in to saving PNGs of the QTE region for visual bug reports. Forwarded through the elevated relaunch. |
| `--no-logs` | Opt out of local diagnostics for this run: no text log and no QTE frames are written. Forwarded through the elevated relaunch. If combined with `--save-frames`, no frames are saved. |
| `--no-elevate` | Development-only bypass of the UAC relaunch. Clicks may be blocked when the game is elevated. Not forwarded (the relaunched copy is already elevated). |

## Controls

| Control | Purpose |
| --- | --- |
| `ARM AUTO-GYM · F8` | Arms one set; while active it becomes cancel/stop |
| `STOP · F12 / ESC` | Same as the emergency stop hotkey |
| `− / + 1.5 ms` | Timing nudge, saved to `%LOCALAPPDATA%\TarkovGymAuto\settings.ini` |
| `Open logs` | Opens the local diagnostics folder in Explorer |

The **LEAD** tile shows the current click lead in milliseconds. The app measures the delay between its click and the first frame where the game shows green/red feedback, keeps the median of recent measurements, and compensates for a fraction of one visual frame. That measured lead is used automatically for later reps. The first rep uses 22 ms, which is intentionally conservative for the larger early targets.

If many late reps turn red, nudge the lead in the direction suggested by the frozen frame:

- ring still **outside** the target → clicked too early → lower the nudge;
- ring already **inside** the target → clicked too late → raise the nudge.

The nudge is added to the automatically learned lead and does not disable learning.

## Logs and bug reports

Every launch writes a local text log by default to:

```text
%LOCALAPPDATA%\TarkovGymAuto\logs\gymauto-<local date>-<pid>.log
```

The panel's **Open logs** link opens that folder. Logs are written locally and are never uploaded automatically. The newest 25 text logs and 6 frame folders are kept. Nothing is sent over the network, and there is no analytics, telemetry upload, remote config, or auto-updater.

**Opting out:** launch with `--no-logs` to disable all local diagnostics for that run. No text log and no QTE frames are written, and the panel footer says so. Logs remain on by default so bug reports are possible.

Each text log includes:

- app version, elevation state, manual timing nudge, frame-capture flag;
- client resolution and QTE locator score when a session starts;
- target-band geometry, line-fit slope, predicted crossing, planned click time, actual send time, and wake-up lateness for every click;
- result colour, click-to-feedback latency, auto-learned lead, unconfirmed results, and the session end reason.

It contains timing/geometry telemetry only. It does not contain screenshots by default, and it does not log usernames, file paths, window titles, chat, inventory, credentials, or game memory. Review a log before sharing it.

For visual problems (for example, "I only see one hexagon"), relaunch **with QTE-region frame capture**:

```powershell
.\TarkovGymAuto.exe --save-frames
```

The elevated relaunch keeps this flag. This saves PNG images of only the square QTE region at QTE detection and at each click into `logs\frames-<date>-<pid>\` (up to 48 frames per run; the newest 6 frame folders are kept). The images include the gym background around the overlay — review them before sharing. Frame capture is off by default and is disabled by `--no-logs`.

### Reporting a bug

Use the GitHub bug-report template and attach:

1. the newest `gymauto-*.log` file (required unless you ran with `--no-logs`);
2. the matching `frames-*` folder if the problem is visual (recommended);
3. your game resolution, monitor refresh rate, and whether DLSS/FSR/overlays were enabled.

What to look for in the log when triaging:

- `result_unconfirmed` means no green/red appeared within the result wait;
- a large `wake_late_ms` means Windows delayed the click after the timer fired;
- `late_fallback=true` means the normal scheduling window was missed and the click was sent late;
- a `target_acquired` width far outside the expected range suggests a malformed or glitched QTE visual;
- `click_refused reason=...` means the safe-input gate refused a planned click (for example `not_foreground` or `button_already_held`); the session then stops;
- `session_end reason=aborted` includes the focus/stop reason in `detail`.

## Security and false positives

The app is meant to be predictable and hard to misfire. It is **not** an anti-cheat evasion tool.

### Safe-input guarantees

- **Every click is gated.** The only code that presses the left mouse button is `SafeClicker::try_click` in `src/safety.rs`. It re-checks immediately before the press that the app is armed, a session is active, the tracker actually planned a click, fewer than 15 reps were sent in this set, the exact game window being watched is the foreground window, and the physical left mouse button is not already held.
- **No persisted or automatic arming.** The armed state exists only in memory inside the running process. It is never written to settings. Ending a set for any reason (completed, QTE lost, abort, focus loss, error, shutdown) clears the armed state; restarting always starts disarmed and requires an explicit F8.
- **Guaranteed mouse-up.** Each click holds the button for about 32 ms. The release is explicit on the normal path, happens when an abort (focus loss, Esc/F12, stop, focus change, shutdown, state error) interrupts the hold, runs from `Drop` on early returns and during unwinding, and is additionally forced by a process-wide panic hook before the panic unwinds. The release profile uses `panic = "unwind"` (not `abort`) so `Drop` runs. The worker is wrapped in `catch_unwind` and the panel shows an error instead of continuing. The UI shutdown path joins the worker and performs a final best-effort release.
- **One copy at a time.** A session-local Windows named mutex (`Local\TarkovGymAuto.SingleInstance.v1`) makes a second copy show a clear message and exit before it can arm or click. The check also runs before the UAC prompt so an already-running copy does not trigger another prompt.
- **Elevation argument hygiene.** The UAC relaunch passes only allowlisted flags (`--save-frames`, `--no-logs`), built from fixed strings with Windows-correct quoting; `--no-elevate` is not forwarded. Unknown, empty, non-Unicode, or path-like arguments are rejected with an error dialog before elevation, logging, or the UI starts.
- **Panic handling instead of aborting mid-click.** Runtime `.unwrap()`/`.expect()` calls were removed from UI and worker paths, including mutex locks (poisoned state is handled: the UI recovers, while the click path treats it as a stop). The release profile unwinds instead of aborting, the worker is wrapped in `catch_unwind`, and the panic hook releases the mouse before unwinding.

### Data minimization and privacy

- **No network access.** The binary contains no sockets, HTTP client, analytics, remote config, or auto-updater. The only network activity in the build process is Cargo fetching crates when you build online.
- **Local logs with an opt-out.** Text logs stay in the local logs folder and can be disabled with `--no-logs`. They contain timing/geometry telemetry only — no usernames, file paths, window titles, chat, inventory, credentials, or memory contents.
- **Opt-in, bounded frames.** `--save-frames` is off by default, captures only the square QTE region, is capped at 48 frames per run, and older frame folders are pruned (6 kept). Frames do include the gym background around the overlay; review before sharing.
- **Only Explorer is launched on demand.** The `Open logs` link runs `explorer.exe` with the app's own logs folder; no shell is invoked and no user-supplied text is passed. The only other process launch is the app relaunching its own executable through `ShellExecuteW("runas")`, which is required for elevation.

### Local file safety

- **Settings are hostile-input safe.** Only `lead_offset=` is read from `%LOCALAPPDATA%\TarkovGymAuto\settings.ini`. Files larger than 512 bytes are rejected before reading, the read is size-capped, non-finite values are rejected, and valid values are clamped to ±15 ms. Malformed or oversized files fall back to the default (0 ms). An `armed=` key is never read.
- **No external code or config loading.** The app never loads DLLs, scripts, plugins, or configs from user-supplied paths. It uses only the Windows APIs linked into the executable and its two fixed local files (settings and logs).
- **Generated filenames only.** Log and frame names are built internally from the local timestamp and process id. Frame labels come from internal constants and are sanitized (ASCII alphanumeric, `_`, `-`; length-capped) before use.

### What this is not

- No stealth, process/window hiding, obfuscation, driver, kernel component, or anti-cheat bypass.
- No input humanization, timing randomization, or other detection-evasion behavior. Timing follows measured visual feedback so the QTE is hit at the right moment; that is the app's only purpose.
- It does not press F, move the character, read game state, or interact with the game except through screen pixels and an ordinary left click while Tarkov is foreground.
- It does not make automation allowed. **Using it may get your account banned, and a failed rep can break a limb.** Automation of gameplay can violate Tarkov's rules; check the current official rules yourself. No claim of being undetectable or ban-safe is made.
- If the process is force-killed (Task Manager / `taskkill /F`) or Windows loses power during the ~32 ms hold, no user-mode cleanup can run. Normal abort, focus loss, stop keys, errors, panics, and window close are all covered.

## What is verified

### Live test — 2026-12-29

One full gym set was played live on **Tarkov 1.4.0.0.49581 (PvP S)** with a **2560×1440** game client, UAC elevation, and `--save-frames` enabled. The local log (`gymauto-20261229-021703-13416.log`) records:

- `session_end reason=completed clicks=15 hits=15 misses=0 unconfirmed=0` — **15/15 green**, 0 red, 0 unconfirmed;
- 15 `click_planned` and 15 `click_sent` events, no refusals, no lost/late fallbacks, no `result_unconfirmed`;
- the initial 22 ms lead auto-calibrated from the first result onward and settled at **6.035 ms** effective lead;
- click wake lateness was +0.2 to +0.3 ms on the steady clicks, +4.08 ms on the first click (still green), and under +1 ms on the last two;
- the 16 QTE-region frames were queued, the session ended as `completed`, and the app shut down cleanly.

This confirms one set on that client, resolution, and game version. It does not prove behaviour at other resolutions, refresh rates, FSR/DLSS/overlay configurations, or after future Tarkov updates.

### Automated tests

`cargo test --locked --offline` passes **38 tests**:

- existing screen-reading and timing logic: band/threshold extraction with sub-pixel centres, including 1-pixel-wide and **dim translucent** outlines; white/green/red result classification; 2D QTE locator at 720p, 1080p, 1440p and 2160p in both hexagon orientations; full 15-rep simulations at simulated 60–240 Hz with input latency and frame-quantised feedback; 15/15 synthetic runs at 1440p @ 144 Hz (and other resolution/refresh combinations), including the dim-outline scenario; tracker diagnostics events; tracker finishing after 15 reps;
- safe-input regression tests: no click when not foreground, after abort, when not armed, without a session, without a planned click, when the left button is already held, when Windows rejects the press, after 15 reps, and on a second press without release; `Drop` releases on normal exits and during unwinding after a simulated panic mid-hold; abort/disarm never auto-rearms; stop-reason precedence;
- single-instance named mutex: a second holder is refused, the guard is shared across threads, and the mutex is released when dropped;
- argument allowlisting: only `--save-frames`, `--no-logs`, `--no-elevate` are accepted; unknown, empty, path-like, shell-metacharacter, and non-Unicode arguments are rejected; the relaunch forwards only allowlisted diagnostic flags; quoting rules;
- logger: text+PNG writing, retention (25 logs / 6 frame folders, unrelated files untouched), 48-frame cap, label sanitization, and `--no-logs` creating no files;
- settings: clamping, rejecting NaN/inf/garbage, rejecting oversized files and text, ignoring any `armed=` key.

**Not live-verified:** other resolutions, refresh rates, upscaling/overlay configurations, and future game updates. Earlier work replayed real gym footage from Tarkov 1.0.2 and an older reference demo through the tracker: with the dim-outline fix the tracker acquired the target and scheduled a click just before the reference gameplay's green feedback, while the old strict threshold missed the dim outer outline. Full recorded-video replay is not equivalent to a live test: the recorded feedback was triggered by the original player, not by this app's synthetic click.

The dim-outline fix was made after an earlier live attempt failed. A frame-by-frame review of Tarkov footage showed that the **shrinking outer hexagon is much dimmer than the inner target border** (often only 108–145 on an 8-bit brightness scale in a 360p capture), so the previous absolute-white filter (peak ≥ 158) could skip it. Line detection now uses separate, looser brightness/contrast thresholds while target detection stays strict. The same development line added self-elevation, cursor parking, local diagnostics logging, optional QTE frame capture, and bug-report support. This **v0.1.0** public release adds the security and false-positive hardening described above (pre-release development builds used internal 1.x version numbers).

If an attempt fails, inspect the newest log (and optionally `--save-frames` images) before changing timing: `target_acquired` present but no `click_planned` points at the outer-outline detection; `click_refused` points at a foreground/button-state issue; `result_unconfirmed` or a visible ring outside/inside the target points at timing.

### If the gym looks broken

Some Tarkov/upscaling combinations (community reports mention FSR/DLSS and overlays; patch 1.0.5 also had a gym visual glitch) leave only a single shrinking, filled-looking hexagon and **no target border**. That is a rendering bug, not a tracking failure: no screen-reading tool can aim at an invisible target reliably. Before arming, look for the fixed target border along with the smaller shrinking frame. If only one hexagon is visible, turn off upscaling/overlays, leave and re-enter the gym, or restart the game. The app may still click a visible band even when the target is missing, which can end in a failed rep; do not use it in that state.

## Requirements and limitations

- Windows 10/11 x64.
- A working OpenGL 3.3+ driver (the UI uses eframe/egui with glow).
- The game must be in **Windowed** or **Borderless Fullscreen**. Exclusive Fullscreen may prevent GDI from seeing the frame.
- Keep the panel out of the QTE area. The default top-left position is clear of the bottom-centre QTE; if you move it over the minigame, the sampled pixels will include the panel.
- The app does not press F for you; you press F at the gym equipment, then it takes over. This avoids sending stray interaction keys while you are not at the gym.
- The app requires administrator rights (it relaunches itself with a UAC prompt). Elevation is used **only** because Windows blocks synthetic input from a lower-privilege process to an elevated game window. Pass `--no-elevate` only for development; clicks may be blocked in that mode.
- The app moves the cursor to the QTE centre before each click. If you deliberately move the cursor somewhere else during a run, the next click parks it back.
- Only one copy can run at a time (named mutex).
- Text diagnostics are saved locally by default (`--no-logs` disables them). QTE-region PNGs are saved only with `--save-frames`. The timing nudge is persisted locally. Nothing is sent over the network.
- The app does not connect to the network, check for updates, or download anything at runtime.

## Build from source

Requires a recent stable Rust toolchain with the MSVC target (for example `rustup default stable-msvc`). `Cargo.lock` is committed and builds use `--locked`.

```powershell
cargo fmt --check
cargo test --locked --offline
cargo build --release --locked --offline
```

If crates are not in the local Cargo cache yet, omit `--offline` so Cargo can fetch them. Or run the release helper:

```powershell
.\build.ps1 -Offline
```

`build.ps1` runs the formatting check, the tests, a locked release build, copies the executable to `dist\TarkovGymAuto.exe`, and writes `dist\SHA256SUMS.txt` (SHA-256 of the executable). Pass `-SkipChecks` to skip formatting/tests for a quick local build.

### Release checklist

1. `cargo fmt --check`
2. `cargo test --locked --offline`
3. `cargo build --release --locked --offline` (or `.\build.ps1 -Offline`)
4. Confirm `dist\SHA256SUMS.txt` was generated and verify it:

   ```powershell
   Get-FileHash .\dist\TarkovGymAuto.exe -Algorithm SHA256
   Get-Content .\dist\SHA256SUMS.txt
   ```

5. Attach `TarkovGymAuto.exe` and `SHA256SUMS.txt` to the GitHub release.
6. Dependency audit (when network/cargo-audit is available): `cargo audit --file Cargo.lock -D warnings` (or `cargo deny check` with a deny.toml). Last recorded run: **2026-12-29**, `cargo-audit 0.23.0` with 1698 advisories loaded, **233 crate dependencies scanned, 0 vulnerabilities and 0 warnings** (`-D warnings` exit code 0). `cargo-deny` was not installed in that environment and was not run; re-run both after dependency changes.
7. Code signing is recommended if you have a Windows code-signing certificate: sign `TarkovGymAuto.exe` before publishing and keep the signed binary and `SHA256SUMS.txt` together. The project has no auto-updater; users download releases manually and can verify the checksum.

## Project layout

| File | Contents |
| --- | --- |
| `src/main.rs` | egui panel, worker state machine, click scheduling, panic hook, wiring |
| `src/core.rs` | platform-independent scan-line measurement, tracker, telemetry events, QTE locator, tests |
| `src/safety.rs` | safe-input gate (`SafeClicker`), stop-reason policy, regression tests |
| `src/capture.rs` | GDI screen capture, foreground-game detection, UAC relaunch, single-instance mutex, `SendInput` mouse backend |
| `src/cli.rs` | strict flag allowlist, Windows argument quoting, relaunch forwarding, tests |
| `src/settings.rs` | size-limited/clamped settings parsing and persistence, tests |
| `src/logger.rs` | local text logs, log/frame retention, optional background PNG frame capture, `--no-logs` |
| `.github/ISSUE_TEMPLATE/bug_report.md` | bug-report template pointing at logs and frames |
| `build.ps1` | locked release build helper with optional checks and `SHA256SUMS.txt` |
| `Cargo.lock` | committed dependency lockfile (builds use `--locked`) |
| `dist/TarkovGymAuto.exe` | Built single-file executable |
| `dist/SHA256SUMS.txt` | SHA-256 checksum of the built executable |

## How the QTE timing works

1. `capture.rs` finds the foreground game window, takes its client rectangle, and reads a 2D square near `(width/2, 0.75 × height)` to confirm the gym QTE is visible.
2. Once armed, the worker reads a single-pixel-high strip through the centre of the hexagons. This is only a few hundred pixels per frame and is fast enough to sample far above the game's refresh rate.
3. `core.rs` finds bright bands on both sides of the target. The innermost band is the fixed target hexagon; the next outline outside it is the shrinking hexagon. The shrinking outline is often translucent/dim, so line detection uses its own lower peak/contrast thresholds. Band centres come from the centroid of the antialiased brightness profile, so they stay sub-pixel accurate even on thin borders.
4. A line is fitted to recent outline positions. When its predicted crossing of the target centre is close, the app parks the cursor at the QTE centre, waits on a high-resolution timer, passes the safe-input gate in `safety.rs`, and clicks.
5. After each click it keeps reading the target band. Green/red feedback gives the result and the first feedback frame's time gives the click-to-feedback delay. The warning and safety checks (foreground lost, Esc/F12, mouse already held, stop requested, shutdown) can abort before a click is sent and interrupt a hold.

No game memory, DLLs, overlays, hooks, or network connections are used.

## License

MIT — see `LICENSE`.
