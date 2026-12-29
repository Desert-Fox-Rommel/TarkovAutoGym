//! Local diagnostics logging for bug reports.
//!
//! Text logs contain timing/geometry telemetry only.  They are written
//! locally and never uploaded, and they can be disabled with `--no-logs`.
//! Optional QTE frame captures are opt-in (`--save-frames`), contain only the
//! on-screen minigame region, are capped per run, and are retention-limited.
//! Nothing here reads game memory or opens a network connection.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

const MAX_TEXT_LOGS: usize = 25;
const MAX_FRAME_DIRS: usize = 6;
const MAX_FRAMES_PER_RUN: usize = 48;
const MAX_FRAME_LABEL_CHARS: usize = 32;

fn writable_dir(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".write-test-{}", std::process::id()));
    if fs::write(&probe, b"ok").is_ok() {
        let _ = fs::remove_file(probe);
        true
    } else {
        false
    }
}

/// Returns a writable diagnostics folder.  Normally this is
/// `%LOCALAPPDATA%\TarkovGymAuto\logs`; if that is unavailable (portable use,
/// read-only install, sandbox), it falls back to `<exe dir>\logs` and then the
/// system temp folder.
pub fn logs_dir() -> PathBuf {
    let mut candidates = Vec::new();
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(base).join("TarkovGymAuto").join("logs"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("logs"));
        }
    }
    candidates.push(std::env::temp_dir().join("TarkovGymAuto").join("logs"));
    for dir in &candidates {
        if writable_dir(dir) {
            return dir.clone();
        }
    }
    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| std::env::temp_dir().join("TarkovGymAuto").join("logs"))
}

/// Opens the diagnostics folder in Explorer (used by the "Open logs" link).
/// This is the only external program the app launches on demand; it receives
/// the app's own logs folder as an argument, never user-controlled text, and
/// no shell is involved.
pub fn open_logs_folder() {
    let dir = logs_dir();
    let _ = fs::create_dir_all(&dir);
    let _ = std::process::Command::new("explorer.exe").arg(&dir).spawn();
}

fn local_now() -> (String, String) {
    let mut st = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    unsafe {
        GetLocalTime(&mut st);
    }
    let stamp = format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    );
    let display = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    );
    (stamp, display)
}

/// Deletes the oldest `gymauto-*.log` files and `frames-*` folders so only the
/// newest `MAX_TEXT_LOGS` logs and `MAX_FRAME_DIRS` frame folders remain.
/// Unrelated files and folders are never touched.
fn prune_old(dir: &Path) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    let mut logs: Vec<(String, PathBuf)> = Vec::new();
    let mut frames: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let path = entry.path();
        if name.starts_with("gymauto-") && name.ends_with(".log") && path.is_file() {
            logs.push((name, path));
        } else if name.starts_with("frames-") && path.is_dir() {
            frames.push((name, path));
        }
    }
    logs.sort_by(|a, b| a.0.cmp(&b.0));
    frames.sort_by(|a, b| a.0.cmp(&b.0));
    while logs.len() > MAX_TEXT_LOGS {
        let (_, path) = logs.remove(0);
        let _ = fs::remove_file(path);
    }
    while frames.len() > MAX_FRAME_DIRS {
        let (_, path) = frames.remove(0);
        let _ = fs::remove_dir_all(path);
    }
}

/// Frame labels are generated internally, but sanitize and length-limit them
/// anyway so a filename can never contain path separators or raw game data.
fn sanitize_label(label: &str) -> String {
    let safe: String = label
        .chars()
        .take(MAX_FRAME_LABEL_CHARS)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if safe.is_empty() {
        "frame".to_string()
    } else {
        safe
    }
}

struct FrameJob {
    path: PathBuf,
    width: usize,
    height: usize,
    bgrx: Vec<u32>,
}

fn frame_writer(rx: Receiver<FrameJob>) {
    while let Ok(job) = rx.recv() {
        if job.width == 0 || job.height == 0 || job.bgrx.len() != job.width * job.height {
            continue;
        }
        let mut rgba = Vec::with_capacity(job.width * job.height * 4);
        for &p in &job.bgrx {
            rgba.push(((p >> 16) & 255) as u8);
            rgba.push(((p >> 8) & 255) as u8);
            rgba.push((p & 255) as u8);
            rgba.push(255);
        }
        if let Some(image) = image::RgbaImage::from_raw(job.width as u32, job.height as u32, rgba) {
            let _ = image.save(&job.path);
        }
    }
}

