//! The detached host that owns one loop, and the exec process that starts PowerShell.
//!
//! ```text
//! app ──spawn──▶ --ralph-host <run>   no console, own session; outlives the app
//!                 └─▶ --ralph-exec    Job object (Windows) / session leader (Unix)
//!                       └─▶ pwsh -File <script> …  and everything it starts
//! ```
//!
//! The host locks `host.lock` for its lifetime and is the only writer of the run's status.
//! A stop request, or the end of the loop, terminates exactly the exec process's Job or
//! session. If the host itself dies, its Job handle closes (Windows) or the exec process
//! sees its control pipe close and ends its own session (Unix), so no loop runs unwatched.
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::binding::{
    BOUND_HOOKS_PATH_VARIABLE, BOUND_MODE_VARIABLE, BOUND_REPO_ID_VARIABLE, BOUND_REPO_VARIABLE,
    BOUND_UNPUBLISHED_MARKER_VARIABLE, BindingError, BoundPlan, GitHubBinding, IsolatedPaths,
    LOOKUP_DEADLINE, bound_process_environment, git_credential_helper_value,
    isolated_init_commands, resolve_account_token_bounded, resolve_bound_repository_with_token,
    verify_git_version_for_binding,
};
use super::launch::{Plan, Tools};
use super::progress::{Progress, strip_ansi};
use super::store::{
    EXEC_LOCK, HostState, LOCK, OUTPUT, REQUEST, Request, START_GRACE, STARTED, STATUS, STOP,
    Status, now_ms, private_file, write_atomically, write_private,
};

const MAX_START: usize = 1024 * 1024;
/// The generated script PowerShell runs; see [`Plan::launcher`].
const LAUNCHER: &str = "launch.ps1";
const MAX_LINE: usize = 64 * 1024;
const MAX_LOG: u64 = 64 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(100);
const STATUS_INTERVAL: Duration = Duration::from_millis(500);
const CLEANUP: Duration = Duration::from_secs(5);
/// The longest a Git command between cycles may take.
const GIT_LIMIT: Duration = Duration::from_secs(300);
/// Lines read but not yet logged, per process: at most 1024 x 64 KB.
const LINE_QUEUE: usize = 1024;

/// Starts the host for the run in `folder` and returns without waiting for it.
#[cfg(unix)]
pub fn spawn_host(executable: &Path, folder: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(executable);
    command
        .arg("--ralph-host")
        .arg(folder)
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Its own session, so closing the app's terminal or process group leaves it running.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() >= 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        });
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("The loop host could not start: {error}"))?;
    // Reap it whenever it ends; the run's files carry its result.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// `"executable" --ralph-host "folder"`. Neither path can contain a quote on Windows,
/// so only backslashes before the closing quote need doubling.
#[cfg(any(windows, test))]
fn host_command_line(executable: &Path, folder: &Path) -> Result<Vec<u16>, String> {
    let quote = |path: &Path| -> Result<String, String> {
        let text = path
            .to_str()
            .ok_or("The run folder path is not valid Unicode.")?;
        if text.contains('"') || text.contains('\0') {
            return Err("The run folder path is not supported.".into());
        }
        let trailing = text.len() - text.trim_end_matches('\\').len();
        Ok(format!("\"{text}{}\"", "\\".repeat(trailing)))
    };
    let line = format!("{} --ralph-host {}", quote(executable)?, quote(folder)?);
    Ok(line.encode_utf16().chain(Some(0)).collect())
}

/// Starts the host for the run in `folder` and returns without waiting for it.
///
/// `CreateProcessW` without handle inheritance: std's spawn passes on every inheritable
/// handle the app holds, such as pipes from whatever started Buddy, and a host that
/// outlives the app would keep those open.
#[cfg(windows)]
pub fn spawn_host(executable: &Path, folder: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CreateProcessW,
        PROCESS_INFORMATION, STARTUPINFOW,
    };
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };
    let (application, directory) = (wide(executable), wide(folder));
    let mut last = 0;
    // A Job that forbids breaking away refuses the first form; start inside it then.
    for flags in [
        CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB,
        CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP,
    ] {
        let mut line = host_command_line(executable, folder)?;
        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut process = PROCESS_INFORMATION::default();
        let created = unsafe {
            CreateProcessW(
                application.as_ptr(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                flags,
                std::ptr::null(),
                directory.as_ptr(),
                &startup,
                &mut process,
            )
        };
        if created != 0 {
            unsafe {
                CloseHandle(process.hThread);
                CloseHandle(process.hProcess);
            }
            return Ok(());
        }
        last = io::Error::last_os_error().raw_os_error().unwrap_or(0);
        if last != 5 {
            break;
        }
        // Breakaway was refused: the host starts inside the Job Buddy belongs to. Buddy is
        // only a member, so closing Buddy leaves it running; the host says in the run's
        // log if the Job's owner closing would end it.
    }
    Err(format!(
        "The loop host could not start: {}",
        io::Error::from_raw_os_error(last)
    ))
}

/// Logged by a host that runs inside a Job that ends its processes when it closes: the
/// program that started Buddy forbids leaving its Job, so closing that program ends the
/// loop. Closing Buddy alone does not.
#[cfg(windows)]
pub const JOB_WARNING: &str = "[Buddy] Buddy was started inside a Windows Job that ends its processes when it closes, so this loop stops if the program that started Buddy (for example a terminal or an IDE) closes. Closing Buddy alone does not stop it.";

/// Whether the Job this process belongs to ends its processes when its last handle
/// closes. Outside any Job it does not; a Job whose limits cannot be read counts as one
/// that does.
#[cfg(windows)]
fn job_kills_on_close() -> bool {
    use windows_sys::Win32::Foundation::FALSE;
    use windows_sys::Win32::System::JobObjects::{
        IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, QueryInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut in_job = FALSE;
    // SAFETY: the pseudo-handle of this process and a valid out pointer.
    if unsafe { IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &mut in_job) } == 0 {
        return true;
    }
    if in_job == FALSE {
        return false;
    }
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // SAFETY: a null Job handle reads this process's own Job into `info`, sized to match.
    let read = unsafe {
        QueryInformationJobObject(
            std::ptr::null_mut(),
            JobObjectExtendedLimitInformation,
            &mut info as *mut _ as *mut _,
            std::mem::size_of_val(&info) as u32,
            std::ptr::null_mut(),
        )
    };
    read == 0 || info.BasicLimitInformation.LimitFlags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE != 0
}

