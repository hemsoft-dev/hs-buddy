//! Buddy's own shortcuts, which a page hands back. X11 sends a key to the
//! window under the pointer, so with the pointer resting over a WebKitGTK page
//! Ctrl+Q and the tab shortcuts reached the page instead of Buddy (#880). On
//! Windows and macOS, focused WebView2/WKWebView pages forward the same
//! claimed shortcuts back to Buddy.

use gpui_kit::{Action, App, Keystroke};

#[cfg(any(not(windows), test))]
use super::FindInPage;
use crate::app::{CloseGlobalTab, NextGlobalTab, PreviousGlobalTab};

/// Every app-wide binding (quit, full screen, zoom) and the tab bindings:
/// keys no page needs. On macOS and Linux (where WKWebView/WebKitGTK have no
/// built-in find bar), `FindInPage` (`Cmd+F` / `Ctrl+F`) is also handed back
/// to Buddy so pressing it inside a focused page opens Buddy's Find bar; on
/// Windows, `Ctrl+F` stays with WebView2's native Chromium find bar.
pub fn claimed(cx: &App) -> Vec<Keystroke> {
    claimed_with_find(cx, cfg!(not(windows)))
}

fn claimed_with_find(cx: &App, include_find: bool) -> Vec<Keystroke> {
    let tabs: [&dyn Action; 3] = [&NextGlobalTab, &PreviousGlobalTab, &CloseGlobalTab];
    #[cfg(any(not(windows), test))]
    let find_action: &dyn Action = &FindInPage;
    cx.key_bindings()
        .borrow()
        .bindings()
        .filter(|binding| {
            binding.predicate().is_none()
                || tabs.iter().any(|tab| binding.action().partial_eq(*tab))
                || {
                    #[cfg(any(not(windows), test))]
                    {
                        include_find && binding.action().partial_eq(find_action)
                    }
                    #[cfg(all(windows, not(test)))]
                    {
                        let _ = include_find;
                        false
                    }
                }
        })
        .filter_map(|binding| match binding.keystrokes() {
            [one] => Some(one.inner().clone()),
            _ => None,
        })
        .collect()
}

/// A key as the engine reports it: the modifiers held and a platform key name
/// (`q`, `Tab`, `ISO_Left_Tab`, `F4`, `plus`, `=`, etc.).
#[derive(Debug, Default)]
pub struct Pressed<'a> {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub platform: bool,
    pub name: &'a str,
}

#[cfg(any(target_os = "linux", test))]
pub fn is_claimed(claimed: &[Keystroke], pressed: &Pressed) -> bool {
    matched_stroke(claimed, pressed).is_some()
}

/// Returns the first claimed Buddy shortcut matching `pressed`.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub fn matched_stroke(claimed: &[Keystroke], pressed: &Pressed) -> Option<Keystroke> {
    let key = key_name(pressed.name);
    let find = |shift: bool| {
        claimed
            .iter()
            .find(|stroke| {
                let held = &stroke.modifiers;
                held.control == pressed.control
                    && held.alt == pressed.alt
                    && held.platform == pressed.platform
                    && held.shift == shift
                    && stroke.key == key
            })
            .cloned()
    };
    // Shift that only produced a symbol isn't part of its binding: Ctrl++ is
    // Ctrl+Shift+= on a US keyboard.
    find(pressed.shift).or_else(|| {
        (pressed.shift && key.chars().all(|c| c.is_ascii_punctuation()))
            .then(|| find(false))
            .flatten()
    })
}

/// Browser-only accelerators that must be suppressed when WebView2 browser
/// accelerator keys are enabled (DevTools, Save As, View Source, Print, New
/// Window/Tab, Downloads/History), while allowing copy/paste/cut/select-all
/// and `Ctrl+F` / `F3` find-in-page through to the page.
#[cfg(any(windows, test))]
pub fn is_blocked_browser_shortcut(pressed: &Pressed) -> bool {
    let key = key_name(pressed.name);
    if !pressed.control && !pressed.alt && !pressed.platform && key == "f12" {
        return true;
    }
    if pressed.control && !pressed.alt && !pressed.platform {
        if pressed.shift {
            return matches!(key.as_str(), "i" | "j" | "c" | "n" | "t");
        }
        return matches!(
            key.as_str(),
            "u" | "s" | "o" | "p" | "n" | "t" | "h" | "j" | "w"
        );
    }
    false
}

/// GPUI's name for a platform key name (GDK or normalized OS name).
fn key_name(name: &str) -> String {
    match name {
        "Tab" | "ISO_Left_Tab" => "tab".into(),
        "equal" | "KP_Equal" => "=".into(),
        "plus" | "KP_Add" => "+".into(),
        "minus" | "KP_Subtract" => "-".into(),
        other => other.to_ascii_lowercase(),
    }
}

