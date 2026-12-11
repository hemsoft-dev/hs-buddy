use super::*;

#[test]
fn cleanup_failure_remains_visible_alongside_a_cancelled_primary_result() {
    let failure = CleanupFailure::capture(
        CleanupStage::Ownership,
        std::io::Error::from(std::io::ErrorKind::Interrupted),
    );
    assert_eq!(
        preparation_result(Err(InstallError::Cancelled), Err(failure)),
        Err(InstallError::CleanupFailed {
            cancelled: true,
            failure
        })
    );
    assert_eq!(
        preparation_result(Err(InstallError::Unavailable), Err(failure)),
        Err(InstallError::CleanupFailed {
            cancelled: false,
            failure
        })
    );
    assert_eq!(
        preparation_result(Err(InstallError::Cancelled), Ok(())),
        Err(InstallError::Cancelled)
    );
    assert_eq!(preparation_result(Ok(vec![1]), Ok(())), Ok(vec![1]));
}

#[test]
fn cleanup_diagnostics_keep_stage_and_code_without_private_error_messages() {
    let private = "synthetic-private-runtime-path";
    let failure = CleanupFailure::capture(CleanupStage::Reap, std::io::Error::other(private));
    assert_eq!(failure.stage, CleanupStage::Reap);
    assert_eq!(failure.kind, std::io::ErrorKind::Other);
    assert!(!format!("{failure:?}").contains(private));
    let error = std::io::Error::from_raw_os_error(4);
    let kind = error.kind();
    let failure = CleanupFailure::capture(CleanupStage::Ownership, error);
    assert_eq!(failure.os_code, Some(4));
    assert_eq!(failure.kind, kind);
}

#[test]
fn cancelled_preparation_cannot_launch_or_create_directories() {
    let root = tempfile::tempdir().unwrap();
    let absent = root.path().join("must-remain-absent");
    assert!(matches!(
        prepare_blocking(
            Path::new("not-an-executable"),
            &absent,
            &AtomicBool::new(true)
        ),
        Err(InstallError::Cancelled)
    ));
    assert!(!absent.exists());
}

fn fixture(root: &Path) -> Receipt {
    std::fs::write(root.join(PROGRAM), b"synthetic wrapper").unwrap();
    std::fs::write(root.join("runtime.node"), b"synthetic native runtime").unwrap();
    Receipt {
        version: RUNTIME_VERSION.into(),
        program: root.join(PROGRAM),
        wrapper_sha256: hash_file(&root.join(PROGRAM)).unwrap(),
        runtime_sha256: hash_file(&root.join("runtime.node")).unwrap(),
    }
}

#[test]
fn only_matching_runtime_version_and_both_file_hashes_are_accepted() {
    let root = tempfile::tempdir().unwrap();
    assert!(verify_receipt(root.path(), fixture(root.path())).is_ok());
    let mut receipt = fixture(root.path());
    receipt.version = "other".into();
    assert!(verify_receipt(root.path(), receipt).is_err());
    let mut receipt = fixture(root.path());
    receipt.wrapper_sha256 = "changed".into();
    assert!(verify_receipt(root.path(), receipt).is_err());
    let mut receipt = fixture(root.path());
    receipt.runtime_sha256 = "changed".into();
    assert!(verify_receipt(root.path(), receipt).is_err());
    let receipt = fixture(root.path());
    std::fs::write(root.path().join("runtime.node"), b"tampered").unwrap();
    assert!(verify_receipt(root.path(), receipt).is_err());
}

#[test]
fn a_receipt_cannot_select_a_program_outside_its_owned_root() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    assert!(verify_receipt(root.path(), fixture(outside.path())).is_err());
    assert!(hash_file(root.path().join("missing").as_path()).is_err());
    std::fs::write(root.path().join(PROGRAM), b"").unwrap();
    assert!(hash_file(&root.path().join(PROGRAM)).is_err());
}

#[test]
fn runtime_location_rejects_stale_duplicate_and_oversize_markers() {
    let root = tempfile::tempdir().unwrap();
    let embedded = root.path().join("embedded");
    std::fs::create_dir(&embedded).unwrap();
    fixture(&embedded);
    let marker = embedded.join(".copilot-runtime-version");
    std::fs::write(&marker, RUNTIME_VERSION).unwrap();
    assert_eq!(locate_runtime(root.path()).unwrap(), embedded.join(PROGRAM));
    std::fs::write(&marker, "stale").unwrap();
    assert!(locate_runtime(root.path()).is_err());
    std::fs::write(&marker, "x".repeat(65)).unwrap();
    assert!(locate_runtime(root.path()).is_err());
    std::fs::write(&marker, RUNTIME_VERSION).unwrap();
    let nested = embedded.join("version");
    std::fs::create_dir(&nested).unwrap();
    fixture(&nested);
    std::fs::write(nested.join(".copilot-runtime-version"), RUNTIME_VERSION).unwrap();
    assert!(locate_runtime(root.path()).is_err());
}

