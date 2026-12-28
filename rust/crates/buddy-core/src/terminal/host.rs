//! Per-session supervisor. It waits for Start before creating any shell or PTY.
use std::io::{self, Read, Write};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread;
use std::time::Duration;

use portable_pty::{Child, CommandBuilder, PtySize, native_pty_system};

use super::TerminalSize;
use super::input::{MAX_PASTE_BYTES, MAX_PENDING_INPUTS};
use super::protocol::{Command, Event, OUTPUT_CHUNK_BYTES, read_frame, write_frame};

/// Electron's fallback `WT_SESSION` and `WT_PROFILE_ID` values.
const WINDOWS_TERMINAL_MARKERS: [(&str, &str); 2] = [
    ("WT_SESSION", "b916bc1b-75a7-4c9a-8a38-6e8d06032505"),
    ("WT_PROFILE_ID", "{61c54bbd-c2c6-5271-96e7-009a87ff44bf}"),
];

/// The variables a shell starts with on top of the inherited environment
/// (`buildTerminalEnv` in `terminalPathUtils.ts`): colour support, the
/// terminal's name, and on Windows Windows Terminal's markers so prompt
/// tools enable colour and Unicode glyphs. A marker the parent already has
/// is kept. `COLORFGBG` is not sent: Electron's fixed `15;0` describes its
/// always-dark terminal, while this one follows the app's light or dark theme.
fn terminal_environment(
    windows: bool,
    inherited: impl Fn(&str) -> bool,
) -> Vec<(&'static str, &'static str)> {
    let mut environment = vec![
        ("TERM", "xterm-256color"),
        ("COLORTERM", "truecolor"),
        ("TERM_PROGRAM", "hs-buddy"),
    ];
    if windows {
        environment.extend(
            WINDOWS_TERMINAL_MARKERS
                .into_iter()
                .filter(|(key, _)| !inherited(key)),
        );
    }
    environment
}

struct EventWriter<W> {
    writer: W,
    closed: bool,
}

impl<W: Write> EventWriter<W> {
    fn new(writer: W) -> Self {
        Self {
            writer,
            closed: false,
        }
    }

    fn emit(&mut self, event: &Event) -> io::Result<()> {
        // Keep draining final shell output after completion so exited shells
        // retain trailing lines, while suppressing late input/resize acks.
        if self.closed && !matches!(event, Event::Output { .. }) {
            return Ok(());
        }
        write_frame(&mut self.writer, event)
    }

    fn finish(&mut self, event: &Event) -> io::Result<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        write_frame(&mut self.writer, event)
    }
}

type Output = Arc<Mutex<EventWriter<io::Stdout>>>;

fn expected_pty_eof(error: &io::Error) -> bool {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::EIO) {
        return true;
    }
    error.kind() == io::ErrorKind::BrokenPipe
}

fn send(output: &Output, event: &Event) -> io::Result<()> {
    output.lock().unwrap_or_else(|e| e.into_inner()).emit(event)
}

fn send_terminal(output: &Output, event: &Event) -> io::Result<()> {
    output
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .finish(event)
}

enum Message {
    Command(Command),
    InputEnded,
    OutputEnded,
    Failed(&'static str),
}

enum PtyOperation {
    Input { id: u64, bytes: Vec<u8> },
    Resize(TerminalSize),
}

fn flush_pending_resize(
    pending: &mut Option<TerminalSize>,
    tx: &mpsc::SyncSender<PtyOperation>,
) -> Result<(), &'static str> {
    let Some(size) = *pending else {
        return Ok(());
    };
    match tx.try_send(PtyOperation::Resize(size)) {
        Ok(()) => {
            *pending = None;
            Ok(())
        }
        Err(mpsc::TrySendError::Full(_)) => Ok(()),
        Err(mpsc::TrySendError::Disconnected(_)) => Err("The terminal input writer stopped."),
    }
}

fn run_pty_operation<W, R, E>(
    operation: PtyOperation,
    writer: &mut W,
    mut resize: R,
    mut emit: E,
) -> Result<(), &'static str>
where
    W: Write,
    R: FnMut(TerminalSize) -> Result<bool, &'static str>,
    E: FnMut(&Event) -> io::Result<()>,
{
    match operation {
        PtyOperation::Input { id, bytes } => {
            if writer
                .write_all(&bytes)
                .and_then(|()| writer.flush())
                .is_err()
            {
                return Err(
                    "The PTY input write failed; its result is uncertain and will not be replayed.",
                );
            }
            let _ = emit(&Event::InputWritten {
                id,
                bytes: bytes.len(),
            });
            Ok(())
        }
        PtyOperation::Resize(size) => {
            if resize(size)? {
                let _ = emit(&Event::Resized {
                    columns: size.columns(),
                    rows: size.rows(),
                });
            }
            Ok(())
        }
    }
}

