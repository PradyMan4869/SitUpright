//! Entrypoint for the `situpright` binary.

mod check_env;
mod cli;
mod daemon;

use std::process::ExitCode;

use cli::CliArgs;
use situpright_platform::ipc::default_endpoint;

fn main() -> ExitCode {
    let args = match CliArgs::parse(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(err) => {
            eprintln!("error: {err}\n\n{}", CliArgs::usage());
            return ExitCode::from(2);
        }
    };

    if args.help {
        println!("{}", CliArgs::usage());
        return ExitCode::SUCCESS;
    }

    if args.check_env {
        let report = check_env::run_check_env();
        for line in &report.lines {
            println!("{line}");
        }
        return if report.is_runnable() {
            ExitCode::SUCCESS
        } else {
            eprintln!(
                "missing required dependencies: {}",
                report.missing_required.join(", ")
            );
            ExitCode::from(1)
        };
    }

    if args.ui {
        let endpoint = default_endpoint();
        return match situpright_ui::run_ui(&endpoint) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("UI error: {err}");
                ExitCode::from(1)
            }
        };
    }

    match daemon::run_daemon(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("SitUpright daemon error: {err}");
            ExitCode::from(1)
        }
    }
}
