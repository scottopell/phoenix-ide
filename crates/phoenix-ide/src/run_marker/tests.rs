use super::*;

fn marker(started_at: &str, boot: Option<&str>) -> Marker {
    Marker {
        pid: 7,
        version: "1.2.3".into(),
        git_sha: "abc".into(),
        boot: boot.map(str::to_owned),
        started_at: started_at.parse().unwrap(),
    }
}

/// A child that another test just forked shares the marker's lock until it executes.
fn reopen(data_dir: &Path) -> std::io::Result<File> {
    let deadline = phoenix_time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match open(data_dir) {
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    && phoenix_time::Instant::now() < deadline =>
            {
                std::thread::yield_now();
            }
            opened => return opened,
        }
    }
}

fn start(
    data_dir: &Path,
    fatal_log: Option<&Path>,
    marker: &Marker,
) -> std::io::Result<(File, Option<UnfinishedPreviousRun>)> {
    let mut file = reopen(data_dir)?;
    let previous = take_previous(&mut file, data_dir, fatal_log, marker)?;
    write(&mut file, marker)?;
    Ok((file, previous))
}

fn at(time: &str) -> SystemTime {
    time.parse::<DateTime<Utc>>().unwrap().into()
}

fn file_at(path: &Path, time: &str) {
    std::fs::write(path, "x").unwrap();
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(at(time))
        .unwrap();
}

#[test]
fn a_first_start_and_a_start_after_a_clean_end_report_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("new");
    let now = marker("2026-01-01T00:00:00Z", Some("boot"));
    let (file, previous) = start(&data, None, &now).unwrap();
    assert_eq!(previous, None);
    file.set_len(0).unwrap();
    drop(file);
    assert_eq!(start(&data, None, &now).unwrap().1, None);
}

#[test]
fn an_unfinished_run_is_reported_once_with_what_is_known() {
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join(crate::pool_flight_record::DIRECTORY);
    std::fs::create_dir(&records).unwrap();
    let fatal = dir.path().join("fatal.log");
    let first = marker("2026-01-01T00:00:00Z", Some("boot"));
    let (file, _) = start(dir.path(), None, &first).unwrap();
    file.set_modified(at("2026-01-01T05:00:00Z")).unwrap();
    drop(file);
    file_at(&fatal, "2026-01-01T05:00:30Z");
    file_at(&records.join("before.json"), "2025-12-31T23:59:59Z");
    file_at(&records.join("during.json"), "2026-01-01T04:00:00Z");
    file_at(&records.join("after.json"), "2026-01-01T06:00:00Z");

    let second = marker("2026-01-01T06:00:00Z", Some("boot"));
    let (file, previous) = start(dir.path(), Some(&fatal), &second).unwrap();
    let previous = previous.unwrap();
    let run = previous.run.unwrap();
    assert_eq!((run.pid, run.version.as_str()), (7, "1.2.3"));
    assert_eq!(run.started_at, first.started_at);
    assert_eq!(
        previous.last_sign_of_life,
        Some("2026-01-01T05:00:00Z".parse().unwrap())
    );
    assert_eq!(previous.host_restart, HostRestart::NotRestarted);
    assert_eq!(
        previous.evidence_paths,
        [fatal, records.join("during.json")].map(|path| path.display().to_string())
    );
    file.set_len(0).unwrap();
    drop(file);
    assert_eq!(start(dir.path(), None, &second).unwrap().1, None);
}

#[test]
fn a_restart_of_the_host_is_told_apart_from_an_unknown_one() {
    for (before, now, expected) in [
        (Some("a"), Some("a"), HostRestart::NotRestarted),
        (Some("a"), Some("b"), HostRestart::Restarted),
        (None, Some("b"), HostRestart::Unknown),
        (Some("a"), None, HostRestart::Unknown),
    ] {
        let dir = tempfile::tempdir().unwrap();
        drop(start(dir.path(), None, &marker("2026-01-01T00:00:00Z", before)).unwrap());
        let (_, previous) = start(dir.path(), None, &marker("2026-01-02T00:00:00Z", now)).unwrap();
        assert_eq!(previous.unwrap().host_restart, expected);
    }
}