/// Where `gh` and the Copilot CLI read a token, ahead of their own sign-in.
const TOKEN_VARIABLES: [&str; 2] = ["GH_TOKEN", "GITHUB_TOKEN"];
/// Names the account a run is bound to; the scripts then keep its token.
const ACCOUNT_VARIABLE: &str = "RALPH_GH_ACCOUNT";
/// Every process a run starts carries the run's ID here. On macOS and Linux, cleanup also
/// ends processes that carry it after leaving the run's session.
pub(super) const RUN_VARIABLE: &str = "BUDDY_RALPH_RUN";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Start {
    program: PathBuf,
    arguments: Vec<OsString>,
    directory: PathBuf,
    path: OsString,
    /// Variables added to the inherited (or cleared) environment.
    #[serde(default)]
    environment: Vec<(String, String)>,
    /// Variables removed from the inherited environment before those are added.
    #[serde(default)]
    clear: Vec<String>,
    /// When true, `--ralph-exec` clears the inherited environment completely before adding
    /// `PATH` and `environment`. Used for GitHub-bound runs.
    #[serde(default)]
    clear_env: bool,
    /// The run folder's exec lock, held by the exec process until it ends.
    #[serde(default)]
    lock: Option<PathBuf>,
}

fn send_start(writer: &mut impl Write, start: &Start) -> io::Result<()> {
    let bytes = serde_json::to_vec(start).map_err(io::Error::other)?;
    if bytes.len() > MAX_START {
        return Err(io::Error::other(
            "The loop start request exceeds its limit.",
        ));
    }
    writer.write_all(&(bytes.len() as u32).to_le_bytes())?;
    writer.write_all(&bytes)?;
    writer.flush()
}

fn receive_start(reader: &mut impl Read) -> io::Result<Start> {
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    let size = u32::from_le_bytes(header) as usize;
    if size == 0 || size > MAX_START {
        return Err(io::Error::other("Unsupported loop start packet."));
    }
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes)?;
    let start: Start = serde_json::from_slice(&bytes)
        .map_err(|_| io::Error::other("Unsupported loop start packet."))?;
    if !start.program.is_absolute()
        || !start.directory.is_absolute()
        || start.lock.as_ref().is_some_and(|lock| !lock.is_absolute())
    {
        return Err(io::Error::other("Unsupported loop start packet."));
    }
    Ok(start)
}

/// `--ralph-exec`: reads one start packet, runs it, and returns its exit code.
pub fn run_ralph_exec() -> i32 {
    let mut input = io::stdin();
    let start = match receive_start(&mut input) {
        Ok(start) => start,
        Err(_) => {
            let _ = writeln!(io::stderr(), "[Buddy] The loop start request was invalid.");
            return 125;
        }
    };
    // Held until this process ends, after any cleanup for a dead host: the store reads the
    // run as live while it is held, so its repository stays reserved.
    let held = start.lock.as_ref().map(|path| {
        let file = private_file()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .ok()?;
        crate::file_lock::acquire(&file)
            .ok()
            .filter(|taken| *taken)?;
        Some(file)
    });
    // Without that lock a dead host would free the repository while this process still
    // runs or cleans up, so the loop does not start.
    if let Some(None) = held {
        let _ = writeln!(
            io::stderr(),
            "[Buddy] The run's exec lock could not be taken, so the loop did not start."
        );
        return 125;
    }
    let _held = held.flatten();
    let run = start
        .environment
        .iter()
        .find(|(name, _)| name == RUN_VARIABLE)
        .map(|(_, run)| run.clone());
    parent_death(input, run.clone());
    let mut command = Command::new(&start.program);
    if start.clear_env {
        command.env_clear();
    } else {
        for name in &start.clear {
            command.env_remove(name);
        }
    }
    command
        .args(&start.arguments)
        .current_dir(&start.directory)
        .env("PATH", &start.path)
        .envs(start.environment.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    match command.spawn() {
        Ok(mut child) => {
            let code = child
                .wait()
                .ok()
                .and_then(|status| status.code())
                .unwrap_or(1);
            // Killing the loop for a dead host ends this wait too: let that cleanup
            // finish before this process exits and takes the cleanup thread with it.
            drop(
                PARENT_DEATH
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()),
            );
            // The loop also ends on its own just as a host dies, before the cleanup
            // thread starts, so this process ends what left the session itself. With the
            // host alive, its own cleanup repeats this.
            #[cfg(unix)]
            {
                if let Some(run) = &run {
                    let _ = super::marked::end_marked(run);
                }
            }
            code
        }
        Err(error) => {
            let _ = writeln!(
                io::stderr(),
                "[Buddy] PowerShell could not start ({}): {error}",
                start.program.display()
            );
            127
        }
    }
}

/// Held while the exec process cleans up after its host died; never released, since that
/// cleanup ends with the process.
static PARENT_DEATH: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn parent_death(mut input: io::Stdin, run: Option<String>) {
    std::thread::spawn(move || {
        let mut byte = [0; 1];
        // EOF means the host is gone.
        let _ = input.read(&mut byte);
        let _cleanup = PARENT_DEATH
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        #[cfg(unix)]
        {
            if let Some(run) = &run {
                let _ = super::marked::end_marked(run);
            }
            let _ = crate::terminal::ownership::terminate_own_host_session();
        }
        #[cfg(windows)]
        let _ = run;
        // On Windows the host's Job closes with it and takes this process tree along.
        std::process::exit(125);
    });
}

/// `--ralph-host <run folder>`: owns one run from start to finish.
pub fn run_ralph_host(folder: &Path) -> i32 {
    let Ok(lock) = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(folder.join(LOCK))
    else {
        return 2;
    };
    if !crate::file_lock::acquire(&lock).unwrap_or(false) {
        // Another host owns this run.
        return 3;
    }
    let request = std::fs::read(folder.join(REQUEST))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Request>(&bytes).ok())
        .filter(|request| {
            folder
                .file_name()
                .is_some_and(|name| name == request.id.as_str())
        });
    // Checked while holding the lock, which the store reads as a live host: past the
    // grace period the store already shows this run as Interrupted and may have let
    // another loop start in the same repository, so this host must not start.
    if request.as_ref().is_some_and(|request| {
        now_ms().saturating_sub(request.created_at) >= START_GRACE.as_millis() as i64
    }) {
        return 5;
    }
    if OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(folder.join(STARTED))
        .is_err()
    {
        // This run started before; it is never started again.
        return 4;
    }
    let mut host = Host::new(folder);
    if !host.recorded() {
        // Nothing was started; the run shows as not started and can be retried.
        return 6;
    }
    #[cfg(windows)]
    {
        if job_kills_on_close() {
            host.log.line(JOB_WARNING);
        }
    }
    match request {
        Some(request) => host.run(&request.plan),
        None => host.finish(
            HostState::Failed,
            None,
            Some("The run request could not be read.".into()),
        ),
    }
    drop(lock);
    0
}

