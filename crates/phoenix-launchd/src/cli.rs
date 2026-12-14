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
    if args.first().map(String::as_str) == Some("restart-helper") {
        let system = System::new();
        return helper_entry(
            &args[1..],
            nix::unistd::getuid().as_raw(),
            &system.deps(),
            out,
            err,
        );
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
        "restart-helper" => helper_entry(rest, current_uid, deps, out, err),
        _ => usage(err),
    }
}

/// The helper job's entry. It needs no production target: everything it acts
/// on comes from its immutable manifest.
fn helper_entry(
    args: &[String],
    current_uid: u32,
    deps: &Deps<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let (Some(manifest), Some(label), Some(uid)) = (
        flag_value(args, "--manifest"),
        flag_value(args, "--helper-label"),
        flag_value(args, "--uid").and_then(|uid| uid.parse::<u32>().ok()),
    ) else {
        let _ = writeln!(err, "{USAGE}");
        return 2;
    };
    if args.len() != 6 {
        let _ = writeln!(err, "{USAGE}");
        return 2;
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

fn flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let position = args.iter().position(|argument| argument == flag)?;
    args.get(position + 1).map(String::as_str)
}

#[cfg(test)]
#[allow(clippy::pedantic)]
mod tests {
    use std::path::Path;

    use serde_json::Value;

    use super::*;
    use crate::testing::World;

    fn resolver(_: Option<&Path>, home: &Path) -> Result<PathBuf, String> {
        Ok(home.join(".config/phoenix-ide/config.toml"))
    }

    fn invoke(world: &World, args: &[&str]) -> (i32, String, String) {
        let args: Vec<String> = args.iter().map(|argument| (*argument).to_owned()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_with(
            &world.target,
            &world.deps(),
            world.target.uid,
            resolver,
            &args,
            &mut out,
            &mut err,
        );
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn json(world: &World, args: &[&str]) -> (i32, Value) {
        let (code, out, _) = invoke(world, args);
        assert_eq!(out.lines().count(), 1, "exactly one JSON object: {out:?}");
        (code, serde_json::from_str(&out).unwrap())
    }

    fn keys(value: &Value) -> Vec<&str> {
        let mut keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        keys
    }

    #[test]
    fn inspect_document_shape() {
        let world = World::installed();
        let (code, value) = json(&world, &["inspect", "--json"]);
        assert_eq!(code, 0);
        assert_eq!(
            keys(&value),
            [
                "binary_path",
                "config_toml",
                "keep_alive",
                "label",
                "loaded",
                "ok",
                "origin",
                "pid",
                "plist_path",
                "problems",
                "runtime",
                "schema_version",
                "socket_activated",
                "state"
            ]
        );
        assert_eq!(value["schema_version"], 1);
        assert_eq!(keys(&value["runtime"]), ["git_sha", "version"]);
        assert_eq!(keys(&value["config_toml"]), ["exists", "path"]);
    }

    #[test]
    fn inspect_failure_keeps_the_document_and_sets_the_exit_status() {
        let world = World::installed();
        *world.job.borrow_mut() = None;
        let (code, value) = json(&world, &["inspect", "--json"]);
        assert_eq!(code, 1);
        assert_eq!(value["ok"], false);
        assert_eq!(value["problems"][0]["code"], "not_loaded");
    }

    #[test]
    fn restart_success_document_shape() {
        let world = World::installed();
        let (code, value) = json(&world, &["restart", "--json"]);
        assert_eq!(code, 0);
        assert_eq!(
            keys(&value),
            [
                "error",
                "expected",
                "helper_label",
                "ok",
                "previous_pid",
                "schema_version",
                "state",
                "status_path",
                "transaction_id"
            ]
        );
        assert_eq!(
            (value["ok"].clone(), value["state"].clone()),
            (true.into(), "prepared".into())
        );
        assert_eq!(value["previous_pid"], 100);
        assert!(value["error"].is_null());
        assert!(Path::new(value["status_path"].as_str().unwrap()).is_file());
    }

    #[test]
    fn restart_rejection_is_structured_json_with_a_stable_code() {
        let world = World::installed();
        std::fs::create_dir_all(world.target.deploy_dir()).unwrap();
        std::fs::write(world.deploy_active(), "deploy-1\n").unwrap();
        let (code, value) = json(&world, &["restart", "--json"]);
        assert_eq!(code, 1);
        assert_eq!(value["ok"], false);
        assert_eq!(value["state"], "rejected_concurrent");
        assert_eq!(value["error"]["code"], "concurrent_operation");
        assert!(value["transaction_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()));
        assert!(value["helper_label"].is_null());

        let world = World::installed();
        *world.report.borrow_mut() = Err("refused".to_owned());
        let (_, value) = json(&world, &["restart", "--json"]);
        assert_eq!(value["state"], "precondition_failed");
        assert_eq!(value["error"]["code"], "no_exact_identity");
    }

    #[test]
    fn status_polls_a_transaction_until_terminal() {
        let world = World::installed();
        let (_, started) = json(&world, &["restart", "--json"]);
        let id = started["transaction_id"].as_str().unwrap();
        let (code, value) = json(&world, &["status", "--json", "--transaction", id]);
        assert_eq!(code, 0);
        assert_eq!(value["transaction"]["state"], "prepared");
        assert_eq!(value["terminal"], false);
        assert_eq!(
            keys(&value),
            [
                "active_deploy_claim",
                "active_restart_claim",
                "deploy",
                "error",
                "ok",
                "schema_version",
                "terminal",
                "transaction",
                "unresolved"
            ]
        );
        let (code, value) = json(&world, &["status", "--transaction", "nope", "--json"]);
        assert_eq!(
            (code, value["error"]["code"].clone()),
            (1, "transaction_not_found".into())
        );
    }

    #[test]
    fn the_helper_entry_runs_a_prepared_restart_to_commit() {
        let world = World::installed();
        world.replace_on_signal(200);
        let (_, started) = json(&world, &["restart", "--json"]);
        let id = started["transaction_id"].as_str().unwrap();
        let manifest =
            Path::new(started["status_path"].as_str().unwrap()).with_file_name("manifest.json");
        let label = started["helper_label"].as_str().unwrap();
        let uid = world.target.uid.to_string();
        let (code, out, _) = invoke(
            &world,
            &[
                "restart-helper",
                "--manifest",
                manifest.to_str().unwrap(),
                "--helper-label",
                label,
                "--uid",
                &uid,
            ],
        );
        assert_eq!((code, out.trim()), (0, "committed"));
        let (_, value) = json(&world, &["status", "--json", "--transaction", id]);
        assert_eq!(value["transaction"]["state"], "committed");
        assert_eq!(value["terminal"], true);
        assert_eq!(value["transaction"]["running_pid"], 200);
        assert!(value["active_restart_claim"].is_null());
    }

    #[test]
    fn malformed_invocations_print_usage_to_stderr_only() {
        let world = World::installed();
        for args in [
            &[][..],
            &["inspect"],
            &["inspect", "--json", "extra"],
            &["restart"],
            &["status"],
            &["status", "--json", "--transaction"],
            &["restart-helper", "--manifest", "x"],
            &["unknown", "--json"],
        ] {
            let (code, out, err) = invoke(&world, args);
            assert_eq!((code, out.as_str()), (2, ""), "{args:?}");
            assert!(err.starts_with("usage:"), "{args:?}");
        }
    }

    #[test]
    fn the_protocol_probe_needs_no_installation() {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(
            &["--protocol-version".to_owned()],
            resolver,
            &mut out,
            &mut err,
        );
        assert_eq!(code, 0);
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["handoff_protocol_version"], HANDOFF_PROTOCOL_VERSION);
    }
}