#[test]
fn a_marker_that_is_not_understood_is_still_an_unclean_end() {
    let oversized = format!(
        "R{:9000}{}",
        "",
        serde_json::to_string(&marker("2026-01-01T00:00:00Z", Some("boot"))).unwrap()
    );
    for text in [&b"R{"[..], b"not json", &[0xff; 9000], oversized.as_bytes()] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(NAME), text).unwrap();
        let now = marker("2026-01-02T00:00:00Z", Some("boot"));
        let (file, previous) = start(dir.path(), None, &now).unwrap();
        let previous = previous.unwrap();
        assert_eq!(
            (previous.run, previous.host_restart),
            (None, HostRestart::Unknown)
        );
        drop(file);
        let written = std::fs::read(dir.path().join(NAME)).unwrap();
        assert_eq!(
            serde_json::from_slice::<Marker>(&written[1..]).unwrap(),
            now
        );
    }
}

#[test]
fn a_server_that_still_runs_is_not_an_unclean_end_and_keeps_its_marker() {
    let dir = tempfile::tempdir().unwrap();
    let first = marker("2026-01-01T00:00:00Z", Some("boot"));
    let (_running, _) = start(dir.path(), None, &first).unwrap();
    assert_eq!(
        open(dir.path()).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let written = std::fs::read(dir.path().join(NAME)).unwrap();
    assert_eq!(
        serde_json::from_slice::<Marker>(&written[1..]).unwrap(),
        first
    );
}

#[test]
fn a_link_or_a_directory_or_a_pipe_in_its_place_is_refused_without_waiting() {
    let now = marker("2026-01-02T00:00:00Z", Some("boot"));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(NAME);
    let target = dir.path().join("target");
    std::fs::write(&target, "kept").unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert!(start(dir.path(), None, &now).is_err());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "kept");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(start(dir.path(), None, &now).is_err());
    std::fs::remove_dir(&path).unwrap();
    nix::unistd::mkfifo(&path, nix::sys::stat::Mode::S_IRWXU).unwrap();
    assert!(start(dir.path(), None, &now).is_err());
}

#[test]
fn the_marker_is_private_and_evidence_is_bounded() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join(crate::pool_flight_record::DIRECTORY);
    std::fs::create_dir(&records).unwrap();
    for i in 0..2 * MAX_EVIDENCE {
        file_at(&records.join(format!("{i:02}")), "2026-01-01T04:00:00Z");
    }
    drop(start(dir.path(), None, &marker("2026-01-01T00:00:00Z", None)).unwrap());
    let mode = std::fs::metadata(dir.path().join(NAME))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    let (_, previous) = start(dir.path(), None, &marker("2026-01-02T00:00:00Z", None)).unwrap();
    assert_eq!(previous.unwrap().evidence_paths.len(), MAX_EVIDENCE);
}

