//! Guard against Windows GUI child processes flashing visible console windows.
//!
//! `buddy-app` uses `#![windows_subsystem = "windows"]`, so every production
//! `Command::new` / `ProcessCommand::new` call that can execute on Windows must
//! suppress console allocation via `CREATE_NO_WINDOW` (or pass that specific
//! command binding to `run_bounded`, which sets `CREATE_NO_WINDOW` before
//! spawning).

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

fn next_cfg_test_attr(source: &str, offset: usize) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    for marker in [
        "#[cfg(test)]",
        "#[cfg(all(test,",
        "#[cfg(all(unix, test))]",
        "#[cfg(all(windows, test))]",
    ] {
        if let Some(rel) = source[offset..].find(marker) {
            let start = offset + rel;
            let end = source[start..]
                .find(']')
                .map_or(source.len(), |i| start + i + 1);
            if best.is_none_or(|(b, _)| start < b) {
                best = Some((start, end));
            }
        }
    }
    best
}

/// Strips inline `#[cfg(test)]` / `#[cfg(all(test, ...))]` items while preserving
/// production code that follows out-of-line `#[cfg(test)] mod tests;` items.
fn production_source(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut offset = 0;
    while let Some((attr_start, attr_end)) = next_cfg_test_attr(source, offset) {
        let line_start = source[..attr_start].rfind('\n').map_or(0, |i| i + 1);
        let line_prefix = &source[line_start..attr_start];
        if line_prefix.trim_start().starts_with("//") {
            out.push_str(&source[offset..attr_end]);
            offset = attr_end;
            continue;
        }

        // Look ahead past attributes/blank lines to the item `#[cfg(test)]` gates.
        let mut cursor = attr_end;
        while cursor < source.len() {
            let line_end = source[cursor..]
                .find('\n')
                .map_or(source.len(), |i| cursor + i + 1);
            let trimmed = source[cursor..line_end].trim();
            if trimmed.is_empty() || trimmed.starts_with("#[") || trimmed.starts_with("//") {
                cursor = line_end;
                continue;
            }
            // Out-of-line `mod tests;` only affects that single line.
            if trimmed.starts_with("mod ") && trimmed.ends_with(';') {
                out.push_str(&source[offset..line_end]);
                offset = line_end;
            } else if let Some(brace_rel) = source[cursor..].find('{') {
                // Skip the entire braced inline `#[cfg(test)]` item (e.g. `mod tests { ... }` or test fn).
                let brace_pos = cursor + brace_rel;
                let end = find_matching_brace(source, brace_pos).unwrap_or(source.len());
                out.push_str(&source[offset..attr_start]);
                // Keep line numbering aligned for diagnostics.
                for _ in source[attr_start..end].bytes().filter(|&b| b == b'\n') {
                    out.push('\n');
                }
                offset = end;
            } else {
                out.push_str(&source[offset..line_end]);
                offset = line_end;
            }
            break;
        }
        if cursor >= source.len() {
            out.push_str(&source[offset..]);
            return out;
        }
    }
    out.push_str(&source[offset..]);
    out
}

/// Finds the byte index immediately after the `}` matching the `{` at `open_pos`.
fn find_matching_brace(source: &str, open_pos: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut depth = 0usize;
    let mut i = open_pos;
    let mut in_string = false;
    let mut in_line_comment = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_line_comment {
            if b == b'\n' {
                in_line_comment = false;
            }
            i += 1;
            continue;
        }
        if in_string {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            in_line_comment = true;
            i += 2;
            continue;
        }
        if b == b'"' {
            in_string = true;
            i += 1;
            continue;
        }
        if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(i + 1);
            }
        }
        i += 1;
    }
    None
}