struct Log {
    file: Option<BufWriter<File>>,
    written: u64,
    capped: bool,
    pending: bool,
    flushed: Instant,
}

impl Log {
    fn open(path: &Path) -> Self {
        let file = private_file().create(true).append(true).open(path).ok();
        let written = file
            .as_ref()
            .and_then(|file| file.metadata().ok())
            .map_or(0, |meta| meta.len());
        Self {
            file: file.map(BufWriter::new),
            written,
            capped: false,
            pending: false,
            flushed: Instant::now(),
        }
    }

    fn line(&mut self, text: &str) {
        let Some(file) = &mut self.file else {
            return;
        };
        if self.capped {
            return;
        }
        let size = text.len() as u64 + 1;
        if self.written + size > MAX_LOG {
            self.capped = true;
            let _ = writeln!(
                file,
                "[Buddy] Output beyond 64 MB is not saved. The loop keeps running."
            );
            return;
        }
        if writeln!(file, "{text}").is_ok() {
            self.written += size;
            self.pending = true;
        }
        self.tick();
    }

    /// Flushes buffered lines at most every 200 ms, and a quiet loop's last lines too.
    fn tick(&mut self) {
        if self.pending && self.flushed.elapsed() >= Duration::from_millis(200) {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if let Some(file) = &mut self.file {
            let _ = file.flush();
        }
        self.pending = false;
        self.flushed = Instant::now();
    }
}

enum Outcome {
    Exited(i32),
    Stopped,
    Error(String),
}

struct Host {
    folder: PathBuf,
    status: Status,
    log: Log,
    written: Instant,
    dirty: bool,
    /// The last status write failed.
    unsaved: bool,
    /// `GH_TOKEN` for the launch's account, given to the loop and to Git. Never saved.
    credentials: Vec<(String, String)>,
    /// Buddy-owned isolated repository paths for a GitHub-bound run.
    bound_workspace: Option<IsolatedPaths>,
    /// Latest resolved bound repository metadata (updated across repeat-cycle renames).
    bound_plan: Option<BoundPlan>,
    /// Clean allowlisted environment for a GitHub-bound run (kept in memory only).
    bound_env: Vec<(String, String)>,
    /// In-memory bound GitHub token (kept in memory only, never saved).
    bound_token: Option<String>,
    /// The run's ID, which marks every process it starts.
    run: String,
}

impl Host {
    fn new(folder: &Path) -> Self {
        let now = now_ms();
        let mut host = Self {
            folder: folder.to_path_buf(),
            status: Status {
                state: HostState::Running,
                host_pid: std::process::id(),
                cycle: 0,
                progress: Progress::default(),
                exit_code: None,
                error: None,
                started_at: now,
                updated_at: now,
                finished_at: None,
            },
            log: Log::open(&folder.join(OUTPUT)),
            written: Instant::now(),
            dirty: false,
            unsaved: false,
            credentials: vec![],
            bound_workspace: None,
            bound_plan: None,
            bound_env: vec![],
            bound_token: None,
            run: folder
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
        };
        host.write_status();
        host
    }

    /// Whether the first status write succeeded. Without it the run cannot be followed,
    /// so the loop must not start.
    fn recorded(&self) -> bool {
        !self.unsaved
    }

    fn stop_requested(&self) -> bool {
        self.folder.join(STOP).exists()
    }

    /// Saves the status. A failure is logged once; a later success clears it.
    fn write_status(&mut self) -> bool {
        self.status.updated_at = now_ms();
        let saved = serde_json::to_vec_pretty(&self.status)
            .map_err(std::io::Error::other)
            .and_then(|bytes| write_atomically(&self.folder.join(STATUS), &bytes));
        self.written = Instant::now();
        self.dirty = false;
        match saved {
            Ok(()) => {
                self.unsaved = false;
                true
            }
            Err(error) => {
                if !self.unsaved {
                    self.log.line(&format!(
                        "[Buddy] The run's status could not be saved: {error}"
                    ));
                }
                self.unsaved = true;
                false
            }
        }
    }

