//! Commands that must work without opening a window or reading user settings.

use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Open,
    Help,
    Version,
    #[cfg(windows)]
    ImportElectronTempo,
    ImportElectronTodoist,
    TerminalHost,
    AutomationHost,
    RalphHost(PathBuf),
    RalphExec,
    RalphGitCredential(String),
    PrepareCopilotRuntime(PathBuf),
    QualifyCopilot(PathBuf),
}

pub fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Command, &'static str> {
    let mut arguments = arguments.into_iter();
    let Some(argument) = arguments.next() else {
        return Ok(Command::Open);
    };
    if argument == "--prepare-copilot-runtime" || argument == "--qualify-copilot" {
        let root = arguments
            .next()
            .map(PathBuf::from)
            .ok_or("A private runtime directory is required.")?;
        if !root.is_absolute() || arguments.next().is_some() {
            return Err("A single absolute private runtime directory is required.");
        }
        return Ok(if argument == "--qualify-copilot" {
            Command::QualifyCopilot(root)
        } else {
            Command::PrepareCopilotRuntime(root)
        });
    }
    if argument == "--ralph-host" {
        let run = arguments
            .next()
            .map(PathBuf::from)
            .ok_or("A run folder is required.")?;
        if !run.is_absolute() || arguments.next().is_some() {
            return Err("A single absolute run folder is required.");
        }
        return Ok(Command::RalphHost(run));
    }
    if argument == "--ralph-git-credential" {
        let action = arguments
            .next()
            .and_then(|value| value.into_string().ok())
            .filter(|action| matches!(action.as_str(), "get" | "store" | "erase"))
            .ok_or("A valid Git credential action is required.")?;
        if arguments.next().is_some() {
            return Err("A single Git credential action is required.");
        }
        return Ok(Command::RalphGitCredential(action));
    }
    if arguments.next().is_some() {
        return Err("Unexpected arguments. Use --help for usage.");
    }
    match argument.to_str() {
        Some("--help" | "-h") => Ok(Command::Help),
        Some("--version" | "-V") => Ok(Command::Version),
        #[cfg(windows)]
        Some("--import-electron-tempo") => Ok(Command::ImportElectronTempo),
        Some("--import-electron-todoist") => Ok(Command::ImportElectronTodoist),
        Some("--terminal-host") => Ok(Command::TerminalHost),
        Some("--automation-host") => Ok(Command::AutomationHost),
        Some("--ralph-exec") => Ok(Command::RalphExec),
        _ => Err("Unknown argument. Use --help for usage."),
    }
}