#[test]
fn helper_arguments_preserve_unicode_as_one_argument_and_use_owned_homes() {
    let root = tempfile::tempdir().unwrap();
    let owned = root.path().join("runtime with spaces 界");
    let command = helper_command(&std::env::current_exe().unwrap(), &owned).unwrap();
    let args: Vec<_> = command.get_args().collect();
    assert_eq!(args[0], "--prepare-copilot-runtime");
    assert_eq!(Path::new(args[1]), owned.canonicalize().unwrap());
    let envs: std::collections::BTreeMap<_, _> = command.get_envs().collect();
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "GH_CONFIG_DIR",
    ] {
        let value = envs[std::ffi::OsStr::new(key)].unwrap();
        assert!(Path::new(value).starts_with(owned.canonicalize().unwrap()));
    }
    assert!(
        helper_command(
            &std::env::current_exe().unwrap(),
            Path::new("relative-private")
        )
        .is_err()
    );
    for name in [
        "GH_TOKEN",
        "github_token",
        "COPILOT_CLI_PATH",
        "OPENAI_API_KEY",
        "OTEL_EXPORTER_OTLP_HEADERS",
        "NODE_OPTIONS",
        "RUST_LOG",
        "DYLD_PRINT_LIBRARIES",
        "DYLD_PRINT_APIS",
        "DYLD_INSERT_LIBRARIES",
    ] {
        assert!(sensitive_name(std::ffi::OsStr::new(name)));
    }
    assert!(!sensitive_name(std::ffi::OsStr::new("PATH")));
}

#[cfg(unix)]
#[test]
fn helper_stderr_fails_promptly_without_waiting_for_a_stdout_receipt() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let helper = directory.path().join("diagnostic-helper");
    std::fs::write(
        &helper,
        "#!/bin/sh\nread command || exit 2\n/usr/bin/head -c 262144 /dev/zero >&2\nprintf '{}\\n'\nread command\n",
    ).unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancellation = cancelled.clone();
    let (done, finished) = std::sync::mpsc::channel();
    let timer = std::thread::spawn(move || {
        if finished.recv_timeout(Duration::from_secs(2)).is_err() {
            cancellation.store(true, Ordering::Release);
        }
    });
    let result = prepare_blocking(&helper, &directory.path().join("runtime"), &cancelled);
    let _ = done.send(());
    timer.join().unwrap();
    assert!(
        matches!(result, Err(InstallError::Unavailable)),
        "stderr must fail before cancellation: {:?}",
        result.err()
    );
}

#[cfg(unix)]
#[test]
fn a_valid_receipt_does_not_allow_even_short_helper_diagnostics() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("runtime");
    private_directory(&root).unwrap();
    let receipt = fixture(&root);
    std::fs::write(
        root.join("receipt.json"),
        format!("{}\n", serde_json::to_string(&receipt).unwrap()),
    )
    .unwrap();
    let helper = directory.path().join("diagnostic-helper");
    std::fs::write(&helper, "#!/bin/sh\nread command || exit 2\nprintf diagnostic >&2\ncat \"$2/receipt.json\"\nread command\n").unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(
        prepare_blocking(&helper, &root, &AtomicBool::new(false)),
        Err(InstallError::Unavailable)
    ));
}

#[test]
fn dropping_preparation_cancels_its_owned_blocking_work() {
    let cancelled = Arc::new(AtomicBool::new(false));
    {
        let _guard = CancelOnDrop(cancelled.clone());
        assert!(!cancelled.load(Ordering::Acquire));
    }
    assert!(cancelled.load(Ordering::Acquire));
}

#[cfg(unix)]
#[test]
fn a_native_library_symlink_cannot_escape_the_owned_root() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let mut receipt = fixture(root.path());
    std::fs::write(outside.path().join("outside"), b"outside").unwrap();
    std::fs::remove_file(root.path().join("runtime.node")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("outside"),
        root.path().join("runtime.node"),
    )
    .unwrap();
    receipt.runtime_sha256 = hash_file(&outside.path().join("outside")).unwrap();
    assert!(verify_receipt(root.path(), receipt).is_err());
}

#[test]
fn upgraded_profile_locates_versioned_runtime_past_stale_root_and_many_entries() {
    let root = tempfile::tempdir().unwrap();
    let embedded = root.path().join("embedded");
    std::fs::create_dir(&embedded).unwrap();
    fixture(&embedded);
    std::fs::write(embedded.join(".copilot-runtime-version"), "1.0.110").unwrap();
    for index in 0..20 {
        let extra = embedded.join(format!("older-{index:02}"));
        std::fs::create_dir(&extra).unwrap();
        std::fs::write(extra.join(".copilot-runtime-version"), "1.0.109").unwrap();
    }
    let versioned = embedded_version_dir(root.path());
    assert_eq!(versioned, embedded.join(RUNTIME_VERSION));
    std::fs::create_dir(&versioned).unwrap();
    fixture(&versioned);
    std::fs::write(versioned.join(".copilot-runtime-version"), RUNTIME_VERSION).unwrap();
    assert_eq!(
        locate_runtime(root.path()).unwrap(),
        versioned.join(PROGRAM)
    );
}

#[cfg(unix)]
#[test]
fn runtime_location_ignores_symlinked_version_directory() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let embedded = root.path().join("embedded");
    std::fs::create_dir(&embedded).unwrap();
    fixture(outside.path());
    std::fs::write(
        outside.path().join(".copilot-runtime-version"),
        RUNTIME_VERSION,
    )
    .unwrap();
    std::os::unix::fs::symlink(outside.path(), embedded_version_dir(root.path())).unwrap();
    assert!(locate_runtime(root.path()).is_err());
}
