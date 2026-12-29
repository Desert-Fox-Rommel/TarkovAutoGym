//! Persisted local settings.
//!
//! Only the manual timing nudge is stored.  The armed state is never
//! persisted: every launch starts disarmed.  Settings files are size-limited
//! and parsed defensively; anything malformed, oversized, non-finite, or out
//! of range is ignored or clamped to the documented limits.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

pub const OFFSET_STEP_MS: f64 = 1.5;
pub const OFFSET_LIMIT_MS: f64 = 15.0;

/// Maximum accepted size of `settings.ini`.  The app writes a single short
/// line; anything larger is treated as malformed and ignored.
pub const MAX_SETTINGS_BYTES: u64 = 512;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// Manual timing nudge in milliseconds, clamped to +/- `OFFSET_LIMIT_MS`.
    pub manual_offset_ms: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            manual_offset_ms: 0.0,
        }
    }
}

pub fn settings_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    if base.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(base)
            .join("TarkovGymAuto")
            .join("settings.ini"),
    )
}

/// Parses settings text.  Unknown keys (including any hypothetical `armed=`)
/// are ignored.  A leading `lead_offset=` value must be a finite number and
/// is clamped to the allowed range; malformed values fall back to the default.
pub fn parse_settings(text: &str) -> Settings {
    if text.len() as u64 > MAX_SETTINGS_BYTES {
        return Settings::default();
    }
    for line in text.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("lead_offset=") {
            let offset = value
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(-OFFSET_LIMIT_MS, OFFSET_LIMIT_MS))
                .unwrap_or(0.0);
            return Settings {
                manual_offset_ms: offset,
            };
        }
    }
    Settings::default()
}

/// Loads settings from an explicit path, rejecting oversized files before
/// reading and capping the read even if the file grows concurrently.
pub fn load_settings_from(path: &Path) -> Settings {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return Settings::default(),
    };
    if !meta.is_file() || meta.len() > MAX_SETTINGS_BYTES {
        return Settings::default();
    }
    let file = match File::open(path) {
        Ok(f) => f,
        Err(_) => return Settings::default(),
    };
    let mut text = String::new();
    if file
        .take(MAX_SETTINGS_BYTES + 1)
        .read_to_string(&mut text)
        .is_err()
    {
        return Settings::default();
    }
    parse_settings(&text)
}

pub fn load_settings() -> Settings {
    match settings_path() {
        Some(path) => load_settings_from(&path),
        None => Settings::default(),
    }
}

pub fn save_manual_offset(value: f64) {
    let value = if value.is_finite() {
        value.clamp(-OFFSET_LIMIT_MS, OFFSET_LIMIT_MS)
    } else {
        0.0
    };
    if let Some(path) = settings_path() {
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
            let _ = fs::write(&path, format!("lead_offset={:.3}\n", value));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::unique_temp_dir;

    #[test]
    fn parses_and_clamps_manual_offset() {
        assert_eq!(parse_settings("").manual_offset_ms, 0.0);
        assert_eq!(
            parse_settings("lead_offset=-4.500\n").manual_offset_ms,
            -4.5
        );
        assert_eq!(parse_settings("lead_offset=99999").manual_offset_ms, 15.0);
        assert_eq!(parse_settings("lead_offset=-99999").manual_offset_ms, -15.0);
        assert_eq!(parse_settings("lead_offset=NaN").manual_offset_ms, 0.0);
        assert_eq!(parse_settings("lead_offset=inf").manual_offset_ms, 0.0);
        assert_eq!(parse_settings("lead_offset=-inf").manual_offset_ms, 0.0);
        assert_eq!(parse_settings("lead_offset=abc").manual_offset_ms, 0.0);
        assert_eq!(
            parse_settings("lead_offset=1.5; calc").manual_offset_ms,
            0.0
        );
        assert_eq!(
            parse_settings("junk\nlead_offset= 1.5 \n").manual_offset_ms,
            1.5
        );
        // Empty value is malformed, not a request to continue searching.
        assert_eq!(
            parse_settings("lead_offset=\nlead_offset=3").manual_offset_ms,
            0.0
        );
    }

    #[test]
    fn never_reads_an_armed_state_from_settings() {
        let s = parse_settings("armed=true\narmed=1\nlead_offset=2.000\n");
        assert_eq!(s.manual_offset_ms, 2.0);
        assert_eq!(parse_settings("armed=true\n").manual_offset_ms, 0.0);
    }

    #[test]
    fn rejects_oversized_settings_text() {
        let mut text = String::from("lead_offset=3.0\n");
        while text.len() as u64 <= MAX_SETTINGS_BYTES {
            text.push_str("padding=0000000000\n");
        }
        assert_eq!(parse_settings(&text).manual_offset_ms, 0.0);
    }

    #[test]
    fn load_rejects_oversized_and_malformed_files() {
        let dir = unique_temp_dir("settings");
        let small = dir.join("small.ini");
        fs::write(&small, "lead_offset=6.000\n").unwrap();
        assert_eq!(load_settings_from(&small).manual_offset_ms, 6.0);

        let large = dir.join("large.ini");
        let mut big = String::from("lead_offset=6.000\n");
        while big.len() as u64 <= MAX_SETTINGS_BYTES {
            big.push_str("# padding\n");
        }
        fs::write(&large, big).unwrap();
        assert_eq!(load_settings_from(&large).manual_offset_ms, 0.0);

        let garbage = dir.join("garbage.ini");
        fs::write(&garbage, [0xffu8, 0xfe, 0x00, 0x01]).unwrap();
        assert_eq!(load_settings_from(&garbage).manual_offset_ms, 0.0);

        assert_eq!(
            load_settings_from(&dir.join("missing.ini")).manual_offset_ms,
            0.0
        );
        // A directory is not a settings file.
        assert_eq!(load_settings_from(&dir).manual_offset_ms, 0.0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_format_round_trips() {
        let written = format!("lead_offset={:.3}\n", -4.5);
        assert_eq!(parse_settings(&written).manual_offset_ms, -4.5);
        let clamped = format!(
            "lead_offset={:.3}\n",
            100.0f64.clamp(-OFFSET_LIMIT_MS, OFFSET_LIMIT_MS)
        );
        assert_eq!(parse_settings(&clamped).manual_offset_ms, OFFSET_LIMIT_MS);
    }
}