pub fn print_help() {
    println!(
        "{}\nUsage: {} [--help | --version]\n\nConfiguration:\n  BUDDY_CONVEX_URL   Convex backend URL\n  BUDDY_CONFIG_PATH  Optional isolated settings file",
        env!("BUDDY_PRODUCT_NAME"),
        env!("BUDDY_BINARY_NAME")
    );
    println!(
        "\nMigration:\n  --import-electron-todoist  Reuse Electron's TODOIST_API_TOKEN in an empty native vault, without opening a window or contacting Todoist"
    );
    #[cfg(windows)]
    println!(
        "\nWindows migration:\n  --import-electron-tempo  Reuse Electron Tempo/Jira in an empty native vault, without opening a window or contacting services"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_command_starts_the_desktop() {
        assert_eq!(parse([]), Ok(Command::Open));
    }

    #[test]
    fn informational_commands_do_not_start_the_desktop() {
        for argument in ["--help", "-h"] {
            assert_eq!(parse([argument.into()]), Ok(Command::Help));
        }
        for argument in ["--version", "-V"] {
            assert_eq!(parse([argument.into()]), Ok(Command::Version));
        }
    }

    #[test]
    #[cfg(windows)]
    fn explicit_electron_import_never_opens_the_desktop_or_accepts_secrets_in_arguments() {
        assert_eq!(
            parse(["--import-electron-tempo".into()]),
            Ok(Command::ImportElectronTempo)
        );
        let error = parse(["--import-electron-tempo".into(), "private-value".into()]).unwrap_err();
        assert!(!error.contains("private-value"));
    }

    #[test]
    fn explicit_todoist_import_never_opens_the_desktop_or_accepts_secrets_in_arguments() {
        assert_eq!(
            parse(["--import-electron-todoist".into()]),
            Ok(Command::ImportElectronTodoist)
        );
        let error =
            parse(["--import-electron-todoist".into(), "private-value".into()]).unwrap_err();
        assert!(!error.contains("private-value"));
        // A token-looking argument is never a command or a value.
        assert!(parse(["private-value".into()]).is_err());
    }

    #[test]
    fn private_terminal_host_is_a_separate_non_gui_command() {
        assert_eq!(parse(["--terminal-host".into()]), Ok(Command::TerminalHost));
        assert!(parse(["--terminal-host".into(), "unexpected".into()]).is_err());
    }

    #[test]
    fn private_automation_host_is_a_separate_non_gui_command() {
        assert_eq!(
            parse(["--automation-host".into()]),
            Ok(Command::AutomationHost)
        );
        assert!(parse(["--automation-host".into(), "unexpected".into()]).is_err());
    }

    #[test]
    fn private_ralph_processes_are_separate_non_gui_commands() {
        let run = std::env::temp_dir().join("ralph run 界");
        assert_eq!(
            parse(["--ralph-host".into(), run.clone().into_os_string()]),
            Ok(Command::RalphHost(run.clone()))
        );
        assert!(parse(["--ralph-host".into()]).is_err());
        assert!(parse(["--ralph-host".into(), "relative".into()]).is_err());
        assert!(parse(["--ralph-host".into(), run.into_os_string(), "extra".into()]).is_err());
        assert_eq!(parse(["--ralph-exec".into()]), Ok(Command::RalphExec));
        assert!(parse(["--ralph-exec".into(), "unexpected".into()]).is_err());
        for action in ["get", "store", "erase"] {
            assert_eq!(
                parse(["--ralph-git-credential".into(), action.into()]),
                Ok(Command::RalphGitCredential(action.into()))
            );
        }
        for bad in [
            vec!["--ralph-git-credential".into()],
            vec!["--ralph-git-credential".into(), "secret-verb".into()],
            vec![
                "--ralph-git-credential".into(),
                "get".into(),
                "extra".into(),
            ],
        ] {
            let error = parse(bad).unwrap_err();
            assert!(!error.contains("secret-verb") && !error.contains("extra"));
        }
    }

    #[test]
    fn private_runtime_helper_requires_one_absolute_path_without_echoing_it() {
        let root = std::env::temp_dir().join("synthetic-runtime-界");
        assert_eq!(
            parse([
                "--prepare-copilot-runtime".into(),
                root.clone().into_os_string()
            ]),
            Ok(Command::PrepareCopilotRuntime(root))
        );
        for arguments in [
            vec!["--prepare-copilot-runtime".into()],
            vec![
                "--prepare-copilot-runtime".into(),
                "private-relative".into(),
            ],
            vec![
                "--prepare-copilot-runtime".into(),
                std::env::temp_dir().into_os_string(),
                "private-extra".into(),
            ],
        ] {
            let error = parse(arguments).unwrap_err();
            assert!(!error.contains("private-relative") && !error.contains("private-extra"));
        }
    }

    #[test]
    fn offline_qualification_requires_a_single_absolute_root_before_runtime_guard() {
        let root = std::env::temp_dir().join("synthetic-qualification-界");
        assert_eq!(
            parse(["--qualify-copilot".into(), root.clone().into_os_string()]),
            Ok(Command::QualifyCopilot(root))
        );
        for arguments in [
            vec!["--qualify-copilot".into()],
            vec!["--qualify-copilot".into(), "private-relative".into()],
            vec![
                "--qualify-copilot".into(),
                std::env::temp_dir().into_os_string(),
                "private-extra".into(),
            ],
        ] {
            let error = parse(arguments).unwrap_err();
            assert!(!error.contains("private-relative") && !error.contains("private-extra"));
        }
    }

    #[test]
    fn unexpected_arguments_do_not_start_the_desktop_or_echo_values() {
        for arguments in [
            vec!["private-value".into()],
            vec!["--version".into(), "private-value".into()],
        ] {
            let error = parse(arguments).unwrap_err();
            assert!(!error.contains("private-value"));
        }
    }
}
