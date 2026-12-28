//! Guard against Windows GUI child processes flashing visible console windows.
//!
//! `buddy-app` uses `#![windows_subsystem = "windows"]`, so every production
//! `Command::new` / `ProcessCommand::new` call that can execute on Windows must
//! suppress console allocation via `CREATE_NO_WINDOW` (or pass the command to
//! `run_bounded`, which sets `CREATE_NO_WINDOW` before spawning).

use std::fs;
use std::path::{Path, PathBuf};

fn collect_production_rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries =
        fs::read_dir(dir).unwrap_or_else(|err| panic!("read_dir {}: {err}", dir.display()));
    for entry in entries {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            collect_production_rust_files(&path, out);
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".rs")
            || name == "tests.rs"
            || name.ends_with("_tests.rs")
            || name == "script_checks.rs"
        {
            continue;
        }
        out.push(path);
    }
}

/// Returns the non-test prefix of normalized LF `source`, stopping at the
/// file's `#[cfg(test)]` module declaration.
fn production_prefix(source: &str) -> &str {
    let cutoff = ["\n#[cfg(test)]\nmod ", "\n#[cfg(test)]\n#[path"]
        .into_iter()
        .filter_map(|marker| source.find(marker))
        .min();
    match cutoff {
        Some(idx) => &source[..idx],
        None => source,
    }
}

/// Returns true only if the enclosing function immediately preceding
/// `call_index` has a `#[cfg(unix)]` attribute directly attached to it.
fn is_unix_only_function(prefix: &str, call_index: usize) -> bool {
    let before = &prefix[..call_index];
    let Some(fn_pos) = before.rfind("fn ") else {
        return false;
    };
    let fn_line_start = before[..fn_pos].rfind('\n').map_or(0, |pos| pos + 1);
    for line in before[..fn_line_start].lines().rev() {
        let trimmed = line.trim();
        if trimmed.starts_with("#[cfg(unix)]") {
            return true;
        }
        if trimmed.starts_with("#[") || trimmed.starts_with("///") || trimmed.starts_with("//") {
            continue;
        }
        break;
    }
    false
}

fn sets_create_no_window(window: &str) -> bool {
    let has_flag = window.contains("CREATE_NO_WINDOW")
        || window.contains("0x08000000")
        || window.contains("0x0800_0000");
    (window.contains("creation_flags(") && has_flag) || window.contains("run_bounded(")
}

#[test]
fn every_windows_production_command_sets_create_no_window() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let crates_dir = manifest_dir.parent().expect("crates dir");
    let mut files = Vec::new();
    for crate_name in ["buddy-core", "buddy-app"] {
        collect_production_rust_files(&crates_dir.join(crate_name).join("src"), &mut files);
    }
    files.sort();
    assert!(!files.is_empty(), "expected production Rust source files");

    let mut violations = Vec::new();
    let mut checked_calls = 0usize;

    for path in files {
        let source = fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
            .replace("\r\n", "\n");
        let prod = production_prefix(&source);

        for needle in ["Command::new(", "ProcessCommand::new("] {
            let mut offset = 0;
            while let Some(rel) = prod[offset..].find(needle) {
                let abs = offset + rel;
                offset = abs + needle.len();

                // Skip matches inside comments.
                let line_start = prod[..abs].rfind('\n').map_or(0, |i| i + 1);
                let line_prefix = prod[line_start..abs].trim_start();
                if line_prefix.starts_with("//") {
                    continue;
                }

                if is_unix_only_function(prod, abs) {
                    continue;
                }

                checked_calls += 1;
                // Inspect the remainder of this function (up to the nearest next function/impl or 2500 bytes).
                let tail = &prod[abs..];
                let next_boundary = [
                    "\nfn ",
                    "\npub fn ",
                    "\npub(crate) fn ",
                    "\npub(super) fn ",
                    "\npub async fn ",
                    "\nasync fn ",
                    "\nimpl ",
                    "\nimpl<",
                ]
                .into_iter()
                .filter_map(|marker| tail[needle.len()..].find(marker).map(|i| i + needle.len()))
                .min()
                .unwrap_or(tail.len())
                .min(2500);
                let window = &tail[..next_boundary];

                if !sets_create_no_window(window) {
                    let line = prod[..abs].bytes().filter(|&b| b == b'\n').count() + 1;
                    violations.push(format!("{}:{line}", path.display()));
                }
            }
        }
    }

    assert!(
        checked_calls >= 15,
        "expected at least 15 Windows production Command::new sites, scanned {checked_calls}"
    );
    assert!(
        violations.is_empty(),
        "Windows production Command::new sites missing CREATE_NO_WINDOW:\n{}",
        violations.join("\n")
    );
}

#[test]
fn guard_rejects_unflagged_windows_command_and_isolated_unix_cfg() {
    assert!(!sets_create_no_window(
        "let mut c = Command::new(\"gh\"); c.output();"
    ));
    assert!(sets_create_no_window(
        "let mut c = Command::new(\"gh\"); c.creation_flags(CREATE_NO_WINDOW);"
    ));
    assert!(sets_create_no_window(
        "let mut c = Command::new(\"git\"); run_bounded(c, deadline, 1024);"
    ));

    let sample = "#[cfg(unix)]\nfn unix_only() {\n    Command::new(\"sh\");\n}\n\nfn cross_platform() {\n    Command::new(\"gh\");\n}\n";
    let unix_call = sample.find("Command::new(\"sh\")").unwrap();
    let cross_call = sample.find("Command::new(\"gh\")").unwrap();
    assert!(is_unix_only_function(sample, unix_call));
    assert!(!is_unix_only_function(sample, cross_call));
}