pub struct Logger {
    start: Instant,
    file: Option<File>,
    frames_dir: Option<PathBuf>,
    frames_tx: Option<Sender<FrameJob>>,
    frame_thread: Option<JoinHandle<()>>,
    frames_queued: usize,
}

impl Logger {
    /// Creates the logger.  With `logging_enabled = false` (`--no-logs`) no
    /// directory, text log, or frame capture is created and every write is a
    /// no-op.  With `save_frames = true` (only when logging is enabled) QTE
    /// region frames are written in the background.
    pub fn new(logging_enabled: bool, save_frames: bool) -> Self {
        if !logging_enabled {
            return Self::silent();
        }
        Self::new_in(&logs_dir(), true, save_frames)
    }

    /// A logger with no file, no frame thread, and no filesystem access.
    fn silent() -> Self {
        Self {
            start: Instant::now(),
            file: None,
            frames_dir: None,
            frames_tx: None,
            frame_thread: None,
            frames_queued: 0,
        }
    }

    fn new_in(dir: &Path, logging_enabled: bool, save_frames: bool) -> Self {
        if !logging_enabled {
            return Self::silent();
        }
        let _ = fs::create_dir_all(dir);
        prune_old(dir);

        let (stamp, display) = local_now();
        let pid = std::process::id();
        let text_path = dir.join(format!("gymauto-{}-{}.log", stamp, pid));
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&text_path)
            .ok();

        let mut frames_dir = None;
        let mut frames_tx = None;
        let mut frame_thread = None;
        if save_frames {
            let fdir = dir.join(format!("frames-{}-{}", stamp, pid));
            if fs::create_dir_all(&fdir).is_ok() {
                let (tx, rx) = mpsc::channel::<FrameJob>();
                if let Ok(handle) = thread::Builder::new()
                    .name("gym-frame-writer".to_string())
                    .spawn(move || frame_writer(rx))
                {
                    frames_dir = Some(fdir);
                    frames_tx = Some(tx);
                    frame_thread = Some(handle);
                }
            }
        }

        let mut logger = Self {
            start: Instant::now(),
            file,
            frames_dir,
            frames_tx,
            frame_thread,
            frames_queued: 0,
        };
        logger.write(&format!("version={}", env!("CARGO_PKG_VERSION")));
        logger.write("log_schema=1");
        logger.write(&format!("started_local={}", display));
        logger.write("comment=timing and geometry telemetry; no game memory is accessed");
        logger.write(&format!("save_frames={}", save_frames));
        logger
    }

    pub fn write(&mut self, message: &str) {
        if let Some(file) = self.file.as_mut() {
            let elapsed = self.start.elapsed().as_secs_f64() * 1000.0;
            let _ = writeln!(file, "[{:9.1} ms] {}", elapsed, message);
            let _ = file.flush();
        }
    }

    /// Queues a QTE-region frame for background PNG writing.  Only used when
    /// launched with `--save-frames` and logging is enabled.
    pub fn frame(&mut self, label: &str, width: usize, height: usize, bgrx: &[u32]) {
        if self.frames_tx.is_none() || self.frames_dir.is_none() {
            return;
        }
        if self.frames_queued >= MAX_FRAMES_PER_RUN {
            return;
        }
        let tx = match self.frames_tx.clone() {
            Some(t) => t,
            None => return,
        };
        let dir = match self.frames_dir.as_ref() {
            Some(d) => d.clone(),
            None => return,
        };
        let safe = sanitize_label(label);
        let seq = self.frames_queued + 1;
        let filename = format!("{:03}_{}.png", seq, safe);
        let path = dir.join(&filename);
        let job = FrameJob {
            path,
            width,
            height,
            bgrx: bgrx.to_vec(),
        };
        if tx.send(job).is_ok() {
            self.frames_queued = seq;
            self.write(&format!(
                "frame={} pixels={}x{} (QTE region only; queued for PNG write)",
                filename, width, height
            ));
        }
    }
}

