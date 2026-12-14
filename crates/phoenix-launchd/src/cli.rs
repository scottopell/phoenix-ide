//! The `launchd` command line. Every command prints exactly one JSON object
//! on stdout; diagnostics go to stderr. The JSON is authoritative: the exit
//! status is 0 when `ok` is true.

use std::io::Write;
use std::path::PathBuf;

use serde::Serialize;

use crate::deps::{Deps, System};
use crate::error::Error;
use crate::ids::RuntimeIdentity;
use crate::inspect::{inspect, ConfigPathResolver};
use crate::prepare::prepare;
use crate::query::query;
use crate::restart::run_helper;
use crate::status::RestartState;
use crate::target::Target;
use crate::{HANDOFF_PROTOCOL_VERSION, OUTPUT_SCHEMA_VERSION};

const USAGE: &str = "usage: phoenix_ide launchd <inspect --json | restart --json | status --json [--transaction ID] | --protocol-version>";

#[derive(Debug, Serialize)]
struct RestartOutput {
    schema_version: u32,
    ok: bool,
    state: RestartState,
    transaction_id: String,
    status_path: String,
    helper_label: Option<String>,
    previous_pid: Option<u32>,
    expected: Option<RuntimeIdentity>,
    error: Option<Error>,
}

#[derive(Debug, Serialize)]
struct ProtocolOutput {
    schema_version: u32,
    handoff_protocol_version: u32,
}

fn print_json(out: &mut dyn Write, value: &impl Serialize) {
    if let Ok(text) = serde_json::to_string(value) {
        let _ = writeln!(out, "{text}");
    }
}

fn exit_code(ok: bool) -> i32 {
    i32::from(!ok)
}

/// Run `phoenix_ide launchd <args>` against the production job with the real
/// host. `args` excludes the program name and the `launchd` word.
pub fn run(
    args: &[String],
    resolve_config: ConfigPathResolver,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    if args == ["--protocol-version"] {
        print_json(
            out,
            &ProtocolOutput {
                schema_version: OUTPUT_SCHEMA_VERSION,
                handoff_protocol_version: HANDOFF_PROTOCOL_VERSION,
            },
        );
        return 0;
    }
    let target = match Target::production() {
        Ok(target) => target,
        Err(error) => {
            let _ = writeln!(err, "launchd: {error}");
            return 1;
        }
    };
    let system = System::new();
    run_with(
        &target,
        &system.deps(),
        nix::unistd::getuid().as_raw(),
        resolve_config,
        args,
        out,
        err,
    )
}

/// Parse and execute against an explicit target and host.
pub fn run_with(
    target: &Target,
    deps: &Deps<'_>,
    current_uid: u32,
    resolve_config: ConfigPathResolver,
    args: &[String],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let usage = |err: &mut dyn Write| {
        let _ = writeln!(err, "{USAGE}");
        2
    };
    let Some((command, rest)) = args.split_first() else {
        return usage(err);
    };
    match command.as_str() {
        "inspect" if rest == ["--json"] => {
            let report = inspect(target, deps, resolve_config);
            print_json(out, &report);
            exit_code(report.ok)
        }
        "restart" if rest == ["--json"] => match prepare(target, deps) {
            Ok(prepared) => {
                print_json(
                    out,
                    &RestartOutput {
                        schema_version: OUTPUT_SCHEMA_VERSION,
                        ok: true,
                        state: RestartState::Prepared,
                        transaction_id: prepared.transaction_id.to_string(),
                        status_path: prepared.status_path.to_string_lossy().into_owned(),
                        helper_label: Some(prepared.helper_label),
                        previous_pid: Some(prepared.previous_pid),
                        expected: Some(prepared.expected),
                        error: None,
                    },
                );
                0
            }
            Err(failure) => {
                print_json(
                    out,
                    &RestartOutput {
                        schema_version: OUTPUT_SCHEMA_VERSION,
                        ok: false,
                        state: failure.state,
                        transaction_id: failure.transaction_id.to_string(),
                        status_path: failure.status_path.to_string_lossy().into_owned(),
                        helper_label: None,
                        previous_pid: None,
                        expected: None,
                        error: Some(failure.error),
                    },
                );
                1
            }
        },
        "status" => {
            let mut transaction = None;
            let mut json = false;
            let mut rest = rest.iter();
            while let Some(argument) = rest.next() {
                match argument.as_str() {
                    "--json" => json = true,
                    "--transaction" => match rest.next() {
                        Some(value) if transaction.is_none() => transaction = Some(value.as_str()),
                        _ => return usage(err),
                    },
                    _ => return usage(err),
                }
            }
            if !json {
                return usage(err);
            }
            let report = query(target, transaction);
            print_json(out, &report);
            exit_code(report.ok)
        }
        "restart-helper" => {
            let (Some(manifest), Some(label), Some(uid)) = (
                flag_value(rest, "--manifest"),
                flag_value(rest, "--helper-label"),
                flag_value(rest, "--uid").and_then(|uid| uid.parse::<u32>().ok()),
            ) else {
                return usage(err);
            };
            if rest.len() != 6 {
                return usage(err);
            }
            run_helper(
                &PathBuf::from(manifest),
                label,
                uid,
                current_uid,
                deps,
                out,
                err,
            )
        }
        _ => usage(err),
    }
}

fn flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let position = args.iter().position(|argument| argument == flag)?;
    args.get(position + 1).map(String::as_str)
}