    fn finish(&mut self, state: HostState, exit_code: Option<i32>, error: Option<String>) {
        match &error {
            Some(error) => self.log.line(&format!("[Buddy] {error}")),
            None if state == HostState::Stopped => self.log.line("[Buddy] Stopped."),
            None => {}
        }
        self.log.flush();
        self.status.state = state;
        self.status.exit_code = exit_code;
        self.status.error = error;
        self.status.finished_at = Some(now_ms());
        for attempt in 0..5 {
            if self.write_status() {
                break;
            }
            if attempt < 4 {
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }

    fn run(&mut self, plan: &Plan) {
        if let Some(bound) = &plan.bound {
            match self.prepare_bound_run(plan, bound) {
                Outcome::Exited(_) => {}
                Outcome::Stopped => return self.finish(HostState::Stopped, None, None),
                Outcome::Error(error) => return self.finish(HostState::Failed, None, Some(error)),
            }
        } else {
            match self.sign_in(plan) {
                Outcome::Exited(_) => {}
                Outcome::Stopped => return self.finish(HostState::Stopped, None, None),
                Outcome::Error(error) => return self.finish(HostState::Failed, None, Some(error)),
            }
        }
        let cycles = plan.cycles.max(1);
        for cycle in 1..=cycles {
            if self.stop_requested() {
                return self.finish(HostState::Stopped, None, None);
            }
            if cycle > 1 {
                let refreshed = if let Some(bound) = &plan.bound {
                    self.refresh_bound(plan, bound)
                } else {
                    self.refresh(plan)
                };
                match refreshed {
                    Outcome::Exited(_) => {}
                    Outcome::Stopped => return self.finish(HostState::Stopped, None, None),
                    Outcome::Error(error) => {
                        return self.finish(HostState::Failed, None, Some(error));
                    }
                }
            }
            if cycle > 1 {
                self.status.progress.next_cycle();
            }
            self.status.cycle = cycle;
            if cycles > 1 {
                self.log
                    .line(&format!("[Buddy] Cycle {cycle} of {cycles} started."));
            }
            self.write_status();
            match self.cycle(plan) {
                Outcome::Exited(0) => {}
                Outcome::Exited(code) => {
                    return self.finish(
                        HostState::Failed,
                        Some(code),
                        Some(format!("The loop exited with code {code}.")),
                    );
                }
                Outcome::Stopped => return self.finish(HostState::Stopped, None, None),
                Outcome::Error(error) => return self.finish(HostState::Failed, None, Some(error)),
            }
        }
        self.finish(HostState::Completed, Some(0), None)
    }

    /// Authenticates and prepares an independent Buddy-owned repository inside the run
    /// folder for a GitHub-bound run. Never reads or uses the user checkout's remotes,
    /// SSH config, or Git config.
    fn prepare_bound_run(&mut self, plan: &Plan, bound: &BoundPlan) -> Outcome {
        let deadline = Instant::now() + LOOKUP_DEADLINE;
        let tools = Tools {
            pwsh: plan.program.clone(),
            git: plan.git.clone(),
            gh: plan.gh.clone(),
            path: plan.path.clone(),
        };
        if let Err(error) = verify_git_version_for_binding(&tools, deadline) {
            return Outcome::Error(error.to_string());
        }
        // Private credential capture: never passes through log redaction, so an inherited
        // GH_TOKEN matching the account's stored token cannot corrupt authentication.
        let token = match resolve_account_token_bounded(
            &plan.gh,
            &plan.path,
            plan.account.as_deref(),
            deadline,
        ) {
            Ok(token) => token,
            Err(error) => return Outcome::Error(error.to_string()),
        };
        self.credentials = TOKEN_VARIABLES
            .map(|name| (name.to_owned(), token.clone()))
            .to_vec();
        let remote_url = match bound.https_url() {
            Ok(url) => url,
            Err(error) => return Outcome::Error(error.to_string()),
        };
        let executable = match std::env::current_exe() {
            Ok(path) => path,
            Err(_) => return Outcome::Error(BindingError::WorkspaceFailed.to_string()),
        };
        let helper = match git_credential_helper_value(&executable) {
            Ok(helper) => helper,
            Err(error) => return Outcome::Error(error.to_string()),
        };
        let paths = IsolatedPaths::in_run_folder(&self.folder);
        if let Err(error) = paths.create() {
            return Outcome::Error(error.to_string());
        }
        let bound_env = bound_process_environment(bound, &paths, plan.account.as_deref(), &token);
        self.log.line(&format!(
            "[Buddy] Preparing isolated workspace for {}.",
            bound.canonical_slug
        ));
        for args in isolated_init_commands(&paths, bound, &remote_url, Some(&helper)) {
            let step = Start {
                program: plan.git.clone(),
                arguments: args,
                directory: self.folder.clone(),
                path: plan.path.clone(),
                environment: bound_env.clone(),
                clear: vec![],
                clear_env: true,
                lock: None,
            };
            match self.supervise(&step, Sink::Capture, Some(GIT_LIMIT)).0 {
                Outcome::Exited(0) => {}
                Outcome::Exited(_) => {
                    return Outcome::Error(BindingError::WorkspaceFailed.to_string());
                }
                other => return other,
            }
        }
        if let Some(account) = &plan.account {
            self.log
                .line(&format!("[Buddy] GitHub operations run as {account}."));
        }
        self.bound_token = Some(token);
        self.bound_plan = Some(bound.clone());
        self.bound_env = bound_env;
        self.bound_workspace = Some(paths);
        Outcome::Exited(0)
    }

    /// Re-verifies the bound repository by immutable ID and updates the Buddy-owned
    /// isolated repository between repeat cycles using controlled HTTPS and clean env.
    fn refresh_bound(&mut self, plan: &Plan, bound: &BoundPlan) -> Outcome {
        let Some(paths) = self.bound_workspace.clone() else {
            return Outcome::Error(BindingError::RefreshFailed.to_string());
        };
        let mut current = self.bound_plan.clone().unwrap_or_else(|| bound.clone());
        let tools = Tools {
            pwsh: plan.program.clone(),
            git: plan.git.clone(),
            gh: plan.gh.clone(),
            path: plan.path.clone(),
        };
        let lookup = match GitHubBinding::new(current.repository_id, current.canonical_slug.clone())
        {
            Ok(binding) => resolve_bound_repository_with_token(
                &tools,
                &binding,
                plan.account.as_deref(),
                Instant::now() + LOOKUP_DEADLINE,
            ),
            Err(error) => Err(error),
        };
        let (resolved, fresh_token) = match lookup {
            Ok(pair) => pair,
            Err(error) => return Outcome::Error(error.to_string()),
        };
        let slug_changed = !resolved
            .canonical_slug
            .eq_ignore_ascii_case(&current.canonical_slug);
        current.canonical_slug = resolved.canonical_slug;
        current.default_branch = resolved.default_branch;
        let remote_url = match current.https_url() {
            Ok(url) => url,
            Err(error) => return Outcome::Error(error.to_string()),
        };
        // Update stored credentials, redaction set, and bound env with the refreshed token.
        self.credentials = TOKEN_VARIABLES
            .map(|name| (name.to_owned(), fresh_token.clone()))
            .to_vec();
        self.bound_token = Some(fresh_token.clone());
        self.bound_env =
            bound_process_environment(&current, &paths, plan.account.as_deref(), &fresh_token);
        self.bound_plan = Some(current.clone());
        let mut steps: Vec<Vec<OsString>> = Vec::new();
        if slug_changed {
            steps.push(vec![
                "remote".into(),
                "set-url".into(),
                "origin".into(),
                remote_url.into(),
            ]);
        }
        self.log.line(&format!(
            "[Buddy] Updating isolated workspace from origin/{} before the next cycle.",
            current.default_branch
        ));
        steps.extend([
            vec![
                "fetch".into(),
                "-q".into(),
                "--no-tags".into(),
                "origin".into(),
                format!(
                    "+refs/heads/{0}:refs/remotes/origin/{0}",
                    current.default_branch
                )
                .into(),
            ],
            vec![
                "checkout".into(),
                "-q".into(),
                current.default_branch.clone().into(),
            ],
            vec![
                "merge".into(),
                "-q".into(),
                "--ff-only".into(),
                format!("origin/{}", current.default_branch).into(),
            ],
        ]);
        for args in steps {
            let step = Start {
                program: plan.git.clone(),
                arguments: args,
                directory: paths.repo.clone(),
                path: plan.path.clone(),
                environment: self.bound_env.clone(),
                clear: vec![],
                clear_env: true,
                lock: None,
            };
            match self.supervise(&step, Sink::Capture, Some(GIT_LIMIT)).0 {
                Outcome::Exited(0) => {}
                Outcome::Exited(_) => {
                    return Outcome::Error(BindingError::RefreshFailed.to_string());
                }
                other => return other,
            }
        }
        Outcome::Exited(0)
    }

    /// For a launch that names a GitHub account, reads that account's token from `gh` so
    /// the loop's `gh`, Git and Copilot CLI work as it rather than as gh's active account.
    /// The token stays in memory: it reaches the loop only through its start packet.
    fn sign_in(&mut self, plan: &Plan) -> Outcome {
        let Some(account) = &plan.account else {
            return Outcome::Exited(0);
        };
        let start = Start {
            program: plan.gh.clone(),
            arguments: [
                "auth",
                "token",
                "--hostname",
                "github.com",
                "--user",
                account,
            ]
            .map(OsString::from)
            .to_vec(),
            directory: plan.directory.clone(),
            path: plan.path.clone(),
            environment: vec![("GH_PROMPT_DISABLED".into(), "1".into())],
            // An inherited token would be printed instead of the account's own.
            clear: TOKEN_VARIABLES.map(String::from).to_vec(),
            clear_env: false,
            lock: None,
        };
        let (outcome, lines) = self.supervise(&start, Sink::Capture, Some(GIT_LIMIT));
        match (outcome, lines.first()) {
            (Outcome::Exited(0), Some(token)) if !token.is_empty() => {
                self.credentials = TOKEN_VARIABLES
                    .map(|name| (name.to_owned(), token.clone()))
                    .to_vec();
                // The scripts keep this account instead of switching to the repository
                // owner's gh login.
                self.credentials
                    .push((ACCOUNT_VARIABLE.into(), account.clone()));
                self.log
                    .line(&format!("[Buddy] GitHub operations run as {account}."));
                Outcome::Exited(0)
            }
            (Outcome::Exited(_), _) => Outcome::Error(format!(
                "gh has no login for {account}, so the loop did not start. Add it with gh auth login, then retry."
            )),
            (other, _) => other,
        }
    }

    /// Before another cycle, fast-forward the repository's checked-out branch from its
    /// upstream, as `ralph-repeat.ps1` did, so the next cycle starts from merged work.
    /// Unlike that wrapper, the checkout is never switched to another branch. Git runs as
    /// an owned process like the loop: Stop ends it, and it dies with the host.
    fn refresh(&mut self, plan: &Plan) -> Outcome {
        let (upstream, lines) = self.supervise(
            &git_start(
                plan,
                &["rev-parse", "--abbrev-ref", "@{upstream}"],
                &self.credentials,
            ),
            Sink::Capture,
            Some(GIT_LIMIT),
        );
        match upstream {
            Outcome::Exited(0) => {}
            // Launch required an upstream for repeat cycles; without it the next cycle
            // would not build on the merged work.
            Outcome::Exited(_) => {
                return Outcome::Error(
                    "The checked-out branch no longer tracks an upstream, so the next cycle cannot start from the merged work. Set its upstream, then retry.".into(),
                );
            }
            other => return other,
        }
        let name = lines
            .first()
            .map_or("its upstream", String::as_str)
            .to_owned();
        // The checkout must still be the branch and upstream Launch validated, or the
        // pull below would bring in another branch instead of the merged work.
        if let Some(base) = &plan.base {
            let (head, branch) = self.supervise(
                &git_start(plan, &["symbolic-ref", "-q", "HEAD"], &self.credentials),
                Sink::Capture,
                Some(GIT_LIMIT),
            );
            match head {
                Outcome::Exited(_) => {}
                other => return other,
            }
            let branch = branch.first().cloned().unwrap_or_default();
            if branch != base.branch || name != base.upstream {
                let now = if branch.is_empty() {
                    "a detached HEAD".to_owned()
                } else {
                    format!(
                        "{} tracking {name}",
                        branch.trim_start_matches("refs/heads/")
                    )
                };
                return Outcome::Error(format!(
                    "The checkout changed since launch: it was {} tracking {}, and is now {now}. The next cycle would not build on the merged work, so the loop stopped. Check out the original branch, then retry.",
                    base.branch.trim_start_matches("refs/heads/"),
                    base.upstream
                ));
            }
        }
        self.log.line(&format!(
            "[Buddy] Fast-forwarding from {name} before the next cycle."
        ));
        let pull = git_start(plan, &["pull", "--ff-only"], &self.credentials);
        match self.supervise(&pull, Sink::Git, Some(GIT_LIMIT)).0 {
            Outcome::Exited(0) => Outcome::Exited(0),
            Outcome::Exited(_) => Outcome::Error(
                "The repository could not be fast-forwarded before the next cycle, so the loop stopped. Update the checkout, then retry.".into(),
            ),
            other => other,
        }
    }

    fn output(&mut self, sink: Sink, error: bool, bytes: &[u8], captured: &mut Vec<String>) {
        // The token was already redacted where the stream was split into lines.
        let line = strip_ansi(&String::from_utf8_lossy(bytes));
        if line.trim().is_empty() {
            return;
        }
        match sink {
            Sink::Loop => {
                if !error && self.status.progress.observe(&line) {
                    self.dirty = true;
                }
                if error {
                    self.log.line(&format!("[stderr] {line}"));
                } else {
                    self.log.line(&line);
                }
            }
            Sink::Git => self.log.line(&format!("[git] {line}")),
            Sink::Capture if !error => captured.push(line.trim().to_owned()),
            Sink::Capture => {}
        }
    }

    fn cycle(&mut self, plan: &Plan) -> Outcome {
        let launcher = self.folder.join(LAUNCHER);
        if let Err(error) = write_private(&launcher, plan.launcher().as_bytes()) {
            return Outcome::Error(format!("The loop launcher could not be written: {error}"));
        }
        let start = if let Some(paths) = &self.bound_workspace {
            Start {
                program: plan.program.clone(),
                arguments: plan.command_line(&launcher),
                directory: paths.repo.clone(),
                path: plan.path.clone(),
                environment: self.bound_env.clone(),
                clear: vec![],
                clear_env: true,
                lock: None,
            }
        } else {
            Start {
                program: plan.program.clone(),
                arguments: plan.command_line(&launcher),
                directory: plan.directory.clone(),
                path: plan.path.clone(),
                environment: self.credentials.clone(),
                // Only the host binds a run to an account or to bound repository mode.
                clear: vec![
                    ACCOUNT_VARIABLE.into(),
                    BOUND_MODE_VARIABLE.into(),
                    BOUND_REPO_ID_VARIABLE.into(),
                    BOUND_REPO_VARIABLE.into(),
                    BOUND_HOOKS_PATH_VARIABLE.into(),
                    BOUND_UNPUBLISHED_MARKER_VARIABLE.into(),
                ],
                clear_env: false,
                lock: None,
            }
        };
        self.supervise(&start, Sink::Loop, None).0
    }

    /// Runs `start` as an owned process tree until it exits, Stop is requested or `limit`
    /// passes, reading both streams the whole time. Whatever is left of the tree is then
    /// terminated; a termination that cannot be confirmed fails the run, since its
    /// processes could still be changing the repository.
    fn supervise(
        &mut self,
        start: &Start,
        sink: Sink,
        limit: Option<Duration>,
    ) -> (Outcome, Vec<String>) {
        let mut captured = vec![];
        let mut start = start.clone();
        start
            .environment
            .push((RUN_VARIABLE.into(), self.run.clone()));
        start.lock = Some(self.folder.join(EXEC_LOCK));
        let start = &start;
        let mut owned = match Owned::spawn(self.run.clone()) {
            Ok(owned) => owned,
            Err(error) => return (Outcome::Error(error), captured),
        };
        // Bounded: a process that writes faster than the log keeps up waits on its pipe
        // instead of growing this queue; Stop is still checked on the poll clock.
        let (sender, receiver) = mpsc::sync_channel(LINE_QUEUE);
        // The account's token is in the loop's environment; a loop that prints it must not
        // put it in the log, which is kept on disk and shown in the app.
        // Sink::Capture never writes to disk or logs, so skip redacting it (otherwise an
        // inherited GH_TOKEN matching the selected account's token corrupts sign_in).
        let secrets = if sink == Sink::Capture {
            vec![]
        } else {
            secrets(&self.credentials, |name| std::env::var(name).ok())
        };
        if let Some(stdout) = owned.child.stdout.take() {
            read_lines(Box::new(stdout), false, sender.clone(), secrets.clone());
        }
        if let Some(stderr) = owned.child.stderr.take() {
            read_lines(Box::new(stderr), true, sender, secrets);
        }
        if owned
            .input
            .as_mut()
            .is_none_or(|input| send_start(input, start).is_err())
        {
            let _ = owned.cleanup();
            return (
                Outcome::Error("The process could not be started.".into()),
                captured,
            );
        }
        let began = Instant::now();
        let mut stopped = false;
        let mut timed_out = false;
        let mut checked = Instant::now();
        let exited = loop {
            match receiver.recv_timeout(POLL) {
                Ok((error, line)) => self.output(sink, error, &line, &mut captured),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                // Both streams closed; the process may still be running.
                Err(mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(POLL),
            }
            self.log.tick();
            if self.dirty && self.written.elapsed() >= STATUS_INTERVAL {
                self.write_status();
            }
            // Checked on a clock, so steady output cannot delay a stop.
            if checked.elapsed() < POLL {
                continue;
            }
            checked = Instant::now();
            if self.stop_requested() {
                stopped = true;
                break Ok(None);
            }
            if limit.is_some_and(|limit| began.elapsed() >= limit) {
                timed_out = true;
                break Ok(None);
            }
            match owned.exited() {
                Ok(Some(code)) => break Ok(code),
                Ok(None) => {}
                Err(error) => break Err(error),
            }
        };
        let cleaned = owned.cleanup();
        // Writers are gone once the process tree is; drain what they left.
        let deadline = Instant::now() + CLEANUP;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match receiver.recv_timeout(left) {
                Ok((error, line)) => self.output(sink, error, &line, &mut captured),
                Err(_) => break,
            }
        }
        if self.dirty {
            self.write_status();
        }
        let outcome = match (stopped, timed_out, exited, cleaned) {
            (_, _, _, Err(error)) => Outcome::Error(format!(
                "The loop's processes could not be confirmed stopped ({error}). Check for leftover processes before retrying."
            )),
            (true, _, _, _) => Outcome::Stopped,
            (_, true, _, _) => Outcome::Error("Git did not finish within five minutes.".into()),
            (_, _, Err(_), _) => {
                Outcome::Error("The loop's process status could not be confirmed.".into())
            }
            (_, _, Ok(Some(code)), _) => Outcome::Exited(code),
            (_, _, Ok(None), Ok(Some(code))) => Outcome::Exited(code),
            (_, _, Ok(None), _) => Outcome::Error("The loop ended without an exit code.".into()),
        };
        (outcome, captured)
    }
}

/// Where an owned process's output goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sink {
    /// The loop: progress is parsed and every line is logged.
    Loop,
    /// Git while refreshing: logged with a `[git]` prefix.
    Git,
    /// Stdout is returned to the caller and not logged.
    Capture,
}

/// Git in the repository, never prompting for credentials. With the launch's account,
/// gh's credential helper answers for that account.
fn git_start(plan: &Plan, arguments: &[&str], credentials: &[(String, String)]) -> Start {
    let mut environment = vec![("GIT_TERMINAL_PROMPT".into(), "0".into())];
    environment.extend_from_slice(credentials);
    Start {
        program: plan.git.clone(),
        arguments: arguments.iter().map(OsString::from).collect(),
        directory: plan.directory.clone(),
        path: plan.path.clone(),
        environment,
        clear: vec![],
        clear_env: false,
        lock: None,
    }
}

/// Splits a stream at `\n` or a bare `\r`, in pieces of at most [`MAX_LINE`] bytes.
/// Every token the loop's environment can hold: the launch account's, and any GitHub or
/// Copilot token the host inherited (a loop started from New loop runs with those).
/// Values shorter than 8 bytes are no tokens and would blank out ordinary output.
fn secrets(
    credentials: &[(String, String)],
    inherited: impl Fn(&str) -> Option<String>,
) -> Vec<Vec<u8>> {
    let mut found = credentials
        .iter()
        .filter(|(name, _)| TOKEN_VARIABLES.contains(&name.as_str()))
        .map(|(_, value)| value.clone().into_bytes())
        .collect::<Vec<_>>();
    for name in TOKEN_VARIABLES.into_iter().chain(["COPILOT_GITHUB_TOKEN"]) {
        if let Some(value) = inherited(name) {
            found.push(value.into_bytes());
        }
    }
    found.retain(|secret| secret.len() >= 8);
    found.sort();
    found.dedup();
    found
}

/// Replaces every `secret` in `line` with [`REDACTED`].
fn redact(line: &mut Vec<u8>, secret: &[u8]) {
    if secret.is_empty() || line.len() < secret.len() {
        return;
    }
    let mut out = Vec::with_capacity(line.len());
    let mut at = 0;
    while at < line.len() {
        if line[at..].starts_with(secret) {
            out.extend_from_slice(REDACTED);
            at += secret.len();
        } else {
            out.push(line[at]);
            at += 1;
        }
    }
    *line = out;
}

const REDACTED: &[u8] = b"[token redacted]";

/// Splits a stream into lines and sends them. Every one of `secrets` (see [`secrets`]) is
/// replaced before anything is sent. A line longer than [`MAX_LINE`] goes in pieces, and
/// each piece keeps back its last bytes (one fewer than the longest secret) for the next
/// one, so a token is never cut in two where a piece ends.
fn read_lines(
    mut reader: Box<dyn Read + Send>,
    error: bool,
    sender: mpsc::SyncSender<(bool, Vec<u8>)>,
    secrets: Vec<Vec<u8>>,
) {
    std::thread::spawn(move || {
        let keep = secrets
            .iter()
            .map(|secret| secret.len().saturating_sub(1))
            .max()
            .unwrap_or(0);
        let redact_all = |line: &mut Vec<u8>| {
            for secret in &secrets {
                redact(line, secret);
            }
        };
        let send = |mut line: Vec<u8>| {
            redact_all(&mut line);
            sender.send((error, line)).is_ok()
        };
        let mut buffer = [0; 8192];
        let mut line = Vec::new();
        loop {
            let count = match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            for &byte in &buffer[..count] {
                if byte == b'\n' || byte == b'\r' {
                    if !send(std::mem::take(&mut line)) {
                        return;
                    }
                } else {
                    line.push(byte);
                    if line.len() >= MAX_LINE + keep {
                        // Whole tokens in the piece are replaced first; the kept tail
                        // holds any token that starts in it and finishes later.
                        redact_all(&mut line);
                        if line.len() >= MAX_LINE + keep {
                            let tail = line.split_off(line.len() - keep);
                            if !send(std::mem::replace(&mut line, tail)) {
                                return;
                            }
                        }
                    }
                }
            }
        }
        if !line.is_empty() {
            let _ = send(line);
        }
    });
}

/// The exec process and everything it starts.
struct Owned {
    child: Child,
    input: Option<std::process::ChildStdin>,
    #[cfg(windows)]
    job: Option<crate::terminal::ownership::HostJob>,
    reaped: Option<Option<i32>>,
    /// The run ID its processes carry in [`RUN_VARIABLE`]. Windows needs none: the Job
    /// holds every descendant.
    #[cfg(unix)]
    run: String,
}

impl Owned {
    fn spawn(run: String) -> Result<Self, String> {
        #[cfg(windows)]
        let _ = run;
        let executable = std::env::current_exe()
            .map_err(|_| "The loop host executable is unavailable.".to_string())?;
        let mut command = Command::new(executable);
        command
            .arg("--ralph-exec")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() >= 0 {
                        Ok(())
                    } else {
                        Err(io::Error::last_os_error())
                    }
                });
            }
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("The loop process could not start: {error}"))?;
        let input = child.stdin.take();
        // The exec process waits for its start packet, so it has started nothing yet.
        #[cfg(windows)]
        let job = match crate::terminal::ownership::HostJob::assign(&child) {
            Ok(job) => Some(job),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("The loop's process ownership could not be established.".into());
            }
        };
        Ok(Self {
            child,
            input,
            #[cfg(windows)]
            job,
            reaped: None,
            #[cfg(unix)]
            run,
        })
    }

    /// `Some(code)` once the exec process has ended, without releasing its identity on Unix.
    fn exited(&mut self) -> io::Result<Option<Option<i32>>> {
        #[cfg(unix)]
        {
            if crate::terminal::ownership::shell_exited(self.child.id() as i32)? {
                Ok(Some(None))
            } else {
                Ok(None)
            }
        }
        #[cfg(windows)]
        {
            Ok(self.child.try_wait()?.map(|status| {
                self.reaped = Some(status.code());
                status.code()
            }))
        }
    }

    /// Terminates whatever is left of the owned tree, then reaps the exec process.
    fn cleanup(&mut self) -> io::Result<Option<i32>> {
        #[cfg(windows)]
        let cleanup = match &self.job {
            Some(job) => job.terminate_and_wait(CLEANUP),
            None => self.child.kill(),
        };
        #[cfg(unix)]
        let cleanup = if self.reaped.is_none() {
            crate::terminal::ownership::signal_shell_session(self.child.id() as i32, libc::SIGKILL)
        } else {
            Ok(())
        }
        // Then whatever left the session: a daemon's `setsid` takes it out of reach of
        // the session signal, but not of the run's marker.
        .and_then(|()| super::marked::end_marked(&self.run));
        self.input.take();
        let code = match self.reaped {
            Some(code) => code,
            None => {
                let _ = self.child.kill();
                let code = self.child.wait()?.code();
                self.reaped = Some(code);
                code
            }
        };
        cleanup?;
        Ok(code)
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        if self.reaped.is_none() {
            let _ = self.cleanup();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_packets_round_trip_and_reject_relative_or_oversized_input() {
        let directory = std::env::temp_dir().join("ralph repo 界");
        let start = Start {
            program: std::env::temp_dir().join("pwsh"),
            arguments: vec!["-File".into(), "a b.ps1".into()],
            directory,
            path: "x".into(),
            environment: vec![("GIT_TERMINAL_PROMPT".into(), "0".into())],
            clear: vec!["GH_TOKEN".into()],
            clear_env: false,
            lock: Some(std::env::temp_dir().join("exec.lock")),
        };
        let mut bytes = vec![];
        send_start(&mut bytes, &start).unwrap();
        assert_eq!(receive_start(&mut bytes.as_slice()).unwrap(), start);
        let relative = Start {
            program: "pwsh".into(),
            ..start
        };
        let mut bytes = vec![];
        send_start(&mut bytes, &relative).unwrap();
        assert!(receive_start(&mut bytes.as_slice()).is_err());
        assert!(receive_start(&mut ((MAX_START as u32 + 1).to_le_bytes()).as_slice()).is_err());
        assert!(receive_start(&mut [0u8, 0, 0, 0].as_slice()).is_err());
    }

    #[test]
    fn host_command_lines_quote_paths_with_spaces() {
        let line = host_command_line(
            Path::new(r"C:\Program Files\Buddy\buddy.exe"),
            Path::new(r"C:\Users\Me\runs\a b\"),
        )
        .unwrap();
        assert_eq!(
            String::from_utf16(&line[..line.len() - 1]).unwrap(),
            r#""C:\Program Files\Buddy\buddy.exe" --ralph-host "C:\Users\Me\runs\a b\\""#
        );
        assert!(host_command_line(Path::new("a\"b"), Path::new("c")).is_err());
    }

    #[test]
    fn lines_split_at_either_line_ending_and_long_lines_in_pieces() {
        let (sender, receiver) = mpsc::sync_channel(LINE_QUEUE);
        let mut input = b"one\r\ntwo\rthree\n".to_vec();
        input.extend(vec![b'x'; MAX_LINE + 3]);
        read_lines(Box::new(std::io::Cursor::new(input)), true, sender, vec![]);
        let lines = receiver
            .iter()
            .map(|(error, line)| {
                assert!(error);
                line
            })
            .collect::<Vec<_>>();
        assert_eq!(
            lines.iter().map(Vec::len).collect::<Vec<_>>(),
            [3, 0, 3, 5, MAX_LINE, 3]
        );
        assert_eq!(lines[0], b"one");
    }

    #[test]
    fn inherited_tokens_are_redacted_too() {
        let credentials = vec![
            ("GH_TOKEN".to_owned(), "gho_account_token".to_owned()),
            ("GITHUB_TOKEN".to_owned(), "gho_account_token".to_owned()),
            (ACCOUNT_VARIABLE.to_owned(), "octo".to_owned()),
        ];
        let inherited = |name: &str| match name {
            "GITHUB_TOKEN" => Some("ghp_inherited_token".to_owned()),
            "COPILOT_GITHUB_TOKEN" => Some("short".to_owned()),
            _ => None,
        };
        assert_eq!(
            secrets(&credentials, inherited),
            [
                b"gho_account_token".to_vec(),
                b"ghp_inherited_token".to_vec()
            ]
        );
        // A loop from New loop: no account, but the inherited token is still covered.
        assert_eq!(
            secrets(&[], |name| (name == "GH_TOKEN")
                .then(|| "gho_from_buddy_env".to_owned())),
            [b"gho_from_buddy_env".to_vec()]
        );
    }

    #[test]
    fn a_token_across_a_long_lines_split_is_still_redacted() {
        let token = b"gho_SECRETSECRETSECRETSECRETSECRET123456".to_vec();
        let has =
            |haystack: &[u8], needle: &[u8]| haystack.windows(needle.len()).any(|w| w == needle);
        for offset in [
            MAX_LINE - 20,
            MAX_LINE - 1,
            MAX_LINE,
            MAX_LINE + 7,
            2 * MAX_LINE - 3,
        ] {
            let mut input = vec![b'x'; offset];
            input.extend_from_slice(&token);
            input.extend(vec![b'y'; MAX_LINE]);
            input.push(b'\n');
            let (sender, receiver) = mpsc::sync_channel(LINE_QUEUE);
            read_lines(
                Box::new(std::io::Cursor::new(input)),
                false,
                sender,
                vec![token.clone()],
            );
            let pieces = receiver.iter().map(|(_, line)| line).collect::<Vec<_>>();
            assert!(pieces.len() > 1, "a long line goes in pieces");
            // No piece holds any part of the token, and nothing else was lost.
            for piece in &pieces {
                assert!(!has(piece, b"SECRET"), "token fragment at offset {offset}");
            }
            let joined = pieces.concat();
            assert!(has(&joined, REDACTED), "offset {offset}");
            assert_eq!(joined.len(), offset + REDACTED.len() + MAX_LINE);
        }
    }

    #[test]
    fn the_log_stops_at_its_limit_with_one_note() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(OUTPUT);
        let mut log = Log::open(&path);
        log.written = MAX_LOG - 4;
        log.line("abc");
        log.line("more text");
        log.line("ignored");
        log.flush();
        assert_eq!(
            std::fs::read_to_string(&path)
                .unwrap()
                .replace("\r\n", "\n"),
            "abc\n[Buddy] Output beyond 64 MB is not saved. The loop keeps running.\n"
        );
    }

    #[test]
    fn a_host_never_starts_a_run_twice_or_while_another_host_holds_it() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join(STARTED), b"").unwrap();
        assert_eq!(run_ralph_host(folder.path()), 4);
        assert!(!folder.path().join(STATUS).exists());
        let other = tempfile::tempdir().unwrap();
        let holder = File::create(other.path().join(LOCK)).unwrap();
        holder.lock().unwrap();
        assert_eq!(run_ralph_host(other.path()), 3);
        assert!(!other.path().join(STARTED).exists());
    }

    #[test]
    fn a_run_whose_status_cannot_be_saved_never_starts() {
        let folder = tempfile::tempdir().unwrap();
        // A folder where the status file belongs makes every status write fail.
        std::fs::create_dir(folder.path().join(STATUS)).unwrap();
        assert_eq!(run_ralph_host(folder.path()), 6);
        assert!(folder.path().join(STATUS).is_dir());
        let log = std::fs::read_to_string(folder.path().join(OUTPUT)).unwrap();
        assert!(
            log.contains("[Buddy] The run's status could not be saved"),
            "{log}"
        );
    }

    #[test]
    fn an_unreadable_request_is_recorded_as_failed() {
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(run_ralph_host(folder.path()), 0);
        let status: Status =
            serde_json::from_slice(&std::fs::read(folder.path().join(STATUS)).unwrap()).unwrap();
        assert_eq!(status.state, HostState::Failed);
        assert_eq!(
            status.error.as_deref(),
            Some("The run request could not be read.")
        );
        assert!(!super::super::store::locked(&folder.path().join(LOCK)));
    }
}