/// The process that `only_a_finished_shutdown_...` starts. Does nothing otherwise.
#[test]
fn ending_child() {
    let (Ok(end), Some(data)) = (
        std::env::var("PHOENIX_TEST_ENDING_CHILD"),
        std::env::var_os("PHOENIX_TEST_ENDING_CHILD_DATA"),
    ) else {
        return;
    };
    if end.starts_with("unwritten") {
        limit_file_size(0);
    }
    begin(Path::new(&data), None, phoenix_time::utc_now());
    match end.as_str() {
        "fatal" => std::process::exit(70),
        "panic" => panic!("the server's own thread"),
        "touched" => {
            let guard = lock();
            let old = at("2026-01-01T00:00:00Z");
            guard.as_ref().unwrap().set_modified(old).unwrap();
            drop(guard);
            touch();
        }
        "asked" => {
            stop_requested();
            std::process::exit(70);
        }
        "failed then asked" => {
            failed();
            stop_requested();
            std::process::exit(70);
        }
        "asked then failed" => {
            stop_requested();
            failed();
            stop_requested();
            std::process::exit(70);
        }
        "asked then panicked" => {
            crate::logging::install_fatal_diagnostic_hook();
            stop_requested();
            let _ = std::thread::spawn(|| panic!("while stopping")).join();
            stop_requested();
            std::process::exit(70);
        }
        "asked then aborted" => {
            stop_signals_are_awaited();
            stop_requested();
            std::process::abort();
        }
        "forked" => {
            // SAFETY: the child makes only async-signal-safe calls before it ends.
            let child = unsafe { libc::fork() };
            if child == 0 {
                failed();
                stop_requested();
                unsafe { libc::abort() };
            }
            let mut status = 0;
            // SAFETY: waits for the child forked above.
            assert_eq!(unsafe { libc::waitpid(child, &raw mut status, 0) }, child);
            assert!(libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGABRT);
            std::process::exit(70);
        }
        "forked early" => {
            // SAFETY: the child makes only async-signal-safe calls before it ends.
            let child = unsafe { libc::fork() };
            if child == 0 {
                unsafe { libc::raise(libc::SIGTERM) };
                unsafe { libc::_exit(3) };
            }
            let mut status = 0;
            // SAFETY: waits for the child forked above.
            assert_eq!(unsafe { libc::waitpid(child, &raw mut status, 0) }, child);
            assert!(libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGTERM);
            std::process::exit(70);
        }
        "signalled" => {
            stop_signals_are_awaited();
            nix::sys::signal::raise(nix::sys::signal::Signal::SIGTERM).unwrap();
            std::process::exit(70);
        }
        "asked again" => {
            finish();
            stop_requested();
        }
        "finished" => finish(),
        "unwritten and reported" => {
            println!(
                "PREVIOUS {:?}",
                previous().and_then(|it| it.run).map(|run| run.pid)
            );
        }
        "unwritten" => stop_after_a_failed_write(Path::new(&data)),
        "finished and touched" => {
            finish();
            touch();
        }
        other => unreachable!("{other}"),
    }
}

#[test]
fn only_a_finished_shutdown_empties_the_marker() {
    for (end, clean) in [
        ("fatal", false),
        ("panic", false),
        ("touched", false),
        ("asked", false),
        ("forked", false),
        ("forked early", false),
        ("signalled", false),
        ("failed then asked", false),
        ("asked then failed", false),
        ("asked then panicked", false),
        ("asked then aborted", false),
        ("asked again", true),
        ("finished", true),
        ("finished and touched", true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let before = SystemTime::now() - std::time::Duration::from_secs(5);
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "run_marker::tests::ending_child"])
            .env("PHOENIX_TEST_ENDING_CHILD", end)
            .env("PHOENIX_TEST_ENDING_CHILD_DATA", dir.path())
            .output()
            .unwrap();
        let metadata = std::fs::metadata(dir.path().join(NAME)).unwrap();
        assert_eq!(metadata.len() <= 1, clean, "{end}");
        let asked = std::fs::read(dir.path().join(NAME)).unwrap().first() == Some(&STOPPING);
        assert_eq!(asked, matches!(end, "asked" | "signalled"), "{end}");
        let failed = std::fs::read(dir.path().join(NAME)).unwrap().first() == Some(&FAILED);
        assert_eq!(failed, end.contains("then"), "{end}");
        assert!(metadata.modified().unwrap() > before, "{end}");
    }
}

fn limit_file_size(bytes: libc::rlim_t) {
    let limit = libc::rlimit {
        rlim_cur: bytes,
        rlim_max: libc::RLIM_INFINITY,
    };
    // SAFETY: sets this test child's own limit, and its signal's disposition.
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &raw const limit), 0);
    }
}

/// The marker's descriptor is free again. The next file opened may get it.
fn stop_after_a_failed_write(data: &Path) {
    limit_file_size(libc::RLIM_INFINITY);
    assert!(lock().is_none(), "the write was meant to fail");
    let _files: Vec<File> = (0..8)
        .map(|i| {
            let path = data.join(format!("kept-{i}"));
            std::fs::write(&path, "kept").unwrap();
            File::options().write(true).open(path).unwrap()
        })
        .collect();
    nix::sys::signal::raise(nix::sys::signal::Signal::SIGTERM).unwrap();
    unreachable!("the stop was swallowed");
}