/// Maps a Windows virtual-key code from WebView2 `AcceleratorKeyPressed` to a
/// key name understood by [`matched_stroke`].
#[cfg(any(windows, test))]
pub fn windows_key_name(vk: u32, shift: bool) -> Option<String> {
    match vk {
        0x09 => Some("tab".into()),
        0x25 => Some("left".into()),
        0x27 => Some("right".into()),
        0x70..=0x7B => Some(format!("f{}", vk - 0x6F)),
        0x30..=0x39 => Some((vk as u8 as char).to_string()),
        0x41..=0x5A => Some(((vk as u8).to_ascii_lowercase() as char).to_string()),
        0xBB => Some(if shift { "+" } else { "=" }.into()),
        0x6B => Some("+".into()),
        0xBD | 0x6D => Some("-".into()),
        _ => None,
    }
}

/// Maps a macOS hardware key code and `charactersIgnoringModifiers` to a key
/// name understood by [`matched_stroke`].
#[cfg(any(target_os = "macos", test))]
pub fn macos_key_name(key_code: u16, chars_ignoring_modifiers: Option<&str>) -> Option<String> {
    match key_code {
        48 => return Some("tab".into()),
        123 => return Some("left".into()),
        124 => return Some("right".into()),
        122 => return Some("f1".into()),
        120 => return Some("f2".into()),
        99 => return Some("f3".into()),
        118 => return Some("f4".into()),
        96 => return Some("f5".into()),
        97 => return Some("f6".into()),
        98 => return Some("f7".into()),
        100 => return Some("f8".into()),
        101 => return Some("f9".into()),
        109 => return Some("f10".into()),
        103 => return Some("f11".into()),
        111 => return Some("f12".into()),
        _ => {}
    }
    let chars = chars_ignoring_modifiers?;
    if chars == "\t" || chars == "\u{19}" {
        return Some("tab".into());
    }
    let mut iter = chars.chars();
    let ch = iter.next()?;
    if iter.next().is_none() && ch.is_ascii_graphic() {
        Some(ch.to_ascii_lowercase().to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strokes(specs: &[&'static str]) -> Vec<Keystroke> {
        specs
            .iter()
            .map(|spec| Keystroke::parse(spec).unwrap())
            .collect()
    }

    fn ctrl(name: &str) -> Pressed<'_> {
        Pressed {
            control: true,
            name,
            ..Pressed::default()
        }
    }

    #[test]
    fn buddy_shortcuts_are_claimed_from_their_gdk_names() {
        let claimed = strokes(&[
            "ctrl-q",
            "ctrl-tab",
            "ctrl-shift-tab",
            "ctrl-f4",
            "f11",
            "ctrl-+",
            "ctrl-=",
            "ctrl--",
            "ctrl-0",
        ]);
        for name in ["q", "Tab", "F4", "equal", "minus", "0"] {
            assert!(is_claimed(&claimed, &ctrl(name)), "Ctrl+{name}");
        }
        // Shift+Tab arrives as ISO_Left_Tab.
        let back = Pressed {
            shift: true,
            ..ctrl("ISO_Left_Tab")
        };
        assert!(is_claimed(&claimed, &back));
        // Ctrl++ on a US keyboard: Shift made the symbol.
        let plus = Pressed {
            shift: true,
            ..ctrl("plus")
        };
        assert!(is_claimed(&claimed, &plus));
        assert!(is_claimed(
            &claimed,
            &Pressed {
                name: "F11",
                ..Pressed::default()
            }
        ));
    }

    gpui_kit::actions!(keys_test, [ViewOnly]);

    #[gpui_kit::test]
    fn app_wide_and_tab_bindings_are_claimed_but_view_bindings_are_not(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.update(|cx| {
            crate::app::init_navigation(cx);
            cx.bind_keys([
                gpui_kit::KeyBinding::new("ctrl-q", crate::app::Quit, None),
                gpui_kit::KeyBinding::new("ctrl-v", ViewOnly, Some("BuddyBookmarks")),
            ]);
            let claimed = claimed(cx);
            for spec in [
                "ctrl-q",
                "secondary-tab",
                "secondary-shift-tab",
                "secondary-f4",
            ] {
                let stroke = Keystroke::parse_with_os(spec, cx.platform_info().os).unwrap();
                assert!(claimed.contains(&stroke), "{spec} in {claimed:?}");
            }
            for spec in ["ctrl-v", "alt-left", "alt-right"] {
                assert!(
                    !claimed.contains(&Keystroke::parse(spec).unwrap()),
                    "{spec}"
                );
            }
            // FindInPage is claimed on macOS/Linux (include_find = true) so
            // Ctrl+F / Cmd+F works while a native page has focus, and stays
            // unclaimed on Windows (include_find = false) for WebView2's own Find.
            crate::browser_view::init(cx);
            let find_stroke =
                Keystroke::parse_with_os("secondary-f", cx.platform_info().os).unwrap();
            assert!(claimed_with_find(cx, true).contains(&find_stroke));
            assert!(!claimed_with_find(cx, false).contains(&find_stroke));
        });
    }

    #[test]
    fn page_keys_stay_with_the_page() {
        let claimed = strokes(&["ctrl-q", "ctrl-tab", "ctrl-f4", "f11"]);
        for name in ["c", "v", "a", "f", "Return"] {
            assert!(!is_claimed(&claimed, &ctrl(name)), "Ctrl+{name}");
        }
        for name in ["q", "Tab", "a"] {
            let plain = Pressed {
                name,
                ..Pressed::default()
            };
            assert!(!is_claimed(&claimed, &plain), "{name}");
        }
        // Shift on a letter is part of the key: Ctrl+Shift+Q isn't Ctrl+Q.
        let shifted = Pressed {
            shift: true,
            ..ctrl("q")
        };
        assert!(!is_claimed(&claimed, &shifted));
        let alt = Pressed {
            alt: true,
            ..ctrl("q")
        };
        assert!(!is_claimed(&claimed, &alt));
    }

    #[test]
    fn windows_and_macos_key_mappers_match_tab_and_app_shortcuts() {
        let win_claimed = strokes(&["ctrl-tab", "ctrl-shift-tab", "ctrl-f4", "f11", "ctrl-+"]);
        for (vk, shift, expected) in [
            (0x09, false, "tab"),
            (0x09, true, "tab"),
            (0x73, false, "f4"),
            (0xBB, true, "+"),
        ] {
            let name = windows_key_name(vk, shift).unwrap();
            assert_eq!(name, expected);
            let pressed = Pressed {
                control: true,
                shift,
                name: &name,
                ..Pressed::default()
            };
            assert!(matched_stroke(&win_claimed, &pressed).is_some());
        }
        assert_eq!(windows_key_name(0x7A, false).as_deref(), Some("f11"));
        assert_eq!(windows_key_name(0x25, false).as_deref(), Some("left"));
        assert_eq!(windows_key_name(0x27, false).as_deref(), Some("right"));
        assert!(windows_key_name(0x1B, false).is_none());

        let mac_claimed = strokes(&["ctrl-tab", "ctrl-shift-tab", "ctrl-f4", "cmd-f4"]);
        assert_eq!(macos_key_name(48, Some("\t")).as_deref(), Some("tab"));
        assert_eq!(macos_key_name(48, Some("\u{19}")).as_deref(), Some("tab"));
        assert_eq!(macos_key_name(123, None).as_deref(), Some("left"));
        assert_eq!(macos_key_name(124, None).as_deref(), Some("right"));
        assert_eq!(macos_key_name(118, None).as_deref(), Some("f4"));
        assert_eq!(macos_key_name(12, Some("Q")).as_deref(), Some("q"));
        let mac_ctrl_tab = Pressed {
            control: true,
            name: &macos_key_name(48, Some("\t")).unwrap(),
            ..Pressed::default()
        };
        assert_eq!(
            matched_stroke(&mac_claimed, &mac_ctrl_tab).map(|s| s.key),
            Some("tab".into())
        );
        let mac_ctrl_f4 = Pressed {
            control: true,
            name: &macos_key_name(118, None).unwrap(),
            ..Pressed::default()
        };
        assert_eq!(
            matched_stroke(&mac_claimed, &mac_ctrl_f4).map(|s| s.key),
            Some("f4".into())
        );
    }

    #[test]
    fn blocked_browser_shortcuts_stop_devtools_and_save_while_allowing_find_and_clipboard() {
        assert!(is_blocked_browser_shortcut(&Pressed {
            name: "f12",
            ..Pressed::default()
        }));
        for name in ["i", "j", "c", "n", "t"] {
            assert!(
                is_blocked_browser_shortcut(&Pressed {
                    control: true,
                    shift: true,
                    name,
                    ..Pressed::default()
                }),
                "Ctrl+Shift+{name}"
            );
        }
        for name in ["u", "s", "o", "p", "n", "t", "h", "j", "w"] {
            assert!(is_blocked_browser_shortcut(&ctrl(name)), "Ctrl+{name}");
        }
        for name in ["f", "c", "v", "x", "a", "z", "y", "r"] {
            assert!(!is_blocked_browser_shortcut(&ctrl(name)), "Ctrl+{name}");
        }
        assert!(!is_blocked_browser_shortcut(&Pressed {
            name: "f3",
            ..Pressed::default()
        }));
    }
}
