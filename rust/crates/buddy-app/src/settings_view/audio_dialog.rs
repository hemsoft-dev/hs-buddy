//! Native OS file chooser restricted to supported notification audio formats.

use std::path::PathBuf;

use futures::channel::oneshot;

/// Supported audio extensions matching `buddy_core::application_settings::supported_sound_path`.
pub(super) const AUDIO_EXTENSIONS: &[&str] = &["mp3", "wav", "ogg", "flac", "aac", "m4a"];
#[cfg(any(target_os = "windows", target_os = "linux"))]
pub(super) const AUDIO_FILTER_NAME: &str = "Audio Files";

/// Semicolon-delimited glob pattern for Windows `COMDLG_FILTERSPEC`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(super) fn windows_audio_filter_spec() -> String {
    AUDIO_EXTENSIONS
        .iter()
        .map(|ext| format!("*.{ext}"))
        .collect::<Vec<_>>()
        .join(";")
}

/// Case-insensitive glob patterns for XDG Desktop Portal `FileFilter`.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(super) fn linux_audio_globs() -> Vec<String> {
    AUDIO_EXTENSIONS
        .iter()
        .flat_map(|ext| {
            [
                format!("*.{ext}"),
                format!("*.{}", ext.to_ascii_uppercase()),
            ]
        })
        .collect()
}

pub(super) fn prompt_audio_file(
    cx: &mut gpui_kit::App,
) -> oneshot::Receiver<Result<Option<PathBuf>, String>> {
    #[cfg(target_os = "windows")]
    {
        let _ = cx;
        prompt_audio_file_windows()
    }
    #[cfg(target_os = "macos")]
    {
        prompt_audio_file_macos(cx)
    }
    #[cfg(target_os = "linux")]
    {
        prompt_audio_file_linux(cx)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let (tx, rx) = oneshot::channel();
        let inner = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose audio file".into()),
        });
        cx.spawn(async move |_| {
            let outcome = match inner.await {
                Ok(Ok(paths)) => Ok(paths.and_then(|mut list| list.drain(..).next())),
                Ok(Err(error)) => Err(error.to_string()),
                Err(_) => Err("File chooser cancelled".into()),
            };
            let _ = tx.send(outcome);
        })
        .detach();
        rx
    }
}

#[cfg(target_os = "windows")]
fn prompt_audio_file_windows() -> oneshot::Receiver<Result<Option<PathBuf>, String>> {
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(open_windows_audio_dialog());
    });
    rx
}

#[cfg(target_os = "windows")]
fn open_windows_audio_dialog() -> Result<Option<PathBuf>, String> {
    use windows::Win32::Foundation::{ERROR_CANCELLED, RPC_E_CHANGED_MODE};
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
        CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_FILEMUSTEXIST, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
    };
    use windows::core::{HRESULT, HSTRING, PCWSTR};

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let should_uninit = if init.is_ok() {
        true
    } else if init == RPC_E_CHANGED_MODE {
        false
    } else {
        return Err(format!("COM initialization failed ({init})"));
    };
    let _guard = ComGuard(should_uninit);

    let dialog: IFileOpenDialog = unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL) }
        .map_err(|err| err.to_string())?;
    let name_wide: Vec<u16> = AUDIO_FILTER_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let spec_wide: Vec<u16> = windows_audio_filter_spec()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let filters = [COMDLG_FILTERSPEC {
        pszName: PCWSTR(name_wide.as_ptr()),
        pszSpec: PCWSTR(spec_wide.as_ptr()),
    }];

    unsafe {
        dialog
            .SetOptions(FOS_FILEMUSTEXIST)
            .map_err(|err| err.to_string())?;
        dialog
            .SetTitle(&HSTRING::from("Choose audio file"))
            .map_err(|err| err.to_string())?;
        dialog
            .SetFileTypes(&filters)
            .map_err(|err| err.to_string())?;
        dialog.SetFileTypeIndex(1).map_err(|err| err.to_string())?;
        if let Err(err) = dialog.Show(None) {
            if err.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                return Ok(None);
            }
            return Err(err.to_string());
        }
        let item = dialog.GetResult().map_err(|err| err.to_string())?;
        let raw = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .map_err(|err| err.to_string())?;
        let path = raw.to_string().map_err(|err| err.to_string());
        CoTaskMemFree(Some(raw.0 as *const std::ffi::c_void));
        Ok(Some(PathBuf::from(path?)))
    }
}

