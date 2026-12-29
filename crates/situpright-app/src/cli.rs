//! Lightweight CLI argument parser (zero external CLI crate dependencies).

/// Parsed command-line options for the `situpright` binary.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CliArgs {
    /// Start hidden in the system tray without opening the UI subprocess.
    pub minimized: bool,
    /// Trigger the baseline calibration flow immediately on startup.
    pub calibrate: bool,
    /// Run the ephemeral settings & calibration UI subprocess instead of the daemon.
    pub ui: bool,
    /// Print environment diagnostics (camera, tray, overlay, audio, config) and exit.
    pub check_env: bool,
    /// Print usage text and exit 0.
    pub help: bool,
}

impl CliArgs {
    /// Parse CLI arguments (excluding `argv[0]`).
    pub fn parse<I, S>(args: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut parsed = Self::default();
        for arg in args {
            match arg.as_ref() {
                "--minimized" => parsed.minimized = true,
                "--calibrate" => parsed.calibrate = true,
                "--ui" => parsed.ui = true,
                "--check-env" => parsed.check_env = true,
                "-h" | "--help" => parsed.help = true,
                other => return Err(format!("unknown flag: {other}")),
            }
        }
        Ok(parsed)
    }

    /// Returns `true` when this invocation should skip acquiring the single-instance lock.
    pub fn skips_single_instance_lock(&self) -> bool {
        self.ui || self.check_env || self.help
    }

    /// Usage summary printed on `--help` or parse error.
    pub fn usage() -> &'static str {
        "Usage: situpright [OPTIONS]\n\
         \n\
         Options:\n\
         \x20 --minimized    Start hidden in the system tray\n\
         \x20 --calibrate    Start baseline calibration flow on startup\n\
         \x20 --ui           Run the ephemeral settings & calibration UI subprocess\n\
         \x20 --check-env    Print camera, tray, overlay, audio, and config diagnostics\n\
         \x20 -h, --help     Show this help message"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_supported_flags() {
        let args = CliArgs::parse(["--minimized", "--calibrate", "--ui", "--check-env"]).unwrap();
        assert!(args.minimized);
        assert!(args.calibrate);
        assert!(args.ui);
        assert!(args.check_env);
        assert!(args.skips_single_instance_lock());
    }

    #[test]
    fn daemon_mode_uses_single_instance_lock() {
        let args = CliArgs::parse(["--minimized"]).unwrap();
        assert!(!args.skips_single_instance_lock());
    }

    #[test]
    fn rejects_unknown_flag() {
        assert!(CliArgs::parse(["--bogus"]).is_err());
    }
}
