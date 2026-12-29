---
name: Bug report
about: Something went wrong during arming, tracking, clicking, or lobby detection
title: "[bug] "
labels: bug
assignees: ""
---

## What happened?

<!-- A short description of what the bot did vs. what you expected. -->

## Environment

- Windows version:
- Tarkov version (bottom-left of the game screen):
- Game resolution and mode (Windowed / Borderless / Exclusive Fullscreen):
- Monitor refresh rate:
- GPU upscaling or overlays enabled? (DLSS / FSR / GeForce overlay / etc.):
- App version (shown under the panel title, or `version=` in the log):
- Did you accept the UAC prompt? (yes/no):
- Was another copy of the app already running? (yes/no):
- Was the QTE rendering normally (separate target border + shrinking outline), or did it look glitched?

## Checklist

- [ ] I closed the old panel before launching this build (only one copy can run at a time).
- [ ] The QTE showed a separate target border plus a shrinking outline (not only one filled hexagon).
- [ ] I did not click the panel while a session was active.
- [ ] I reviewed the log and any frames for personal information before attaching them.
- [ ] I attached the newest `gymauto-*.log` from `%LOCALAPPDATA%\TarkovGymAuto\logs\` (or noted that I ran with `--no-logs`).

## Logs

Attach the newest log file:

```text
%LOCALAPPDATA%\TarkovGymAuto\logs\gymauto-*.log
```

The panel's **Open logs** link opens this folder. Logs are local only and are never uploaded automatically; the app makes no network connections. Review the file for anything you do not want to share. Logs can be disabled with `--no-logs`, but a log makes timing/visual bugs much easier to diagnose.

Useful lines when scanning the log: `target_acquired`, `click_planned`, `click_sent` (with `wake_late_ms`), `click_refused reason=...`, `result` / `result_unconfirmed`, and `session_end reason=... detail=...`.

## Optional QTE frames (recommended for visual problems)

If the problem is visual (for example, the overlay looks wrong), run the app again with:

```text
TarkovGymAuto.exe --save-frames
```

Reproduce the problem, then attach the newest `frames-*` folder from the logs directory. It contains PNGs of only the QTE region at detection and at each click (up to 48 per run). The images include the gym background around the overlay. `--save-frames` is off by default and is forwarded through the UAC relaunch.

## Extra context

<!-- Anything else useful: did it fail on rep 1? How many reps turned green/red? Did the panel show red/ERROR, or did the log show a click_refused line? -->