#[cfg(target_os = "macos")]
fn prompt_audio_file_macos(
    cx: &mut gpui_kit::App,
) -> oneshot::Receiver<Result<Option<PathBuf>, String>> {
    use std::cell::Cell;

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::{class, msg_send};
    use objc2_app_kit::{NSModalResponse, NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSArray, NSString};
    use objc2_uniform_type_identifiers::UTType;

    let (tx, rx) = oneshot::channel();
    cx.foreground_executor()
        .spawn(async move {
            let panel: Option<Retained<NSOpenPanel>> =
                unsafe { msg_send![class!(NSOpenPanel), openPanel] };
            let Some(panel) = panel else {
                let _ = tx.send(Err("macOS could not create the audio file dialog".into()));
                return;
            };
            panel.setCanChooseFiles(true);
            panel.setCanChooseDirectories(false);
            panel.setAllowsMultipleSelection(false);
            panel.setTitle(Some(&NSString::from_str("Choose audio file")));

            let allowed: Vec<Retained<UTType>> = AUDIO_EXTENSIONS
                .iter()
                .filter_map(|ext| UTType::typeWithFilenameExtension(&NSString::from_str(ext)))
                .collect();
            if !allowed.is_empty() {
                let types = NSArray::from_retained_slice(&allowed);
                panel.setAllowedContentTypes(&types);
            }

            let done = Cell::new(Some(tx));
            let handler = RcBlock::new({
                let panel = panel.clone();
                move |response: NSModalResponse| {
                    let Some(tx) = done.take() else {
                        return;
                    };
                    if response != NSModalResponseOK {
                        let _ = tx.send(Ok(None));
                        return;
                    }
                    let path = panel
                        .URL()
                        .and_then(|url| url.path())
                        .map(|path| PathBuf::from(path.to_string()));
                    let _ = tx.send(Ok(path));
                }
            });
            panel.beginWithCompletionHandler(&handler);
        })
        .detach();
    rx
}

#[cfg(target_os = "linux")]
fn prompt_audio_file_linux(
    cx: &mut gpui_kit::App,
) -> oneshot::Receiver<Result<Option<PathBuf>, String>> {
    use ashpd::desktop::file_chooser::{FileFilter, OpenFileRequest};

    let (tx, rx) = oneshot::channel();
    cx.foreground_executor()
        .spawn(async move {
            let mut filter = FileFilter::new(AUDIO_FILTER_NAME);
            for glob in linux_audio_globs() {
                filter = filter.glob(&glob);
            }
            let outcome = match OpenFileRequest::default()
                .title("Choose audio file")
                .modal(true)
                .multiple(false)
                .directory(false)
                .filter(filter)
                .send()
                .await
            {
                Ok(request) => match request.response() {
                    Ok(response) => Ok(response
                        .uris()
                        .first()
                        .and_then(|uri| file_uri_to_path(uri.as_str()))),
                    Err(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) => {
                        Ok(None)
                    }
                    Err(err) => Err(err.to_string()),
                },
                Err(err) => Err(err.to_string()),
            };
            let _ = tx.send(outcome);
        })
        .detach();
    rx
}

/// Converts a `file://` URI (returned by XDG Desktop Portal) into a local path.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(super) fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    reqwest::Url::parse(uri).ok()?.to_file_path().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_file_filter_matches_all_six_supported_extensions() {
        assert_eq!(
            windows_audio_filter_spec(),
            "*.mp3;*.wav;*.ogg;*.flac;*.aac;*.m4a"
        );
        let globs = linux_audio_globs();
        for ext in ["mp3", "wav", "ogg", "flac", "aac", "m4a"] {
            assert!(globs.contains(&format!("*.{ext}")));
            assert!(globs.contains(&format!("*.{}", ext.to_ascii_uppercase())));
        }
        #[cfg(unix)]
        assert_eq!(
            file_uri_to_path("file:///tmp/review%20chime.mp3"),
            Some(PathBuf::from("/tmp/review chime.mp3"))
        );
        #[cfg(windows)]
        assert_eq!(
            file_uri_to_path("file:///C:/Users/demo/review%20chime.mp3"),
            Some(PathBuf::from("C:\\Users\\demo\\review chime.mp3"))
        );
        assert_eq!(file_uri_to_path("https://example.com/chime.mp3"), None);
    }
}