impl Drop for Logger {
    fn drop(&mut self) {
        self.frames_tx = None;
        if let Some(handle) = self.frame_thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::unique_temp_dir;

    fn log_files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .filter(|n| n.starts_with("gymauto-") && n.ends_with(".log"))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn frame_dirs(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.path().is_dir())
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .filter(|n| n.starts_with("frames-"))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    #[test]
    fn writes_text_and_png_frame() {
        let dir = unique_temp_dir("log-basic");
        {
            let mut log = Logger::new_in(&dir, true, true);
            log.write("hello log");
            let pixels = vec![0x00ff8040u32; 16 * 16];
            log.frame("test_frame", 16, 16, &pixels);
        }
        let logs = log_files(&dir);
        assert_eq!(logs.len(), 1);
        let text = fs::read_to_string(dir.join(&logs[0])).unwrap();
        assert!(text.contains("hello log"));
        assert!(text.contains("frame=001_test_frame.png"));
        let dirs = frame_dirs(&dir);
        assert_eq!(dirs.len(), 1);
        let png = dir.join(&dirs[0]).join("001_test_frame.png");
        assert!(png.exists(), "png was not written");
        assert!(fs::metadata(&png).unwrap().len() > 50);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn disabled_logger_writes_nothing() {
        let dir = unique_temp_dir("log-disabled").join("never-created");
        {
            let mut log = Logger::new_in(&dir, false, true);
            log.write("must not be written");
            log.frame("test_frame", 4, 4, &[0u32; 16]);
        }
        assert!(!dir.exists(), "--no-logs must not create files or folders");
    }

    #[test]
    fn retention_keeps_newest_logs_and_frames_only() {
        let dir = unique_temp_dir("log-retention");
        for i in 0..30 {
            fs::write(dir.join(format!("gymauto-20260101-{:06}-1.log", i)), b"x").unwrap();
        }
        for i in 0..9 {
            let fdir = dir.join(format!("frames-20260101-{:06}-1", i));
            fs::create_dir_all(&fdir).unwrap();
            fs::write(fdir.join("001_qte_detect.png"), b"x").unwrap();
        }
        // Unrelated entries must be left alone.
        fs::write(dir.join("notes.txt"), b"keep me").unwrap();
        fs::write(dir.join("gymauto-not-a-log.txt"), b"keep me").unwrap();
        fs::write(dir.join("frames-not-a-dir.txt"), b"keep me").unwrap();
        fs::create_dir_all(dir.join("other-dir")).unwrap();

        prune_old(&dir);

        let logs = log_files(&dir);
        assert_eq!(logs.len(), MAX_TEXT_LOGS);
        for i in 0..5 {
            assert!(
                !dir.join(format!("gymauto-20260101-{:06}-1.log", i))
                    .exists(),
                "old log {} should be removed",
                i
            );
        }
        for i in 5..30 {
            assert!(
                dir.join(format!("gymauto-20260101-{:06}-1.log", i))
                    .exists(),
                "newer log {} should be kept",
                i
            );
        }

        let dirs = frame_dirs(&dir);
        assert_eq!(dirs.len(), MAX_FRAME_DIRS);
        for i in 0..3 {
            assert!(
                !dir.join(format!("frames-20260101-{:06}-1", i)).exists(),
                "old frame dir {} should be removed",
                i
            );
        }
        for i in 3..9 {
            assert!(
                dir.join(format!("frames-20260101-{:06}-1", i)).exists(),
                "newer frame dir {} should be kept",
                i
            );
        }
        assert!(dir.join("notes.txt").exists());
        assert!(dir.join("gymauto-not-a-log.txt").exists());
        assert!(dir.join("frames-not-a-dir.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn frame_capture_is_capped_per_run() {
        let dir = unique_temp_dir("log-cap");
        {
            let mut log = Logger::new_in(&dir, true, true);
            let pixels = vec![0x00102030u32; 4];
            for i in 0..(MAX_FRAMES_PER_RUN + 12) {
                log.frame(&format!("click{:02}_sent", i), 2, 2, &pixels);
            }
        }
        let dirs = frame_dirs(&dir);
        assert_eq!(dirs.len(), 1);
        let png_count = fs::read_dir(dir.join(&dirs[0])).unwrap().flatten().count();
        assert_eq!(png_count, MAX_FRAMES_PER_RUN);
        let logs = log_files(&dir);
        let text = fs::read_to_string(dir.join(&logs[0])).unwrap();
        assert_eq!(text.matches("frame=").count(), MAX_FRAMES_PER_RUN);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn frame_labels_are_sanitized_and_length_limited() {
        assert_eq!(sanitize_label("qte_detect"), "qte_detect");
        assert_eq!(sanitize_label("click01_sent"), "click01_sent");
        assert_eq!(sanitize_label("..\\/evil name"), "____evil_name");
        assert_eq!(sanitize_label(""), "frame");
        let long = "a".repeat(100);
        assert_eq!(sanitize_label(&long).len(), MAX_FRAME_LABEL_CHARS);
        assert!(!sanitize_label("a/b\\c:d*e?f\"g<h>i|j")
            .contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']));
    }
}