struct ShellChild {
    child: Box<dyn Child + Send + Sync>,
    #[cfg(unix)]
    pid: u32,
    reaped: bool,
}

impl ShellChild {
    fn cleanup(&mut self) -> io::Result<u32> {
        if self.reaped {
            return Ok(0);
        }
        #[cfg(unix)]
        if !self.reaped
            && let Err(error) = super::ownership::shell_exited(self.pid as i32)
        {
            // If another actor reaped the child, its numeric PID is no longer
            // authority to signal a session or call Child::kill.
            self.reaped = true;
            return Err(error);
        }
        #[cfg(unix)]
        let cleanup = super::ownership::signal_shell_session(self.pid as i32, libc::SIGKILL);
        if !self.reaped {
            let _ = self.child.kill();
            let status = self.child.wait()?;
            self.reaped = true;
            #[cfg(unix)]
            cleanup?;
            return Ok(status.exit_code());
        }
        #[cfg(unix)]
        cleanup?;
        Ok(0)
    }
}

impl Drop for ShellChild {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.cleanup();
        }
    }
}

fn pty_size(size: TerminalSize) -> PtySize {
    PtySize {
        rows: size.rows(),
        cols: size.columns(),
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// Called before logger, settings, network, or GPUI initialization in the host process.
/// Stdout carries only bounded binary frames. Nothing is logged from terminal contents.
pub fn run_terminal_host() -> i32 {
    match run() {
        Ok(()) => 0,
        Err(error) => {
            let message = error.to_string().chars().take(512).collect();
            let _ = write_frame(&mut io::stdout(), &Event::Error { message });
            1
        }
    }
}

fn run() -> io::Result<()> {
    let mut input = io::stdin();
    let Some(start) = read_frame::<Command>(&mut input)? else {
        return Ok(());
    };
    let size = start.size().map_err(io::Error::other)?;
    let Command::Start { shell, .. } = start else {
        return Err(io::Error::other("The terminal host requires Start first."));
    };
    shell.validate().map_err(io::Error::other)?;
    let pair = native_pty_system()
        .openpty(pty_size(size))
        .map_err(io::Error::other)?;
    let mut command = CommandBuilder::new(&shell.program);
    command.args(&shell.arguments);
    command.cwd(&shell.directory);
    for (key, value) in terminal_environment(cfg!(windows), |key| std::env::var_os(key).is_some()) {
        command.env(key, value);
    }
    let child = pair
        .slave
        .spawn_command(command)
        .map_err(io::Error::other)?;
    let pid = child
        .process_id()
        .ok_or_else(|| io::Error::other("The PTY shell has no process identity."))?;
    let mut child = ShellChild {
        child,
        #[cfg(unix)]
        pid,
        reaped: false,
    };
    #[cfg(unix)]
    if unsafe { libc::getsid(pid as i32) } != pid as i32 {
        return Err(io::Error::other(
            "The PTY shell did not enter its own session.",
        ));
    }
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().map_err(io::Error::other)?;
    // Taking and dropping this writer is required even when no input is ever sent.
    let mut writer = pair.master.take_writer().map_err(io::Error::other)?;
    let master = Arc::new(Mutex::new(Some(pair.master)));
    let output = Arc::new(Mutex::new(EventWriter::new(io::stdout())));
    send(&output, &Event::Started { shell_pid: pid })?;
    let closing = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::sync_channel(128);
    // Reserve one extra slot beyond MAX_PENDING_INPUTS so a single in-flight
    // resize can always be enqueued alongside a full input budget.
    let (write_tx, write_rx) = mpsc::sync_channel::<PtyOperation>(MAX_PENDING_INPUTS + 1);

    let controls = tx.clone();
    thread::Builder::new()
        .name("terminal-host-control".into())
        .spawn(move || {
            loop {
                match read_frame::<Command>(&mut input) {
                    Ok(Some(command)) => {
                        if controls.send(Message::Command(command)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {
                        let _ = controls.send(Message::InputEnded);
                        break;
                    }
                    Err(_) => {
                        let _ =
                            controls.send(Message::Failed("The terminal control pipe is invalid."));
                        break;
                    }
                }
            }
        })?;
    let read_output = output.clone();
    let read_events = tx.clone();
    let read_thread = thread::Builder::new()
        .name("terminal-host-output".into())
        .spawn(move || {
            let mut buffer = [0; OUTPUT_CHUNK_BYTES];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(length) => {
                        if send(
                            &read_output,
                            &Event::Output {
                                bytes: buffer[..length].to_vec(),
                            },
                        )
                        .is_err()
                        {
                            break;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) if expected_pty_eof(&error) => {
                        break;
                    }
                    Err(_) => {
                        let _ = read_events.send(Message::Failed("The PTY output stream failed."));
                        return;
                    }
                }
            }
            let _ = read_events.send(Message::OutputEnded);
        })?;
    let write_output = output.clone();
    let write_events = tx.clone();
    let write_closing = closing.clone();
    let write_master = master.clone();
    let write_thread = thread::Builder::new()
        .name("terminal-host-input".into())
        .spawn(move || {
            while let Ok(operation) = write_rx.recv() {
                if write_closing.load(Ordering::Acquire) {
                    break;
                }
                let mut emitted = true;
                let result = run_pty_operation(
                    operation,
                    &mut writer,
                    |size| {
                        let guard = write_master.lock().unwrap_or_else(|e| e.into_inner());
                        let Some(master) = guard.as_ref() else {
                            return Ok(false);
                        };
                        master
                            .resize(pty_size(size))
                            .map(|()| true)
                            .map_err(|_| "The PTY resize failed.")
                    },
                    |event| {
                        let result = send(&write_output, event);
                        if result.is_err() {
                            emitted = false;
                        }
                        result
                    },
                );
                if let Err(message) = result {
                    let _ = write_events.send(Message::Failed(message));
                    break;
                }
                if !emitted {
                    break;
                }
            }
        })?;
    drop(tx);
    let mut last_input = 0;
    let mut pending_resize = None;
    let mut failure = None;
    let mut exit_code = None;
    loop {
        if let Err(message) = flush_pending_resize(&mut pending_resize, &write_tx) {
            failure = Some(message);
            break;
        }
        match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(Message::InputEnded | Message::OutputEnded | Message::Command(Command::Close)) => {
                break;
            }
            Ok(Message::Failed(message)) => {
                failure = Some(message);
                break;
            }
            Ok(Message::Command(Command::Input { id, bytes })) => {
                if id <= last_input || bytes.is_empty() || bytes.len() > MAX_PASTE_BYTES {
                    failure = Some("Invalid terminal input frame.");
                    break;
                }
                if let Err(message) = flush_pending_resize(&mut pending_resize, &write_tx) {
                    failure = Some(message);
                    break;
                }
                last_input = id;
                if write_tx
                    .try_send(PtyOperation::Input { id, bytes })
                    .is_err()
                {
                    failure = Some("Terminal input exceeded its bounded queue.");
                    break;
                }
            }
            Ok(Message::Command(command @ Command::Resize { .. })) => {
                let size = command.size().map_err(io::Error::other)?;
                pending_resize = Some(size);
                if let Err(message) = flush_pending_resize(&mut pending_resize, &write_tx) {
                    failure = Some(message);
                    break;
                }
            }
            Ok(Message::Command(Command::Start { .. })) => {
                failure = Some("The terminal host cannot be started twice.");
                break;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        #[cfg(windows)]
        if let Some(status) = child.child.try_wait()? {
            child.reaped = true;
            exit_code = Some(status.exit_code());
            break;
        }
        #[cfg(unix)]
        if super::ownership::shell_exited(pid as i32)? {
            break;
        }
    }
    closing.store(true, Ordering::Release);
    let cleanup = child.cleanup();
    let code = exit_code.take().unwrap_or(cleanup?);
    // Tell the parent to reap this supervisor and close its Windows Job even if an
    // owned descendant retains a console handle. Its reader continues draining
    // output while late input/resize acknowledgements are suppressed after completion.
    if let Some(message) = failure {
        send_terminal(
            &output,
            &Event::Error {
                message: message.into(),
            },
        )?;
    } else {
        send_terminal(&output, &Event::Exited { code })?;
    }
    drop(write_tx);
    drop(master.lock().unwrap_or_else(|e| e.into_inner()).take());
    // Parent ownership bounds supervisor shutdown. On Windows a sole Job handle also
    // contains descendants which outlive the shell; on Unix cleanup signals its SID groups.
    write_thread
        .join()
        .map_err(|_| io::Error::other("Terminal writer panicked."))?;
    read_thread
        .join()
        .map_err(|_| io::Error::other("Terminal reader panicked."))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shells_start_with_electrons_terminal_environment() {
        let names = |windows, inherited: &[&str]| {
            terminal_environment(windows, |key| inherited.contains(&key))
                .into_iter()
                .map(|(key, _)| key)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(false, &[]), ["TERM", "COLORTERM", "TERM_PROGRAM"]);
        assert_eq!(
            names(true, &[]),
            [
                "TERM",
                "COLORTERM",
                "TERM_PROGRAM",
                "WT_SESSION",
                "WT_PROFILE_ID"
            ]
        );
        // A real Windows Terminal session keeps its own markers.
        assert_eq!(
            names(true, &["WT_SESSION"]),
            ["TERM", "COLORTERM", "TERM_PROGRAM", "WT_PROFILE_ID"]
        );
        assert!(terminal_environment(false, |_| false).contains(&("TERM_PROGRAM", "hs-buddy")));
    }

    #[test]
    fn pty_input_and_resize_operations_emit_ordered_acknowledgements() {
        let mut written = Vec::new();
        let mut events = Vec::new();
        let mut resizes = Vec::new();
        let size = TerminalSize::new(22, 26).unwrap();

        run_pty_operation(
            PtyOperation::Input {
                id: 1,
                bytes: b"python -c 'ok'".to_vec(),
            },
            &mut written,
            |_| {
                resizes.push("unexpected");
                Ok(true)
            },
            |event| {
                events.push(format!("{event:?}"));
                Ok(())
            },
        )
        .unwrap();

        run_pty_operation(
            PtyOperation::Resize(size),
            &mut written,
            |requested| {
                assert_eq!(requested, size);
                resizes.push("resized");
                Ok(true)
            },
            |event| {
                events.push(format!("{event:?}"));
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(written, b"python -c 'ok'");
        assert_eq!(resizes, ["resized"]);
        assert_eq!(events.len(), 2);
        assert!(events[0].starts_with("InputWritten"));
        assert!(events[1].starts_with("Resized"));
    }

    #[test]
    fn event_writer_suppresses_late_acks_while_preserving_trailing_output() {
        let mut sink = EventWriter::new(Vec::new());
        sink.emit(&Event::InputWritten { id: 1, bytes: 4 }).unwrap();
        sink.finish(&Event::Exited { code: 0 }).unwrap();
        sink.emit(&Event::InputWritten { id: 2, bytes: 4 }).unwrap();
        sink.emit(&Event::Resized {
            columns: 80,
            rows: 24,
        })
        .unwrap();
        sink.emit(&Event::Output {
            bytes: b"final line\n".to_vec(),
        })
        .unwrap();

        let mut cursor = io::Cursor::new(sink.writer);
        let mut decoded = Vec::new();
        while let Some(event) = read_frame::<Event>(&mut cursor).unwrap() {
            decoded.push(event);
        }
        assert_eq!(decoded.len(), 3);
        assert!(matches!(
            decoded[0],
            Event::InputWritten { id: 1, bytes: 4 }
        ));
        assert!(matches!(decoded[1], Event::Exited { code: 0 }));
        assert!(matches!(
            &decoded[2],
            Event::Output { bytes } if bytes == b"final line\n"
        ));
    }

    #[test]
    fn pending_resize_coalesces_under_backpressure_and_flushes_when_capacity_frees() {
        let (tx, rx) = mpsc::sync_channel::<PtyOperation>(1);
        tx.try_send(PtyOperation::Input {
            id: 1,
            bytes: b"a".to_vec(),
        })
        .unwrap();

        let first = TerminalSize::new(40, 20).unwrap();
        let latest = TerminalSize::new(22, 26).unwrap();
        let mut pending = Some(first);
        assert_eq!(flush_pending_resize(&mut pending, &tx), Ok(()));
        assert_eq!(pending, Some(first));

        // Coalesce while channel remains full.
        pending = Some(latest);
        assert_eq!(flush_pending_resize(&mut pending, &tx), Ok(()));
        assert_eq!(pending, Some(latest));

        // Once capacity frees, the latest resize flushes without error.
        assert!(matches!(
            rx.recv().unwrap(),
            PtyOperation::Input { id: 1, .. }
        ));
        assert_eq!(flush_pending_resize(&mut pending, &tx), Ok(()));
        assert_eq!(pending, None);
        assert!(matches!(rx.recv().unwrap(), PtyOperation::Resize(size) if size == latest));
    }

    #[test]
    fn stream_permission_failures_are_not_clean_terminal_eof() {
        assert!(!expected_pty_eof(&io::Error::new(
            io::ErrorKind::PermissionDenied,
            "denied"
        )));
        assert!(expected_pty_eof(&io::Error::new(
            io::ErrorKind::BrokenPipe,
            "closed"
        )));
        #[cfg(windows)]
        assert!(!expected_pty_eof(&io::Error::from_raw_os_error(5)));
        #[cfg(unix)]
        assert!(expected_pty_eof(&io::Error::from_raw_os_error(libc::EIO)));
    }
}