/// Returns true only if the enclosing function immediately preceding
/// `call_index` has a `#[cfg(unix)]` attribute directly attached to it.
fn is_unix_only_function(source: &str, call_index: usize) -> bool {
    let before = &source[..call_index];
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

/// Extracts the remaining slice of the enclosing function body starting at `call_index`.
fn enclosing_function_tail(source: &str, call_index: usize) -> &str {
    let before = &source[..call_index];
    if let Some(fn_pos) = before.rfind("fn ")
        && let Some(brace_rel) = source[fn_pos..].find('{')
        && fn_pos + brace_rel < call_index
        && let Some(end) = find_matching_brace(source, fn_pos + brace_rel)
    {
        return &source[call_index..end];
    }
    &source[call_index..source.len().min(call_index + 2500)]
}

/// Extracts the variable name from `let [mut] <name> = ...Command::new(`.
fn bound_command_var(line_prefix: &str) -> Option<&str> {
    let after_let = line_prefix.trim().strip_prefix("let ")?;
    let after_mut = after_let
        .trim_start()
        .strip_prefix("mut ")
        .unwrap_or(after_let);
    let ident: &str = after_mut
        .trim_start()
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .next()?;
    if ident.is_empty() { None } else { Some(ident) }
}

fn has_no_window_flag(text: &str) -> bool {
    text.contains("CREATE_NO_WINDOW") || text.contains("0x08000000") || text.contains("0x0800_0000")
}

fn command_sets_create_no_window(line_prefix: &str, fn_tail: &str) -> bool {
    if let Some(var) = bound_command_var(line_prefix) {
        let direct_flag_call = format!("{var}.creation_flags(");
        if let Some(pos) = fn_tail.find(&direct_flag_call) {
            let call_end = fn_tail[pos..].find(';').map_or(fn_tail.len(), |i| pos + i);
            if has_no_window_flag(&fn_tail[pos..call_end]) {
                return true;
            }
        }
        // Only accept `run_bounded` when this specific command binding is passed to it.
        let bounded_call = format!("run_bounded({var},");
        let bounded_call_spaced = format!("run_bounded( {var},");
        if fn_tail.contains(&bounded_call) || fn_tail.contains(&bounded_call_spaced) {
            return true;
        }
        return false;
    }

    // Chained `Command::new(...).creation_flags(CREATE_NO_WINDOW)` in a single statement.
    let stmt_end = fn_tail.find(';').unwrap_or(fn_tail.len());
    let stmt = &fn_tail[..stmt_end];
    stmt.contains(".creation_flags(") && has_no_window_flag(stmt)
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
        let raw = fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
            .replace("\r\n", "\n");
        let prod = production_source(&raw);

        let needle = "Command::new(";
        let mut offset = 0;
        while let Some(rel) = prod[offset..].find(needle) {
            let abs = offset + rel;
            offset = abs + needle.len();

            let line_start = prod[..abs].rfind('\n').map_or(0, |i| i + 1);
            let line_prefix = &prod[line_start..abs];
            if line_prefix.trim_start().starts_with("//") {
                continue;
            }

            if is_unix_only_function(&prod, abs) {
                continue;
            }

            checked_calls += 1;
            let fn_tail = enclosing_function_tail(&prod, abs);
            if !command_sets_create_no_window(line_prefix, fn_tail) {
                let line = prod[..abs].bytes().filter(|&b| b == b'\n').count() + 1;
                violations.push(format!("{}:{line}", path.display()));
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
fn guard_ties_exemption_to_specific_command_and_handles_out_of_line_test_mods() {
    // Rejects an unflagged command even when another command in the same function uses run_bounded.
    let mixed = r#"
fn mixed() {
    let mut bounded = Command::new("git");
    run_bounded(bounded, deadline, 1024);
    let mut leaked = Command::new("gh");
    let _ = leaked.output();
}
"#;
    let leaked_pos = mixed.find("Command::new(\"gh\")").unwrap();
    let leaked_line_start = mixed[..leaked_pos].rfind('\n').map_or(0, |i| i + 1);
    assert!(!command_sets_create_no_window(
        &mixed[leaked_line_start..leaked_pos],
        enclosing_function_tail(mixed, leaked_pos),
    ));

    let bounded_pos = mixed.find("Command::new(\"git\")").unwrap();
    let bounded_line_start = mixed[..bounded_pos].rfind('\n').map_or(0, |i| i + 1);
    assert!(command_sets_create_no_window(
        &mixed[bounded_line_start..bounded_pos],
        enclosing_function_tail(mixed, bounded_pos),
    ));

    // Preserves production code after an out-of-line `#[cfg(test)] mod tests;` header.
    let with_header_mod =
        "#[cfg(test)]\nmod tests;\n\nfn run() {\n    let mut cmd = Command::new(\"gh\");\n}\n";
    let filtered = production_source(with_header_mod);
    assert!(filtered.contains("Command::new(\"gh\")"));

    // Strips inline `#[cfg(test)] mod tests { ... }` while keeping earlier production code.
    let with_inline_mod =
        "fn prod() {}\n#[cfg(test)]\nmod tests {\n    fn t() { Command::new(\"git\"); }\n}\n";
    let filtered_inline = production_source(with_inline_mod);
    assert!(!filtered_inline.contains("Command::new(\"git\")"));

    // Scopes indented `impl` methods so a later method's flag cannot excuse an earlier method.
    let impl_methods = r#"
impl Worker {
    fn bad(&self) {
        let mut cmd = Command::new("gh");
        let _ = cmd.output();
    }

    fn good(&self) {
        let mut cmd = Command::new("gh");
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}
"#;
    let bad_pos = impl_methods.find("Command::new(\"gh\")").unwrap();
    let bad_line_start = impl_methods[..bad_pos].rfind('\n').map_or(0, |i| i + 1);
    assert!(!command_sets_create_no_window(
        &impl_methods[bad_line_start..bad_pos],
        enclosing_function_tail(impl_methods, bad_pos),
    ));
}
