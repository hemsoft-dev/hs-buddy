//! Shared low-level filesystem safety for native disk caches.
//!
//! Every cache lives in [`cache_dir`] (never beside `config.json`), reads only
//! regular non-symlink files within a caller-supplied byte limit, writes
//! exclusively-created `0600` staging files with `sync_all` + atomic rename,
//! and refuses to touch symlinks, directories, or FIFOs.

use std::fs::{File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use crate::config::ConfigError;

/// An isolated cache directory (smoke runs and tests), read like `BUDDY_CONFIG_PATH`.
pub const CACHE_DIR_ENV: &str = "BUDDY_CACHE_DIR";
/// The app's folder under the platform cache root, matching `config_path`.
const APP_DIR: &str = "Buddy";

/// Fixture markers that disable real-profile disk caching unless `BUDDY_CACHE_DIR`
/// is explicitly supplied.
const FIXTURE_ENVS: [&str; 4] = [
    "BUDDY_SETTINGS_FIXTURE",
    "BUDDY_GITHUB_FIXTURE",
    "BUDDY_COPILOT_FIXTURE",
    "BUDDY_GITHUB_FIXTURE_URL",
];

#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error("the cache path is not a regular file, so it was left alone")]
    NotRegular,
    #[error(transparent)]
    Write(#[from] ConfigError),
}

/// Whether any qualification fixture marker is active in the process environment.
pub fn is_fixture_environment() -> bool {
    FIXTURE_ENVS
        .iter()
        .any(|name| std::env::var_os(name).is_some())
}

/// The app's cache directory: `BUDDY_CACHE_DIR`, else `Buddy` under
/// `%LOCALAPPDATA%` (Windows), `~/Library/Caches` (macOS), or an absolute
/// `$XDG_CACHE_HOME` or `~/.cache` (elsewhere).
pub fn cache_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(CACHE_DIR_ENV) {
        let dir = PathBuf::from(dir);
        return Some(std::path::absolute(&dir).unwrap_or(dir));
    }
    Some(platform_cache_root()?.join(APP_DIR))
}

fn platform_cache_root() -> Option<PathBuf> {
    if cfg!(target_os = "windows") {
        return std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    }
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    if cfg!(target_os = "macos") {
        return Some(home()?.join("Library").join("Caches"));
    }
    // The XDG spec says to ignore a relative value.
    match std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from) {
        Some(xdg) if xdg.is_absolute() => Some(xdg),
        _ => Some(home()?.join(".cache")),
    }
}

/// `file_name` in `dir`, or `None` when the settings file `config` lies
/// inside `dir`, so nothing is cached, or `dir` cannot be created.
pub fn path_in(dir: &Path, file_name: &str, config: Option<&Path>) -> Option<PathBuf> {
    std::fs::create_dir_all(dir).ok()?;
    let dir_real = dir.canonicalize().ok()?;
    let inside = config.is_some_and(|config| {
        config.starts_with(dir)
            || config
                .parent()
                .is_some_and(|folder| resolved(folder).starts_with(&dir_real))
            || config
                .canonicalize()
                .is_ok_and(|file| file.starts_with(&dir_real))
    });
    (!inside).then(|| dir.join(file_name))
}

/// `path` resolved the way the filesystem will resolve it once its missing
/// folders are created: one component at a time, following a link wherever
/// the path so far exists.
fn resolved(path: &Path) -> PathBuf {
    use std::path::Component;
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Prefix(_) | Component::RootDir => {
                out.push(part.as_os_str());
                continue;
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => out.push(name),
        }
        if let Ok(real) = out.canonicalize() {
            out = real;
        }
    }
    out
}

/// Whether a save or clear may act at `path`: nothing there, or a regular
/// file. Never a link (whatever it points to), directory or FIFO.
pub fn may_replace(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.file_type().is_file()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(err) => Err(err),
    }
}

/// The file at `path` opened for reading, only when it is a regular file and
/// not a link. A FIFO is opened without blocking (and then refused).
pub fn open_regular(path: &Path) -> Option<File> {
    if !std::fs::symlink_metadata(path).ok()?.file_type().is_file() {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // The entry may be replaced between the check and the open.
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

/// Read up to `max_bytes` from a regular non-symlink file, returning `None`
/// if missing, non-regular, unreadable, or larger than `max_bytes`.
pub fn read_bounded(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    open_regular(path)?
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut body)
        .ok()?;
    if body.len() as u64 > max_bytes {
        return None;
    }
    Some(body)
}

/// Atomically replace `path` with `body` through an exclusively-created `0600`
/// staging file beside `path`. Never writes through a symlink or non-regular entry.
pub fn write_atomic(path: &Path, staging_prefix: &str, body: &[u8]) -> Result<(), WriteError> {
    let write = |source| ConfigError::Write {
        path: path.to_path_buf(),
        source,
    };
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(write)?;
    }
    let tmp = create_staging(path, staging_prefix, body).map_err(write)?;
    // A reader on Windows can make the rename fail briefly; each attempt
    // checks the destination again first.
    let mut attempts = 0;
    loop {
        let renamed = match may_replace(path) {
            Ok(true) => std::fs::rename(&tmp, path),
            Ok(false) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(WriteError::NotRegular);
            }
            Err(err) => Err(err),
        };
        match renamed {
            Ok(()) => return Ok(()),
            Err(_) if attempts < 10 => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(err) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(write(err).into());
            }
        }
    }
}

/// A new staging file beside `path` holding `body`, owner-only on Unix.
fn create_staging(path: &Path, staging_prefix: &str, body: &[u8]) -> std::io::Result<PathBuf> {
    let mut attempts = 0;
    loop {
        let name = format!(
            "{staging_prefix}{}.n{}.tmp",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        );
        let tmp = path.with_file_name(name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = match options.open(&tmp) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && attempts < 3 => {
                attempts += 1;
                continue;
            }
            Err(err) => return Err(err),
        };
        if let Err(err) = file.write_all(body).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        return Ok(tmp);
    }
}

/// Delete a cache file only if it is absent or a regular file (never a symlink,
/// directory, or FIFO).
pub fn remove_regular(path: &Path) -> std::io::Result<()> {
    if !may_replace(path)? {
        return Err(std::io::Error::other(
            "it is not a regular file, so it was not removed",
        ));
    }
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}
