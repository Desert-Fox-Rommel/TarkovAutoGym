//! Command-line parsing for the UAC relaunch and diagnostics flags.
//!
//! Only a fixed allowlist of flags is accepted.  Anything else is rejected
//! before elevation, logging, or the UI starts, and the elevated relaunch
//! forwards only flags from that allowlist.  No user-supplied text is ever
//! passed to a shell or to the relaunch command line.

use std::ffi::OsString;

/// Parsed command-line flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CliArgs {
    /// Save QTE-region PNG frames for visual bug reports (opt-in).
    pub save_frames: bool,
    /// Development-only bypass of UAC self-elevation.
    pub no_elevate: bool,
    /// Opt out of local diagnostics (text log and frame capture).
    pub no_logs: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgError {
    NonUnicode,
    Unknown,
}

impl ArgError {
    /// Message shown to the user; it deliberately does not echo the rejected
    /// argument back into a dialog.
    pub fn message(self) -> &'static str {
        match self {
            ArgError::NonUnicode => {
                "Tarkov Gym Auto received an argument that is not valid Unicode and was not started.\n\nSupported arguments: --save-frames, --no-logs, --no-elevate."
            }
            ArgError::Unknown => {
                "Tarkov Gym Auto received an unrecognized argument and was not started. Only the fixed flags below are accepted so nothing unsafe is forwarded through the elevated relaunch.\n\nSupported arguments: --save-frames, --no-logs, --no-elevate."
            }
        }
    }
}

/// Parses arguments after the program name.  Unknown arguments, empty
/// arguments, paths, and anything that is not one of the three exact flags are
/// rejected.
pub fn parse_args<I>(args: I) -> Result<CliArgs, ArgError>
where
    I: IntoIterator<Item = OsString>,
{
    let mut parsed = CliArgs::default();
    for arg in args {
        let text = arg.to_str().ok_or(ArgError::NonUnicode)?;
        match text {
            "--save-frames" => parsed.save_frames = true,
            "--no-elevate" => parsed.no_elevate = true,
            "--no-logs" => parsed.no_logs = true,
            _ => return Err(ArgError::Unknown),
        }
    }
    Ok(parsed)
}

/// Quotes one argument for the Windows command-line parser
/// (`CommandLineToArgvW` rules, as used by `ShellExecuteW` and the CRT).
pub fn quote_windows_arg(arg: &str) -> String {
    let needs_quotes = arg.is_empty()
        || arg
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '"' | '\n' | '\r'));
    if !needs_quotes {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(c);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// The parameter string forwarded to the elevated copy.  Only diagnostic
/// flags from the allowlist are included, each quoted with
/// [`quote_windows_arg`].  `--no-elevate` is intentionally not forwarded: the
/// relaunched copy is already elevated.
pub fn relaunch_args(args: &CliArgs) -> String {
    let mut parts: Vec<String> = Vec::new();
    if args.save_frames {
        parts.push(quote_windows_arg("--save-frames"));
    }
    if args.no_logs {
        parts.push(quote_windows_arg("--no-logs"));
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStringExt;

    fn parse(args: &[&str]) -> Result<CliArgs, ArgError> {
        parse_args(args.iter().map(OsString::from))
    }

    #[test]
    fn accepts_only_known_flags() {
        assert_eq!(parse(&[]), Ok(CliArgs::default()));
        assert_eq!(
            parse(&["--save-frames"]),
            Ok(CliArgs {
                save_frames: true,
                no_elevate: false,
                no_logs: false
            })
        );
        assert_eq!(
            parse(&["--no-logs"]),
            Ok(CliArgs {
                save_frames: false,
                no_elevate: false,
                no_logs: true
            })
        );
        assert_eq!(
            parse(&["--no-elevate"]),
            Ok(CliArgs {
                save_frames: false,
                no_elevate: true,
                no_logs: false
            })
        );
        assert_eq!(
            parse(&["--save-frames", "--no-logs", "--no-elevate"]),
            Ok(CliArgs {
                save_frames: true,
                no_elevate: true,
                no_logs: true
            })
        );
        // Duplicates are harmless.
        assert_eq!(
            parse(&["--save-frames", "--save-frames"]),
            Ok(CliArgs {
                save_frames: true,
                no_elevate: false,
                no_logs: false
            })
        );
    }

    #[test]
    fn rejects_unknown_and_unsafe_arguments() {
        for bad in [
            "--foo",
            "--",
            "-h",
            "--help",
            "--save-frames=1",
            "--save-frames;calc.exe",
            "& calc",
            "\"C:\\Windows\\System32\\cmd.exe\" /c calc",
            "C:\\temp\\evil.cfg",
            "--save-frames --evil",
            "",
            " ",
            "--no-logs\n--evil",
        ] {
            assert_eq!(parse(&[bad]), Err(ArgError::Unknown), "arg {:?}", bad);
        }
        assert_eq!(parse(&["--save-frames", "--evil"]), Err(ArgError::Unknown));
    }

    #[test]
    fn rejects_non_unicode_arguments() {
        let bad = OsString::from_wide(&[0xD800]);
        assert_eq!(parse_args([bad]), Err(ArgError::NonUnicode));
    }

    #[test]
    fn relaunch_forwards_only_allowlisted_diagnostic_flags() {
        assert_eq!(relaunch_args(&CliArgs::default()), "");
        assert_eq!(
            relaunch_args(&CliArgs {
                save_frames: true,
                no_elevate: true,
                no_logs: false
            }),
            "--save-frames"
        );
        assert_eq!(
            relaunch_args(&CliArgs {
                save_frames: false,
                no_elevate: false,
                no_logs: true
            }),
            "--no-logs"
        );
        assert_eq!(
            relaunch_args(&CliArgs {
                save_frames: true,
                no_elevate: true,
                no_logs: true
            }),
            "--save-frames --no-logs"
        );
    }

    #[test]
    fn windows_argument_quoting() {
        assert_eq!(quote_windows_arg("plain"), "plain");
        assert_eq!(quote_windows_arg("--save-frames"), "--save-frames");
        assert_eq!(quote_windows_arg(""), "\"\"");
        assert_eq!(quote_windows_arg("a b"), "\"a b\"");
        assert_eq!(quote_windows_arg("a\tb"), "\"a\tb\"");
        assert_eq!(quote_windows_arg("a\"b"), "\"a\\\"b\"");
        assert_eq!(quote_windows_arg("a b\\"), "\"a b\\\\\"");
        assert_eq!(quote_windows_arg("a\\\\\"b"), "\"a\\\\\\\\\\\"b\"");
        assert_eq!(
            quote_windows_arg("C:\\Program Files\\App"),
            "\"C:\\Program Files\\App\""
        );
    }
}
