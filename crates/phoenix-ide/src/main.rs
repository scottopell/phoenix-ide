#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Invocation {
    Server,
    MigrateOnly,
    ServerCommand,
}

fn parse_invocation(args: impl IntoIterator<Item = String>) -> Result<Invocation, String> {
    let args: Vec<String> = args.into_iter().collect();
    match args.as_slice() {
        [] => Ok(Invocation::Server),
        [arg] if arg == "--migrate-only" => Ok(Invocation::MigrateOnly),
        [arg] if arg == "--build-identity" => Ok(Invocation::ServerCommand),
        [flag, _path] if flag == "--validate-user-config" => Ok(Invocation::ServerCommand),
        [subcommand, separator, _] if subcommand == "--sandbox-exec" && separator == "--" => {
            Ok(Invocation::ServerCommand)
        }
        _ => Err("usage: phoenix_ide [--migrate-only]".to_string()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServerFailureDisposition {
    RecordDiagnostic,
    ExitFatalLocalAuthority,
}

fn server_failure_disposition(
    error: &(dyn std::error::Error + 'static),
) -> ServerFailureDisposition {
    if error
        .downcast_ref::<phoenix_ide::FatalLocalAuthorityExit>()
        .is_some()
    {
        ServerFailureDisposition::ExitFatalLocalAuthority
    } else {
        ServerFailureDisposition::RecordDiagnostic
    }
}

/// A fatal stop leaves its record before it exits with the fixed status, which
/// nothing in leaving it may prevent: unwinding from here would wait for the runtime.
fn exit_after_fatal_record<T>(finish: impl FnOnce(), exit: impl FnOnce(i32) -> T) -> T {
    if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(finish)) {
        // Dropping a payload can panic too.
        std::mem::forget(panic);
    }
    exit(phoenix_ide::FATAL_LOCAL_AUTHORITY_EXIT)
}

/// The arguments after `launchd` when this invocation is the `LaunchAgent`
/// restart command. It is recognized before any other startup work.
fn launchd_arguments(args: impl IntoIterator<Item = std::ffi::OsString>) -> Option<Vec<String>> {
    let mut args = args.into_iter().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("launchd")) {
        return None;
    }
    Some(
        args.map(|argument| argument.to_string_lossy().into_owned())
            .collect(),
    )
}

fn run_launchd_command(args: &[String]) -> ! {
    use std::io::Write as _;
    let (stdout, stderr) = (std::io::stdout(), std::io::stderr());
    let (mut out, mut err) = (stdout.lock(), stderr.lock());
    let code = phoenix_launchd::cli::run(
        args,
        phoenix_core::runtime_env::user_config_path_from,
        &mut out,
        &mut err,
    );
    let _ = out.flush();
    let _ = err.flush();
    std::process::exit(code)
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod speech_worker;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--dictation-notices")) {
        print!("{}", include_str!("speech-notices.txt"));
        return Ok(());
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--dictation-worker-v1"))
    {
        std::process::exit(speech_worker::run());
    }
    // The restart command never starts the server, reads configuration, or
    // installs shims, so it runs before everything else.
    if let Some(args) = launchd_arguments(std::env::args_os()) {
        run_launchd_command(&args);
    }
    // This private exec protocol must run before browser shims, diagnostics,
    // configuration, or the application runtime are initialized.
    let mut args_os = std::env::args_os();
    let _executable = args_os.next();
    if args_os.next().as_deref() == Some(std::ffi::OsStr::new("--phoenix-tmux-close-gate-v1")) {
        let mut helper_args = vec![std::ffi::OsString::from("--phoenix-tmux-close-gate-v1")];
        helper_args.extend(args_os);
        if let Some(result) = phoenix_tools::tmux::close_gate::dispatch_if_helper(&helper_args) {
            match result {
                Ok(()) => std::process::exit(0),
                Err(error) => {
                    eprintln!("tmux close gate rejected: {error}");
                    std::process::exit(125);
                }
            }
        }
    }

    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--bash-launch-v1")) {
        #[cfg(unix)]
        phoenix_tools::bash::launch_protocol::early_exec_from_stdin();
        #[cfg(not(unix))]
        std::process::exit(126);
    }
    phoenix_browser::process_group::enter_chrome_exec()?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    phoenix_browser::process_group::ChromeExecShim::install()?;
    let invocation = parse_invocation(std::env::args().skip(1))?;
    let records_fatal_diagnostics =
        matches!(invocation, Invocation::Server | Invocation::ServerCommand);
    if records_fatal_diagnostics {
        phoenix_ide::install_fatal_diagnostic_hook();
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            if records_fatal_diagnostics {
                phoenix_ide::record_fatal_diagnostic(&error);
            }
            return Err(error.into());
        }
    };
    match invocation {
        Invocation::Server | Invocation::ServerCommand => {
            let result = runtime.block_on(phoenix_ide::run_server());
            if let Err(error) = &result {
                match server_failure_disposition(error.as_ref()) {
                    ServerFailureDisposition::ExitFatalLocalAuthority => {
                        phoenix_ide::mark_run_failed();
                        exit_after_fatal_record(phoenix_ide::finish_fatal_record, |code| {
                            std::process::exit(code)
                        });
                    }
                    ServerFailureDisposition::RecordDiagnostic => {
                        phoenix_ide::record_fatal_diagnostic(error);
                    }
                }
            }
            result
        }
        Invocation::MigrateOnly => runtime.block_on(phoenix_ide::migrate_database()),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        parse_invocation, server_failure_disposition, Invocation, ServerFailureDisposition,
    };

    #[test]
    fn a_fatal_exit_finishes_its_record_first_and_keeps_its_status() {
        let finished = std::cell::Cell::new(false);
        let exit =
            super::exit_after_fatal_record(|| finished.set(true), |code| (finished.get(), code));
        assert_eq!(exit, (true, 70));
    }

    #[test]
    fn a_panic_while_finishing_the_record_cannot_prevent_the_fatal_exit() {
        struct PanicsWhenDropped;
        impl Drop for PanicsWhenDropped {
            fn drop(&mut self) {
                panic!("payload drop");
            }
        }
        let exit = super::exit_after_fatal_record(
            || std::panic::panic_any(PanicsWhenDropped),
            |code| code,
        );
        assert_eq!(exit, 70);
    }

    #[test]
    fn recognizes_only_the_launchd_subcommand() {
        let args = |values: &[&str]| {
            values
                .iter()
                .map(std::ffi::OsString::from)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            super::launchd_arguments(args(&["phoenix_ide", "launchd", "inspect", "--json"])),
            Some(vec!["inspect".to_string(), "--json".to_string()])
        );
        assert_eq!(
            super::launchd_arguments(args(&["phoenix_ide", "launchd"])),
            Some(vec![])
        );
        assert_eq!(super::launchd_arguments(args(&["phoenix_ide"])), None);
        assert_eq!(
            super::launchd_arguments(args(&["phoenix_ide", "--migrate-only"])),
            None
        );
        assert_eq!(
            super::launchd_arguments(args(&["phoenix_ide", "x", "launchd"])),
            None
        );
    }

    #[test]
    fn parses_supported_invocations() {
        assert_eq!(parse_invocation([]).unwrap(), Invocation::Server);
        assert_eq!(
            parse_invocation(["--migrate-only".to_string()]).unwrap(),
            Invocation::MigrateOnly
        );
        for args in [
            vec!["--build-identity".to_string()],
            vec![
                "--validate-user-config".to_string(),
                "/tmp/config.toml".to_string(),
            ],
            vec![
                "--sandbox-exec".to_string(),
                "--".to_string(),
                "git status".to_string(),
            ],
        ] {
            assert_eq!(parse_invocation(args).unwrap(), Invocation::ServerCommand);
        }
    }

    #[test]
    fn fatal_local_authority_exit_bypasses_synchronous_diagnostic() {
        assert_eq!(
            server_failure_disposition(&phoenix_ide::FatalLocalAuthorityExit),
            ServerFailureDisposition::ExitFatalLocalAuthority
        );
        assert_eq!(
            server_failure_disposition(&std::io::Error::other("ordinary failure")),
            ServerFailureDisposition::RecordDiagnostic
        );
    }

    #[test]
    fn rejects_unknown_and_extra_arguments() {
        for args in [
            vec!["--unknown".to_string()],
            vec!["suggest".to_string(), "show status".to_string()],
            vec!["--migrate-only".to_string(), "extra".to_string()],
        ] {
            assert_eq!(
                parse_invocation(args).unwrap_err(),
                "usage: phoenix_ide [--migrate-only]"
            );
        }
    }
}