#[test]
fn a_marker_that_could_not_be_written_neither_swallows_a_stop_nor_empties_another_file() {
    use std::os::unix::process::ExitStatusExt as _;
    let dir = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "run_marker::tests::ending_child"])
        .env("PHOENIX_TEST_ENDING_CHILD", "unwritten")
        .env("PHOENIX_TEST_ENDING_CHILD_DATA", dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.signal(), Some(libc::SIGTERM), "{output:?}");
    for i in 0..8 {
        let kept = std::fs::read_to_string(dir.path().join(format!("kept-{i}"))).unwrap();
        assert_eq!(kept, "kept");
    }
}

#[test]
fn a_requested_stop_that_did_not_finish_is_not_an_unclean_end() {
    for (state, end) in [
        (RUNNING, UnfinishedRunEnd::Unclean),
        (STOPPING, UnfinishedRunEnd::RequestedStopUnfinished),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let now = marker("2026-01-01T00:00:00Z", Some("boot"));
        let (file, _) = start(dir.path(), None, &now).unwrap();
        std::os::unix::fs::FileExt::write_all_at(&file, &[state], 0).unwrap();
        drop(file);
        let previous = start(dir.path(), None, &now).unwrap().1.unwrap();
        assert_eq!(previous.end, end);
        assert_eq!(previous.run.unwrap().pid, 7);
    }
}

#[test]
fn a_stop_that_arrives_as_a_shutdown_finishes_is_still_a_clean_end() {
    let dir = tempfile::tempdir().unwrap();
    let now = marker("2026-01-01T00:00:00Z", Some("boot"));
    let (file, _) = start(dir.path(), None, &now).unwrap();
    file.set_len(0).unwrap();
    std::os::unix::fs::FileExt::write_all_at(&file, &[STOPPING], 0).unwrap();
    drop(file);
    assert_eq!(start(dir.path(), None, &now).unwrap().1, None);
}

#[test]
fn a_shorter_marker_leaves_nothing_of_a_longer_one() {
    let dir = tempfile::tempdir().unwrap();
    let long = marker("2026-01-01T00:00:00Z", Some(&"b".repeat(300)));
    drop(start(dir.path(), None, &long).unwrap());
    let short = marker("2026-01-02T00:00:00Z", None);
    drop(start(dir.path(), None, &short).unwrap());
    let written = std::fs::read(dir.path().join(NAME)).unwrap();
    assert_eq!(
        serde_json::from_slice::<Marker>(&written[1..]).unwrap(),
        short
    );
}

#[test]
fn a_previous_run_is_reported_and_kept_when_this_one_cannot_write() {
    let dir = tempfile::tempdir().unwrap();
    let first = marker("2026-01-01T00:00:00Z", Some("boot"));
    drop(start(dir.path(), None, &first).unwrap());
    let left = std::fs::read(dir.path().join(NAME)).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--nocapture", "run_marker::tests::ending_child"])
        .env("PHOENIX_TEST_ENDING_CHILD", "unwritten and reported")
        .env("PHOENIX_TEST_ENDING_CHILD_DATA", dir.path())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(said.contains("PREVIOUS Some(7)"), "{said}");
    assert_eq!(std::fs::read(dir.path().join(NAME)).unwrap(), left);
}

#[test]
fn a_run_that_failed_while_it_stopped_is_an_unclean_end() {
    let dir = tempfile::tempdir().unwrap();
    let now = marker("2026-01-01T00:00:00Z", Some("boot"));
    let (file, _) = start(dir.path(), None, &now).unwrap();
    std::os::unix::fs::FileExt::write_all_at(&file, &[FAILED], 0).unwrap();
    drop(file);
    let previous = start(dir.path(), None, &now).unwrap().1.unwrap();
    assert_eq!(previous.end, UnfinishedRunEnd::Unclean);
}
