//! Rich Markdown rendering for Copilot, Crew, and GitHub views.
//!
//! Supports `:emoji:` shortcodes, collapsible `<details>/<summary>` sections, and
//! safe remote images validated and decoded through `buddy_core`'s SSRF-pinned,
//! memory-bounded image pipeline while strictly blocking unsafe URL protocols,
//! private/loopback hosts, and arbitrary raw HTML.
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use buddy_core::bookmarks::favicon::{Favicon, ImageLimits, fetch_image_with_limits};
use buddy_core::bookmarks::url::validate_url;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::text::{
    MarkdownExtensions, MarkdownNode, MarkdownParseContext, MarkdownPlugin, TextView,
    TextViewStyle, markdown_ast,
};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, ClipboardItem, ElementId, Global, IntoElement, ParentElement, RenderImage,
    StyleRefinement, Styled, Window, div, img, px,
};

#[cfg(test)]
#[path = "markdown_copy_tests.rs"]
mod copy_tests;

const MAX_IN_FLIGHT_IMAGES: usize = 4;
const MAX_CACHED_IMAGES: usize = 64;
const MAX_RENDER_WIDTH: f32 = 680.0;
const MAX_RENDER_HEIGHT: f32 = 460.0;
const MAX_DETAILS_DEPTH: usize = 4;
const MAX_IMG_TAG_SCAN: usize = 4096;
const MAX_MD_ALT_SCAN: usize = 1024;
const MAX_MD_DEST_SCAN: usize = 4096;
const MAX_PAREN_DEPTH: usize = 32;

/// Strictly sorted `(shortcode, unicode)` table for GitHub `:gemoji:` expansion.
const EMOJI_SHORTCODES: &[(&str, &str)] = &[
    ("+1", "👍"),
    ("-1", "👎"),
    ("100", "💯"),
    ("alarm_clock", "⏰"),
    ("alien", "👽"),
    ("anchor", "⚓"),
    ("angry", "😠"),
    ("arrow_down", "⬇️"),
    ("arrow_left", "⬅️"),
    ("arrow_right", "➡️"),
    ("arrow_up", "⬆️"),
    ("art", "🎨"),
    ("bar_chart", "📊"),
    ("beer", "🍺"),
    ("bell", "🔔"),
    ("blue_circle", "🔵"),
    ("book", "📖"),
    ("bookmark", "🔖"),
    ("books", "📚"),
    ("boom", "💥"),
    ("brain", "🧠"),
    ("broom", "🧹"),
    ("bug", "🐛"),
    ("bulb", "💡"),
    ("calendar", "📅"),
    ("chart_with_upwards_trend", "📈"),
    ("checkered_flag", "🏁"),
    ("checkmark", "✔️"),
    ("clap", "👏"),
    ("clipboard", "📋"),
    ("clock1", "🕐"),
    ("cloud", "☁️"),
    ("coffee", "☕"),
    ("compass", "🧭"),
    ("computer", "💻"),
    ("confused", "😕"),
    ("construction", "🚧"),
    ("crown", "👑"),
    ("cry", "😢"),
    ("dart", "🎯"),
    ("desktop_computer", "🖥️"),
    ("email", "📧"),
    ("exclamation", "❗"),
    ("exploding_head", "🤯"),
    ("eyes", "👀"),
    ("facepalm", "🤦"),
    ("file_folder", "📁"),
    ("fire", "🔥"),
    ("gear", "⚙️"),
    ("gem", "💎"),
    ("ghost", "👻"),
    ("globe_with_meridians", "🌐"),
    ("green_circle", "🟢"),
    ("hammer", "🔨"),
    ("heart", "❤️"),
    ("heavy_check_mark", "✔️"),
    ("hooray", "🎉"),
    ("hourglass", "⏳"),
    ("inbox_tray", "📥"),
    ("information_source", "ℹ️"),
    ("innocent", "😇"),
    ("joy", "😂"),
    ("key", "🔑"),
    ("keyboard", "⌨️"),
    ("label", "🏷️"),
    ("laughing", "😆"),
    ("link", "🔗"),
    ("lock", "🔒"),
    ("loud_sound", "🔊"),
    ("loudspeaker", "📢"),
    ("mag", "🔍"),
    ("magnet", "🧲"),
    ("memo", "📝"),
    ("microscope", "🔬"),
    ("moneybag", "💰"),
    ("monocle_face", "🧐"),
    ("moon", "🌙"),
    ("muscle", "💪"),
    ("mute", "🔇"),
    ("nerd_face", "🤓"),
    ("no_entry", "⛔"),
    ("ok_hand", "👌"),
    ("orange_circle", "🟠"),
    ("outbox_tray", "📤"),
    ("package", "📦"),
    ("page_facing_up", "📄"),
    ("paperclip", "📎"),
    ("partying_face", "🥳"),
    ("pencil2", "✏️"),
    ("pizza", "🍕"),
    ("point_right", "👉"),
    ("point_up", "☝️"),
    ("poop", "💩"),
    ("pray", "🙏"),
    ("prohibited", "🚫"),
    ("pushpin", "📌"),
    ("question", "❓"),
    ("raised_hands", "🙌"),
    ("recycle", "♻️"),
    ("red_circle", "🔴"),
    ("robot", "🤖"),
    ("rocket", "🚀"),
    ("rofl", "🤣"),
    ("rotating_light", "🚨"),
    ("scissors", "✂️"),
    ("scream", "😱"),
    ("seedling", "🌱"),
    ("shield", "🛡️"),
    ("ship", "🚢"),
    ("shipit", "🐿️"),
    ("shrug", "🤷"),
    ("skull", "💀"),
    ("smile", "😄"),
    ("sob", "😭"),
    ("sound", "🔉"),
    ("sparkles", "✨"),
    ("speaker", "🔈"),
    ("speech_balloon", "💬"),
    ("star", "⭐"),
    ("stethoscope", "🩺"),
    ("stopwatch", "⏱️"),
    ("sun_with_face", "🌞"),
    ("sunglasses", "😎"),
    ("sweat_smile", "😅"),
    ("tada", "🎉"),
    ("tag", "🏷️"),
    ("test_tube", "🧪"),
    ("thinking", "🤔"),
    ("thumbsdown", "👎"),
    ("thumbsup", "👍"),
    ("ticket", "🎫"),
    ("toolbox", "🧰"),
    ("trophy", "🏆"),
    ("warning", "⚠️"),
    ("wastebasket", "🗑️"),
    ("wave", "👋"),
    ("white_check_mark", "✅"),
    ("white_circle", "⚪"),
    ("wink", "😉"),
    ("wrench", "🔧"),
    ("x", "❌"),
    ("yellow_circle", "🟡"),
    ("zap", "⚡"),
];

pub(crate) fn lookup_emoji_shortcode(name: &str) -> Option<&'static str> {
    EMOJI_SHORTCODES
        .binary_search_by_key(&name, |(key, _)| *key)
        .ok()
        .map(|idx| EMOJI_SHORTCODES[idx].1)
}

fn strip_blockquote_prefix(line: &str) -> &str {
    let mut rest = line;
    loop {
        let trimmed = rest.trim_start_matches([' ', '\t']);
        if let Some(after) = trimmed.strip_prefix('>') {
            rest = after;
        } else {
            return trimmed;
        }
    }
}

/// Strip leading blockquote (`>`) and list markers (`- `, `* `, `+ `, `1. `,
/// `1) `) so fenced code blocks inside blockquotes or list items are recognized
/// accurately by `opening_fence` / `is_closing_fence`.
fn strip_container_prefixes(line: &str) -> &str {
    let mut rest = line;
    loop {
        let trimmed = rest.trim_start_matches([' ', '\t']);
        if let Some(after) = trimmed.strip_prefix('>') {
            rest = after;
            continue;
        }
        let bytes = trimmed.as_bytes();
        if bytes.len() >= 2
            && matches!(bytes[0], b'-' | b'*' | b'+')
            && matches!(bytes[1], b' ' | b'\t')
        {
            rest = &trimmed[2..];
            continue;
        }
        let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
        if (1..=9).contains(&digits)
            && bytes.len() >= digits + 2
            && matches!(bytes[digits], b'.' | b')')
            && matches!(bytes[digits + 1], b' ' | b'\t')
        {
            rest = &trimmed[digits + 2..];
            continue;
        }
        return trimmed;
    }
}

fn is_backslash_escaped(bytes: &[u8], pos: usize) -> bool {
    let mut count = 0usize;
    let mut idx = pos;
    while idx > 0 && bytes[idx - 1] == b'\\' {
        count += 1;
        idx -= 1;
    }
    count % 2 == 1
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Replace `:shortcode:` emoji tokens in Markdown prose without altering fenced
/// code blocks (including inside blockquotes), 4-space/tab indented code blocks,
/// inline code spans, Rust `::` paths, or `http(s)://` URLs.
pub(crate) fn expand_emoji_shortcodes(source: &str) -> String {
    if !source.contains(':') {
        return source.to_string();
    }
    let mut out = String::with_capacity(source.len());
    let mut in_fence: Option<(char, usize)> = None;
    let mut prev_blank_or_indented_code = true;
    for chunk in source.split_inclusive('\n') {
        let unquoted = strip_blockquote_prefix(chunk);
        let fence_line = strip_container_prefixes(chunk);
        if let Some((fence_ch, fence_len)) = in_fence {
            out.push_str(chunk);
            if is_closing_fence(fence_line, fence_ch, fence_len) {
                in_fence = None;
                prev_blank_or_indented_code = false;
            }
            continue;
        }
        if let Some(opened) = opening_fence(fence_line) {
            in_fence = Some(opened);
            prev_blank_or_indented_code = false;
            out.push_str(chunk);
            continue;
        }
        if unquoted.trim().is_empty() {
            out.push_str(chunk);
            prev_blank_or_indented_code = true;
            continue;
        }
        let is_indented_code =
            prev_blank_or_indented_code && (chunk.starts_with("    ") || chunk.starts_with('\t'));
        if is_indented_code {
            out.push_str(chunk);
            prev_blank_or_indented_code = true;
            continue;
        }
        prev_blank_or_indented_code = false;
        expand_emoji_in_line(chunk, &mut out);
    }
    out
}

fn opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let len = trimmed.chars().take_while(|&c| c == first).count();
    if len < 3 {
        return None;
    }
    if first == '`' && trimmed[len..].contains('`') {
        return None;
    }
    Some((first, len))
}

fn is_closing_fence(trimmed: &str, fence_ch: char, fence_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_ch).count();
    count >= fence_len && trimmed[count..].trim().is_empty()
}

fn expand_emoji_in_line(line: &str, out: &mut String) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Inline code span: preserve verbatim until matching backtick run.
        if bytes[i] == b'`' {
            let ticks = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            let start = i;
            i += ticks;
            let mut found_end = None;
            let mut scan = i;
            while scan < bytes.len() {
                if bytes[scan] == b'`' {
                    let run = bytes[scan..].iter().take_while(|&&b| b == b'`').count();
                    if run == ticks {
                        found_end = Some(scan + run);
                        break;
                    }
                    scan += run;
                } else {
                    scan += 1;
                }
            }
            if let Some(end) = found_end {
                out.push_str(&line[start..end]);
                i = end;
            } else {
                out.push_str(&line[start..start + ticks]);
            }
            continue;
        }
        // Skip http(s):// URLs so `:port` or path colons stay intact.
        if line[i..].starts_with("http://") || line[i..].starts_with("https://") {
            let start = i;
            while i < bytes.len()
                && !matches!(
                    bytes[i],
                    b' ' | b'\t' | b'\r' | b'\n' | b')' | b']' | b'>' | b'"' | b'\''
                )
            {
                i += 1;
            }
            out.push_str(&line[start..i]);
            continue;
        }
        if bytes[i] == b':' {
            let prev_ok = i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b':');
            if prev_ok {
                let mut end = i + 1;
                while end < bytes.len()
                    && end - (i + 1) <= 36
                    && (bytes[end].is_ascii_lowercase()
                        || bytes[end].is_ascii_digit()
                        || matches!(bytes[end], b'_' | b'+' | b'-'))
                {
                    end += 1;
                }
                if end > i + 1
                    && end < bytes.len()
                    && bytes[end] == b':'
                    && (end + 1 == bytes.len() || bytes[end + 1] != b':')
                {
                    let key = &line[i + 1..end];
                    if let Some(emoji) = lookup_emoji_shortcode(key) {
                        out.push_str(emoji);
                        i = end + 1;
                        continue;
                    }
                }
            }
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RichBlock {
    Markdown(String),
    Image {
        url: String,
        alt: String,
        link_url: Option<String>,
    },
    Details {
        summary: String,
        body: String,
        default_open: bool,
    },
}

/// Validate a remote image URL using the same SSRF/scheme checks as bookmark favicons,
/// additionally rejecting embedded URL credentials.
pub(crate) fn safe_remote_image_url(raw: &str) -> Option<String> {
    let parsed = validate_url(raw.trim()).ok()?;
    (parsed.username().is_empty() && parsed.password().is_none()).then(|| parsed.to_string())
}

/// Count `<details` and `</details` tag occurrences on `line` outside inline
/// code spans (including multiline spans) and inline HTML comments.
fn count_details_tags_outside_code(
    line: &str,
    line_idx: usize,
    para_last_ticks: &HashMap<usize, (usize, usize)>,
    in_code_ticks: &mut Option<usize>,
) -> (usize, usize) {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut opens = 0;
    let mut closes = 0;
    while i < bytes.len() {
        if let Some(target) = *in_code_ticks {
            if bytes[i] == b'`' {
                let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                if run == target {
                    *in_code_ticks = None;
                }
                i += run;
            } else {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'`' && !is_backslash_escaped(bytes, i) {
            let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            if para_last_ticks
                .get(&run)
                .is_some_and(|&(last_line, last_pos)| (last_line, last_pos) > (line_idx, i))
            {
                *in_code_ticks = Some(run);
            }
            i += run;
            continue;
        }
        if bytes[i..].starts_with(b"<!--") && !is_backslash_escaped(bytes, i) {
            if let Some(close_rel) = find_subslice(&bytes[i + 4..], b"-->") {
                i = i + 4 + close_rel + 3;
            } else {
                break;
            }
            continue;
        }
        if bytes[i] == b'<' && !is_backslash_escaped(bytes, i) {
            let rem = &bytes[i..];
            if rem.len() > 8
                && rem[..8].eq_ignore_ascii_case(b"<details")
                && matches!(rem[8], b'>' | b' ' | b'\t' | b'\r' | b'\n')
            {
                opens += 1;
                i += 8;
                continue;
            }
            if rem.len() > 9
                && rem[..9].eq_ignore_ascii_case(b"</details")
                && matches!(rem[9], b'>' | b' ' | b'\t' | b'\r' | b'\n')
            {
                closes += 1;
                i += 9;
                continue;
            }
        }
        i += 1;
    }
    (opens, closes)
}

/// Linear-time O(N) stack matcher mapping each top-level `<details ...>` opener
/// line index to its matching closing line index (inclusive), ignoring fenced
/// code blocks (including inside blockquotes/lists), indented code blocks,
/// inline code spans, and HTML comments.
fn match_details_ranges(lines: &[&str]) -> HashMap<usize, usize> {
    let mut ranges = HashMap::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut in_fence: Option<(char, usize)> = None;
    let mut in_html_comment = false;
    let mut in_code_ticks: Option<usize> = None;
    let mut para_end_line: usize = 0;
    let mut para_last_ticks: HashMap<usize, (usize, usize)> = HashMap::new();
    let mut prev_blank_or_indented_code = true;

    for (idx, &line) in lines.iter().enumerate() {
        let unquoted = strip_blockquote_prefix(line);
        let fence_line = strip_container_prefixes(line);
        if let Some((fc, fl)) = in_fence {
            if is_closing_fence(fence_line, fc, fl) {
                in_fence = None;
                prev_blank_or_indented_code = false;
            }
            continue;
        }
        if let Some(opened) = opening_fence(fence_line) {
            in_fence = Some(opened);
            in_code_ticks = None;
            prev_blank_or_indented_code = false;
            continue;
        }
        let bytes = line.as_bytes();
        if in_html_comment {
            if let Some(end_pos) = find_subslice(bytes, b"-->") {
                in_html_comment = has_unclosed_html_comment(&bytes[end_pos + 3..]);
            }
            prev_blank_or_indented_code = false;
            continue;
        }
        if unquoted.trim().is_empty() {
            in_code_ticks = None;
            prev_blank_or_indented_code = true;
            continue;
        }
        if prev_blank_or_indented_code && (line.starts_with("    ") || line.starts_with('\t')) {
            in_code_ticks = None;
            prev_blank_or_indented_code = true;
            continue;
        }
        prev_blank_or_indented_code = false;
        if idx >= para_end_line && (in_code_ticks.is_some() || line.contains('`')) {
            let (end_line, runs) = scan_paragraph_tick_runs(lines, idx);
            para_end_line = end_line;
            para_last_ticks = runs;
        }
        if in_code_ticks.is_none() && has_unclosed_html_comment(bytes) {
            in_html_comment = true;
            continue;
        }
        let (opens, closes) =
            count_details_tags_outside_code(line, idx, &para_last_ticks, &mut in_code_ticks);
        for _ in 0..opens {
            stack.push(idx);
        }
        for _ in 0..closes {
            if let Some(open_idx) = stack.pop()
                && stack.is_empty()
            {
                ranges.insert(open_idx, idx);
            }
        }
    }
    ranges
}

/// Detect a GFM table delimiter row such as `| --- | :---: | ---: |`.
fn is_gfm_table_delimiter(line: &str) -> bool {
    let trimmed = strip_blockquote_prefix(line).trim();
    if trimmed.is_empty() || !trimmed.contains('-') || !trimmed.contains('|') {
        return false;
    }
    let inner = trimmed
        .strip_prefix('|')
        .unwrap_or(trimmed)
        .strip_suffix('|')
        .unwrap_or(trimmed);
    let mut cell_count = 0usize;
    for cell in inner.split('|') {
        let c = cell.trim();
        let c = c.strip_prefix(':').unwrap_or(c);
        let c = c.strip_suffix(':').unwrap_or(c);
        if c.is_empty() || !c.bytes().all(|b| b == b'-') {
            return false;
        }
        cell_count += 1;
    }
    cell_count > 0
}

/// Scan the current paragraph (lines starting at `start_line` until a blank line
/// or fenced code block) once to record the last `(line_idx, byte_offset)` of
/// each unescaped backtick run length. Enables strictly O(N) CommonMark
/// multiline inline code span tracking.
fn scan_paragraph_tick_runs(
    lines: &[&str],
    start_line: usize,
) -> (usize, HashMap<usize, (usize, usize)>) {
    let mut last_runs: HashMap<usize, (usize, usize)> = HashMap::new();
    let mut k = start_line;
    while k < lines.len() {
        let line = lines[k];
        if strip_blockquote_prefix(line).trim().is_empty()
            || opening_fence(strip_container_prefixes(line)).is_some()
        {
            break;
        }
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'`' && !is_backslash_escaped(bytes, i) {
                let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                last_runs.insert(run, (k, i));
                i += run;
            } else {
                i += 1;
            }
        }
        k += 1;
    }
    (k.max(start_line + 1), last_runs)
}

/// Advance multiline inline code span state (`in_code_ticks`) across `line`
/// without extracting any images.
fn advance_inline_code_ticks(
    line: &str,
    line_idx: usize,
    para_last_ticks: &HashMap<usize, (usize, usize)>,
    in_code_ticks: &mut Option<usize>,
) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(target) = *in_code_ticks {
            if bytes[i] == b'`' {
                let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                if run == target {
                    *in_code_ticks = None;
                }
                i += run;
            } else {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'`' && !is_backslash_escaped(bytes, i) {
            let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            if para_last_ticks
                .get(&run)
                .is_some_and(|&(last_line, last_pos)| (last_line, last_pos) > (line_idx, i))
            {
                *in_code_ticks = Some(run);
            }
            i += run;
            continue;
        }
        i += 1;
    }
}

fn normalize_ref_label(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Collect CommonMark link reference definitions (`[label]: url ...`) keyed by
/// normalized label outside fenced code blocks, indented code blocks, and HTML
/// comments so only definitions actually referenced by a split fragment are
/// attached to it (bounded linear work).
fn collect_link_reference_definitions(lines: &[&str]) -> HashMap<String, String> {
    let mut defs = HashMap::new();
    let mut in_fence: Option<(char, usize)> = None;
    let mut in_html_comment = false;
    let mut prev_blank_or_indented_code = true;
    let mut idx = 0;
    while idx < lines.len() {
        let line = lines[idx];
        let unquoted = strip_blockquote_prefix(line);
        let fence_line = strip_container_prefixes(line);
        if let Some((fc, fl)) = in_fence {
            if is_closing_fence(fence_line, fc, fl) {
                in_fence = None;
                prev_blank_or_indented_code = false;
            }
            idx += 1;
            continue;
        }
        if let Some(opened) = opening_fence(fence_line) {
            in_fence = Some(opened);
            prev_blank_or_indented_code = false;
            idx += 1;
            continue;
        }
        let bytes = line.as_bytes();
        if in_html_comment {
            if let Some(end_pos) = find_subslice(bytes, b"-->") {
                in_html_comment = has_unclosed_html_comment(&bytes[end_pos + 3..]);
            }
            prev_blank_or_indented_code = false;
            idx += 1;
            continue;
        }
        if unquoted.trim().is_empty() {
            prev_blank_or_indented_code = true;
            idx += 1;
            continue;
        }
        if prev_blank_or_indented_code && (line.starts_with("    ") || line.starts_with('\t')) {
            prev_blank_or_indented_code = true;
            idx += 1;
            continue;
        }
        prev_blank_or_indented_code = false;
        if has_unclosed_html_comment(bytes) {
            in_html_comment = true;
            idx += 1;
            continue;
        }
        if let Some((norm_label, def_text, consumed)) = parse_link_ref_def_at(lines, idx) {
            // CommonMark: first definition for a label wins.
            defs.entry(norm_label).or_insert(def_text);
            idx += consumed;
            continue;
        }
        idx += 1;
    }
    defs
}

/// Find normalized reference labels that appear inside `[...]` in `text` and
/// exist in `known_defs`, preserving order without duplicates.
fn find_referenced_labels(text: &str, known_defs: &HashMap<String, String>) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' && !is_backslash_escaped(bytes, i) {
            let start = i + 1;
            let limit = bytes.len().min(start + 999);
            let mut j = start;
            let mut close = None;
            while j < limit {
                match bytes[j] {
                    b'\\' if j + 1 < limit => j += 2,
                    b'[' => break,
                    b']' => {
                        close = Some(j);
                        break;
                    }
                    _ => j += 1,
                }
            }
            if let Some(end) = close {
                // Skip if this `[label]:` is already a definition in this fragment.
                let is_def_here = bytes.get(end + 1) == Some(&b':');
                if !is_def_here {
                    let norm = normalize_ref_label(&text[start..end]);
                    if known_defs.contains_key(&norm) && seen.insert(norm.clone()) {
                        found.push(norm);
                    }
                }
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    found
}

/// Verify that `rest` is a valid CommonMark link destination followed only by
/// optional whitespace and an optional quoted/parenthesized title, so ordinary
/// prose lines like `[Note]: this is a sentence` are never treated as
/// definitions and duplicated into other fragments.
fn is_valid_ref_dest_and_title(rest: &str) -> bool {
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= bytes.len() {
        return false;
    }
    if bytes[i] == b'<' {
        i += 1;
        let mut closed = false;
        while i < bytes.len() {
            match bytes[i] {
                b'\\' if i + 1 < bytes.len() => i += 2,
                b'>' => {
                    i += 1;
                    closed = true;
                    break;
                }
                b'\n' | b'\r' | b'<' => return false,
                _ => i += 1,
            }
        }
        if !closed {
            return false;
        }
    } else {
        let mut paren_depth = 0usize;
        let start = i;
        while i < bytes.len() {
            match bytes[i] {
                b'\\' if i + 1 < bytes.len() => i += 2,
                b'(' => {
                    paren_depth += 1;
                    if paren_depth > MAX_PAREN_DEPTH {
                        return false;
                    }
                    i += 1;
                }
                b')' => {
                    if paren_depth == 0 {
                        return false;
                    }
                    paren_depth -= 1;
                    i += 1;
                }
                b' ' | b'\t' => break,
                b if b < 0x20 || b == 0x7f => return false,
                _ => i += 1,
            }
        }
        if i == start || paren_depth != 0 {
            return false;
        }
    }
    let after_dest = i;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if i == bytes.len() {
        return true;
    }
    // Optional title must be separated from the destination by whitespace.
    if i == after_dest {
        return false;
    }
    let title_close = match bytes[i] {
        b'"' => b'"',
        b'\'' => b'\'',
        b'(' => b')',
        _ => return false,
    };
    i += 1;
    let mut title_closed = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b if b == title_close => {
                i += 1;
                title_closed = true;
                break;
            }
            b'\n' | b'\r' => return false,
            _ => i += 1,
        }
    }
    if !title_closed {
        return false;
    }
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    i == bytes.len()
}

fn parse_link_ref_def_at(lines: &[&str], idx: usize) -> Option<(String, String, usize)> {
    let line = lines[idx];
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return None;
    }
    let trimmed = line[leading_spaces..].trim_end_matches(['\r', '\n']);
    let after_open = trimmed.strip_prefix('[')?;
    // Find unescaped `]:` without unescaped `[` or `]` inside the label.
    let bytes = after_open.as_bytes();
    let mut i = 0;
    let mut close_pos = None;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'[' => return None,
            b']' => {
                if bytes.get(i + 1) == Some(&b':') {
                    close_pos = Some(i);
                }
                break;
            }
            _ => i += 1,
        }
    }
    let close = close_pos?;
    let label = &after_open[..close];
    if label.trim().is_empty() {
        return None;
    }
    let norm_label = normalize_ref_label(label);
    let after_colon = after_open[close + 2..].trim_start_matches([' ', '\t']);
    if !after_colon.is_empty() {
        return is_valid_ref_dest_and_title(after_colon)
            .then(|| (norm_label, trimmed.to_string(), 1));
    }
    // CommonMark allows the destination on the immediately following line.
    let next_line = lines.get(idx + 1)?.trim();
    if is_valid_ref_dest_and_title(next_line) {
        return Some((norm_label, format!("{trimmed}\n{next_line}"), 2));
    }
    None
}

/// Parse top-level collapsible `<details>/<summary>` blocks and (when
/// `allow_remote_images` is true) safe remote images (`![alt](https://...)`,
/// linked `[![alt](img)](link)`, or safe `<img src="https://...">`) outside
/// fenced code blocks (including quoted/list fences), 4-space indented code
/// blocks, single/multiline inline code spans, and HTML comments (`<!-- ... -->`).
pub(crate) fn parse_rich_blocks(source: &str, allow_remote_images: bool) -> Vec<RichBlock> {
    let mut blocks = Vec::new();
    let mut md_buf = String::new();
    let mut in_fence: Option<(char, usize)> = None;
    let mut in_html_comment = false;
    let mut in_table = false;
    let mut in_code_ticks: Option<usize> = None;
    let mut para_end_line: usize = 0;
    let mut para_last_ticks: HashMap<usize, (usize, usize)> = HashMap::new();
    let mut prev_blank_or_indented_code = true;
    let lines: Vec<&str> = source.split_inclusive('\n').collect();
    let details_ranges = match_details_ranges(&lines);
    let mut idx = 0;

    while idx < lines.len() {
        let line = lines[idx];
        let trimmed = line.trim_start_matches([' ', '\t']);
        let unquoted = strip_blockquote_prefix(line);
        let fence_line = strip_container_prefixes(line);

        if let Some((fence_ch, fence_len)) = in_fence {
            md_buf.push_str(line);
            if is_closing_fence(fence_line, fence_ch, fence_len) {
                in_fence = None;
                prev_blank_or_indented_code = false;
            }
            idx += 1;
            continue;
        }
        if let Some(opened) = opening_fence(fence_line) {
            in_fence = Some(opened);
            in_code_ticks = None;
            prev_blank_or_indented_code = false;
            md_buf.push_str(line);
            idx += 1;
            continue;
        }

        let bytes = line.as_bytes();
        if in_html_comment {
            md_buf.push_str(line);
            if let Some(end_pos) = find_subslice(bytes, b"-->") {
                in_html_comment = has_unclosed_html_comment(&bytes[end_pos + 3..]);
            }
            prev_blank_or_indented_code = false;
            idx += 1;
            continue;
        }

        if unquoted.trim().is_empty() {
            md_buf.push_str(line);
            in_table = false;
            in_code_ticks = None;
            prev_blank_or_indented_code = true;
            idx += 1;
            continue;
        }

        if prev_blank_or_indented_code && (line.starts_with("    ") || line.starts_with('\t')) {
            md_buf.push_str(line);
            in_table = false;
            in_code_ticks = None;
            prev_blank_or_indented_code = true;
            idx += 1;
            continue;
        }
        prev_blank_or_indented_code = false;

        if idx >= para_end_line && (in_code_ticks.is_some() || line.contains('`')) {
            let (end_line, runs) = scan_paragraph_tick_runs(&lines, idx);
            para_end_line = end_line;
            para_last_ticks = runs;
        }

        // Keep GFM tables contiguous in a single Markdown block so images inside
        // table cells render as `Image: alt` without shattering the table rows.
        if in_table {
            if unquoted.contains('|') {
                if in_code_ticks.is_some() || line.contains('`') {
                    advance_inline_code_ticks(line, idx, &para_last_ticks, &mut in_code_ticks);
                }
                md_buf.push_str(line);
                idx += 1;
                continue;
            }
            in_table = false;
        } else if in_code_ticks.is_none()
            && unquoted.contains('|')
            && lines
                .get(idx + 1)
                .is_some_and(|next| is_gfm_table_delimiter(next))
        {
            in_table = true;
            if line.contains('`') {
                advance_inline_code_ticks(line, idx, &para_last_ticks, &mut in_code_ticks);
            }
            md_buf.push_str(line);
            idx += 1;
            continue;
        }

        // If this line opens an unclosed multiline HTML comment outside any
        // active inline code span, keep it inside Markdown and suppress media
        // extraction until the closing `-->`.
        if in_code_ticks.is_none() && has_unclosed_html_comment(bytes) {
            if let Some(open_pos) = find_html_comment_start_outside_code(bytes) {
                let before = &line[..open_pos];
                if !allow_remote_images
                    || !split_safe_images_in_line(
                        before,
                        idx,
                        &para_last_ticks,
                        &mut in_code_ticks,
                        &mut md_buf,
                        &mut blocks,
                    )
                {
                    if !allow_remote_images {
                        advance_inline_code_ticks(
                            before,
                            idx,
                            &para_last_ticks,
                            &mut in_code_ticks,
                        );
                    }
                    md_buf.push_str(before);
                }
                md_buf.push_str(&line[open_pos..]);
            } else {
                md_buf.push_str(line);
            }
            in_code_ticks = None;
            in_html_comment = true;
            idx += 1;
            continue;
        }

        // Match `<details ...> ... </details>` block in O(1) lookup via precomputed ranges.
        if in_code_ticks.is_none()
            && let Some(default_open) = parse_details_open_tag(trimmed)
            && let Some(&end_idx) = details_ranges.get(&idx)
            && let Some((summary, body, trailing)) = extract_details_range(&lines[idx..=end_idx])
        {
            flush_markdown(&mut md_buf, &mut blocks);
            blocks.push(RichBlock::Details {
                summary,
                body,
                default_open,
            });
            if !trailing.trim().is_empty() {
                let (_, trailing_runs) = scan_paragraph_tick_runs(&[trailing.as_str()], 0);
                if !allow_remote_images
                    || !split_safe_images_in_line(
                        &trailing,
                        0,
                        &trailing_runs,
                        &mut in_code_ticks,
                        &mut md_buf,
                        &mut blocks,
                    )
                {
                    md_buf.push_str(&trailing);
                }
            }
            idx = end_idx + 1;
            continue;
        }

        // Match safe Markdown/HTML images only when enabled (GitHub views),
        // while always advancing multiline inline code span state.
        if !allow_remote_images {
            if in_code_ticks.is_some() || line.contains('`') {
                advance_inline_code_ticks(line, idx, &para_last_ticks, &mut in_code_ticks);
            }
            md_buf.push_str(line);
        } else if !split_safe_images_in_line(
            line,
            idx,
            &para_last_ticks,
            &mut in_code_ticks,
            &mut md_buf,
            &mut blocks,
        ) {
            md_buf.push_str(line);
        }
        idx += 1;
    }

    flush_markdown(&mut md_buf, &mut blocks);

    // Selectively attach only the CommonMark link reference definitions that are
    // actually referenced in each split fragment, capped linearly in `source.len()`
    // so adversarial inputs can never trigger quadratic expansion.
    if blocks.len() > 1 {
        let ref_defs = collect_link_reference_definitions(&lines);
        if !ref_defs.is_empty() {
            let max_ref_bytes = source.len().min(65_536);
            let mut appended_bytes = 0usize;
            for block in &mut blocks {
                if appended_bytes >= max_ref_bytes {
                    break;
                }
                let target = match block {
                    RichBlock::Markdown(md) => Some(md),
                    RichBlock::Details { body, .. } if !body.trim().is_empty() => Some(body),
                    _ => None,
                };
                if let Some(text) = target {
                    let labels = find_referenced_labels(text, &ref_defs);
                    if !labels.is_empty() {
                        let mut suffix = String::new();
                        for label in labels {
                            if let Some(def) = ref_defs.get(&label) {
                                let needed = def.len() + 2;
                                if appended_bytes + needed > max_ref_bytes {
                                    break;
                                }
                                suffix.push_str("\n\n");
                                suffix.push_str(def);
                                appended_bytes += needed;
                            }
                        }
                        if !suffix.is_empty() {
                            text.push_str(&suffix);
                        }
                    }
                }
            }
        }
    }

    blocks
}

fn find_html_comment_start_outside_code(bytes: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            i = skip_inline_code_span(bytes, i);
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn has_unclosed_html_comment(bytes: &[u8]) -> bool {
    let mut i = 0;
    let mut in_comment = false;
    while i < bytes.len() {
        if in_comment {
            if bytes[i..].starts_with(b"-->") {
                in_comment = false;
                i += 3;
            } else {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'`' {
            i = skip_inline_code_span(bytes, i);
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            in_comment = true;
            i += 4;
            continue;
        }
        i += 1;
    }
    in_comment
}

fn extract_details_range(slice: &[&str]) -> Option<(String, String, String)> {
    let mut raw = String::new();
    for line in slice {
        raw.push_str(line);
    }
    let open_end = raw.find('>')? + 1;
    let lower_raw = raw.to_ascii_lowercase();
    let close_start = lower_raw.rfind("</details")?;
    if close_start < open_end {
        return None;
    }
    let close_gt = raw[close_start..].find('>')?;
    let trailing = raw[close_start + close_gt + 1..].to_string();
    let inner = raw[open_end..close_start].trim();
    let (summary, body) = extract_summary_and_body(inner);
    Some((summary, body, trailing))
}

fn skip_inline_code_span(bytes: &[u8], start: usize) -> usize {
    let ticks = bytes[start..].iter().take_while(|&&b| b == b'`').count();
    let mut scan = start + ticks;
    while scan < bytes.len() {
        if bytes[scan] == b'`' {
            let run = bytes[scan..].iter().take_while(|&&b| b == b'`').count();
            if run == ticks {
                return scan + run;
            }
            scan += run;
        } else {
            scan += 1;
        }
    }
    start + ticks
}

fn flush_markdown(buf: &mut String, blocks: &mut Vec<RichBlock>) {
    if !buf.trim().is_empty() {
        blocks.push(RichBlock::Markdown(std::mem::take(buf)));
    } else {
        buf.clear();
    }
}

fn parse_details_open_tag(trimmed: &str) -> Option<bool> {
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("<details") {
        return None;
    }
    let after = &lower["<details".len()..];
    let boundary = after.as_bytes().first().copied()?;
    if !matches!(boundary, b'>' | b' ' | b'\t' | b'\r' | b'\n') {
        return None;
    }
    let close_gt = trimmed.find('>')?;
    let attrs = trimmed["<details".len()..close_gt].to_ascii_lowercase();
    let default_open = attrs
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok == "open");
    Some(default_open)
}

fn extract_summary_and_body(inner: &str) -> (String, String) {
    let lower = inner.to_ascii_lowercase();
    if let Some(s_start) = lower.find("<summary")
        && let Some(rel_gt) = inner[s_start..].find('>')
        && let Some(rel_end) = lower[s_start + rel_gt + 1..].find("</summary>")
    {
        let content_start = s_start + rel_gt + 1;
        let content_end = content_start + rel_end;
        let summary_raw = &inner[content_start..content_end];
        let summary_clean = expand_emoji_shortcodes(&strip_inline_html_tags(summary_raw))
            .trim()
            .to_string();
        let after_summary = content_end + "</summary>".len();
        let mut body = String::new();
        let before = inner[..s_start].trim();
        let after = inner[after_summary..].trim();
        if !before.is_empty() {
            body.push_str(before);
            if !after.is_empty() {
                body.push_str("\n\n");
            }
        }
        body.push_str(after);
        let summary = if summary_clean.is_empty() {
            "Details".to_string()
        } else {
            summary_clean
        };
        return (summary, body);
    }
    ("Details".to_string(), inner.to_string())
}

fn strip_inline_html_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

/// Extract standalone or inline safe Markdown images (`![alt](https://...)`),
/// linked images (`[![alt](img)](link)` / `[<img ...>](link)`), and safe inline
/// HTML `<img src="https://...">` tags outside single/multiline inline code
/// spans and HTML comments (`<!-- ... -->`), preserving surrounding Markdown
/// text. Returns `true` if at least one safe image was extracted.
fn split_safe_images_in_line(
    line: &str,
    line_idx: usize,
    para_last_ticks: &HashMap<usize, (usize, usize)>,
    in_code_ticks: &mut Option<usize>,
    md_buf: &mut String,
    blocks: &mut Vec<RichBlock>,
) -> bool {
    let lower_line = line.to_ascii_lowercase();
    let has_candidate = line.contains("![") || lower_line.contains("<img");
    if !has_candidate {
        if in_code_ticks.is_some() || line.contains('`') {
            advance_inline_code_ticks(line, line_idx, para_last_ticks, in_code_ticks);
        }
        return false;
    }

    let bytes = line.as_bytes();
    let last_gt = bytes.iter().rposition(|&b| b == b'>');
    let last_close_paren = bytes.iter().rposition(|&b| b == b')');
    let mut i = 0;
    let mut seg_start = 0;
    let mut found = false;
    while i < bytes.len() {
        if let Some(target_ticks) = *in_code_ticks {
            if bytes[i] == b'`' {
                let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                if run == target_ticks {
                    *in_code_ticks = None;
                }
                i += run;
            } else {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'`' && !is_backslash_escaped(bytes, i) {
            let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            if para_last_ticks
                .get(&run)
                .is_some_and(|&(last_line, last_pos)| (last_line, last_pos) > (line_idx, i))
            {
                *in_code_ticks = Some(run);
            }
            i += run;
            continue;
        }
        // Skip inline HTML comments `<!-- ... -->` verbatim (byte-safe on UTF-8).
        if bytes[i..].starts_with(b"<!--") && !is_backslash_escaped(bytes, i) {
            if let Some(close_rel) = find_subslice(&bytes[i + 4..], b"-->") {
                i = i + 4 + close_rel + 3;
            } else {
                break;
            }
            continue;
        }
        // Linked image: `[![alt](img_url)](link_url)` or `[<img ...>](link_url)`.
        if bytes[i] == b'['
            && !is_backslash_escaped(bytes, i)
            && last_close_paren.is_some_and(|p| p > i)
            && let Some((alt, url, link_url, end_idx)) = parse_linked_image_at(line, i)
        {
            if i > seg_start {
                md_buf.push_str(&line[seg_start..i]);
            }
            flush_markdown(md_buf, blocks);
            blocks.push(RichBlock::Image { url, alt, link_url });
            found = true;
            i = end_idx;
            seg_start = end_idx;
            continue;
        }
        if bytes[i] == b'!'
            && !is_backslash_escaped(bytes, i)
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'['
            && last_close_paren.is_some_and(|p| p > i)
            && let Some((alt, url, end_idx)) = parse_markdown_image_at(line, i)
        {
            if i > seg_start {
                md_buf.push_str(&line[seg_start..i]);
            }
            flush_markdown(md_buf, blocks);
            blocks.push(RichBlock::Image {
                url,
                alt,
                link_url: None,
            });
            found = true;
            i = end_idx;
            seg_start = end_idx;
            continue;
        }
        if bytes[i] == b'<'
            && !is_backslash_escaped(bytes, i)
            && last_gt.is_some_and(|gt| gt > i)
            && let Some((alt, url, end_idx)) = parse_html_img_at(line, i)
        {
            if i > seg_start {
                md_buf.push_str(&line[seg_start..i]);
            }
            flush_markdown(md_buf, blocks);
            blocks.push(RichBlock::Image {
                url,
                alt,
                link_url: None,
            });
            found = true;
            i = end_idx;
            seg_start = end_idx;
            continue;
        }
        i += 1;
    }
    if found {
        if seg_start < line.len() {
            md_buf.push_str(&line[seg_start..]);
        }
        return true;
    }
    false
}

/// Locate the closing `)` of a Markdown link/image destination (`(dest "title")`)
/// while respecting balanced nested parentheses (up to `MAX_PAREN_DEPTH`),
/// `<...>` destinations, backslash escapes, and optional quoted titles in
/// bounded linear time.
fn find_markdown_destination_end(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let limit = bytes.len().min(MAX_MD_DEST_SCAN);
    let mut i = 0;
    while i < limit && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if bytes.get(i) == Some(&b'<') {
        i += 1;
        let mut closed = false;
        while i < limit {
            match bytes[i] {
                b'\\' if i + 1 < limit => i += 2,
                b'>' => {
                    i += 1;
                    closed = true;
                    break;
                }
                b'\n' | b'\r' | b'<' => return None,
                _ => i += 1,
            }
        }
        if !closed {
            return None;
        }
    } else {
        let mut paren_depth = 0usize;
        while i < limit {
            match bytes[i] {
                b'\\' if i + 1 < limit => i += 2,
                b'(' => {
                    paren_depth += 1;
                    if paren_depth > MAX_PAREN_DEPTH {
                        return None;
                    }
                    i += 1;
                }
                b')' => {
                    if paren_depth == 0 {
                        return Some(i);
                    }
                    paren_depth -= 1;
                    i += 1;
                }
                b' ' | b'\t' => break,
                b'\n' | b'\r' => return None,
                _ => i += 1,
            }
        }
        if paren_depth != 0 {
            return None;
        }
    }
    // Optional whitespace and optional quoted/parenthesized title before `)`.
    while i < limit && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if bytes.get(i) == Some(&b')') {
        return Some(i);
    }
    let title_close = match bytes.get(i).copied() {
        Some(b'"') => b'"',
        Some(b'\'') => b'\'',
        Some(b'(') => b')',
        _ => return None,
    };
    i += 1;
    while i < limit {
        match bytes[i] {
            b'\\' if i + 1 < limit => i += 2,
            b if b == title_close => {
                i += 1;
                break;
            }
            b'\n' | b'\r' => return None,
            _ => i += 1,
        }
    }
    while i < limit && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    (i < limit && bytes.get(i) == Some(&b')')).then_some(i)
}

fn parse_linked_image_at(
    line: &str,
    start: usize,
) -> Option<(String, String, Option<String>, usize)> {
    let bytes = line.as_bytes();
    let (alt, img_url, inner_end) =
        if bytes.get(start + 1) == Some(&b'!') && bytes.get(start + 2) == Some(&b'[') {
            parse_markdown_image_at(line, start + 1)?
        } else if bytes.get(start + 1) == Some(&b'<') {
            parse_html_img_at(line, start + 1)?
        } else {
            return None;
        };
    let tail = line.get(inner_end..)?;
    let after_link_open = tail.strip_prefix("](")?;
    let close_paren = find_markdown_destination_end(after_link_open)?;
    let inside = after_link_open[..close_paren].trim();
    let raw_link = inside
        .strip_prefix('<')
        .and_then(|s| s.split('>').next())
        .unwrap_or_else(|| inside.split_whitespace().next().unwrap_or(""));
    let link_url = web_link(raw_link);
    let end_idx = inner_end + 2 + close_paren + 1;
    Some((alt, img_url, link_url, end_idx))
}

fn parse_html_img_at(line: &str, start: usize) -> Option<(String, String, usize)> {
    let rest = line.get(start..)?;
    let bytes = rest.as_bytes();
    if bytes.len() < 5 || !bytes[..4].eq_ignore_ascii_case(b"<img") {
        return None;
    }
    let boundary = bytes[4];
    if !matches!(boundary, b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>') {
        return None;
    }
    // Locate closing `>` respecting quoted attribute values. Stop immediately on
    // an unquoted `<` or past `MAX_IMG_TAG_SCAN` bytes so repeated malformed
    // `<img` openers stay linear time.
    let limit = bytes.len().min(MAX_IMG_TAG_SCAN);
    let mut quote: Option<u8> = None;
    let mut end_rel = None;
    for (offset, &b) in bytes[..limit].iter().enumerate().skip(4) {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'<' {
            return None;
        } else if b == b'>' {
            end_rel = Some(offset);
            break;
        }
    }
    let tag_end = end_rel?;
    let tag = &rest[..=tag_end];
    let src = extract_html_attr(tag, "src")?;
    let url = safe_remote_image_url(&src)?;
    let alt = extract_html_attr(tag, "alt")
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect();
    Some((alt, url, start + tag_end + 1))
}

fn parse_markdown_image_at(line: &str, start: usize) -> Option<(String, String, usize)> {
    let rest = line.get(start + 2..)?;
    let bytes = rest.as_bytes();
    let alt_window = bytes.len().min(MAX_MD_ALT_SCAN);
    // Find the matching closing `]` for the alt text while respecting escaped
    // brackets and balanced nested `[...]`, then require `(` immediately after
    // so reference-style images like `![Build][badge] [Docs](...)` never swallow
    // a following link.
    let mut i = 0;
    let mut bracket_depth = 0usize;
    let mut bracket_end = None;
    while i < alt_window {
        match bytes[i] {
            b'\\' if i + 1 < alt_window => i += 2,
            b'[' => {
                bracket_depth += 1;
                i += 1;
            }
            b']' => {
                if bracket_depth == 0 {
                    if bytes.get(i + 1) == Some(&b'(') {
                        bracket_end = Some(i);
                    }
                    break;
                }
                bracket_depth -= 1;
                i += 1;
            }
            b'\n' | b'\r' => return None,
            _ => i += 1,
        }
    }
    let bracket_end = bracket_end?;
    let alt = rest[..bracket_end].trim();
    let after_open = &rest[bracket_end + 2..];
    let paren_end = find_markdown_destination_end(after_open)?;
    let inside = after_open[..paren_end].trim();
    let raw_url = inside
        .strip_prefix('<')
        .and_then(|s| s.split('>').next())
        .unwrap_or_else(|| inside.split_whitespace().next().unwrap_or(""));
    let url = safe_remote_image_url(raw_url)?;
    let end_idx = start + 2 + bracket_end + 2 + paren_end + 1;
    Some((alt.chars().take(200).collect(), url, end_idx))
}

fn extract_html_attr(tag: &str, attr_name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = format!("{attr_name}=");
    let mut offset = 0;
    while let Some(pos) = lower[offset..].find(&needle) {
        let abs = offset + pos;
        let boundary_ok =
            abs > 0 && matches!(tag.as_bytes()[abs - 1], b' ' | b'\t' | b'\r' | b'\n' | b'<');
        if boundary_ok {
            let val_start = abs + needle.len();
            let rest = &tag[val_start..];
            if let Some(first) = rest.as_bytes().first().copied() {
                if first == b'"' || first == b'\'' {
                    let quote = first as char;
                    if let Some(end) = rest[1..].find(quote) {
                        return Some(rest[1..1 + end].to_string());
                    }
                } else {
                    let end = rest
                        .find(|c: char| {
                            c.is_whitespace() || matches!(c, '>' | '"' | '\'' | '=' | '<' | '`')
                        })
                        .unwrap_or(rest.len());
                    let raw_val = &rest[..end];
                    // Strip trailing `/` only when it forms a self-closing `/>`.
                    let cleaned = if rest.as_bytes().get(end) == Some(&b'>') {
                        raw_val.strip_suffix('/').unwrap_or(raw_val)
                    } else {
                        raw_val
                    };
                    return Some(cleaned.to_string());
                }
            }
        }
        offset = abs + needle.len();
    }
    None
}

struct CachedImage {
    image: Arc<RenderImage>,
    width: u32,
    height: u32,
}

enum ImageState {
    Waiting,
    Loading,
    Ready(CachedImage),
    /// Failed at `navigation_epoch`; stays failed within the same epoch to avoid
    /// render-loop retries, and becomes retryable after navigation or refresh.
    Failed(u64),
    /// Evicted at `navigation_epoch` to stay within `MAX_CACHED_IMAGES`; holds no
    /// pixels and will not refetch within the same epoch, but becomes fetchable
    /// again once navigation or refresh advances the epoch.
    Evicted(u64),
}

#[derive(Default)]
pub(crate) struct MarkdownMediaState {
    details_open: HashMap<String, bool>,
    images: HashMap<String, ImageState>,
    order: VecDeque<String>,
    queue: VecDeque<String>,
    running: usize,
    scheduled_urls: HashSet<String>,
    navigation_epoch: u64,
}

impl Global for MarkdownMediaState {}

impl MarkdownMediaState {
    fn advance_epoch(&mut self) {
        self.navigation_epoch = self.navigation_epoch.wrapping_add(1);
        // Drop unstarted queued URLs from the previous view so the new view's
        // images do not wait behind a stale backlog.
        for stale_url in self.queue.drain(..) {
            if matches!(self.images.get(&stale_url), Some(ImageState::Waiting)) {
                self.images.remove(&stale_url);
            }
        }
        self.scheduled_urls.clear();
    }

    fn is_details_open(&self, key: &str, default_open: bool) -> bool {
        self.details_open.get(key).copied().unwrap_or(default_open)
    }

    fn toggle_details(&mut self, key: String, default_open: bool) {
        let next = !self.is_details_open(&key, default_open);
        self.details_open.insert(key, next);
    }

    fn image(&self, url: &str) -> Option<(Arc<RenderImage>, f32, f32)> {
        match self.images.get(url) {
            Some(ImageState::Ready(entry)) => {
                let (w, h) = fit_dimensions(entry.width, entry.height);
                Some((entry.image.clone(), w, h))
            }
            _ => None,
        }
    }

    fn is_failed(&self, url: &str) -> bool {
        match self.images.get(url) {
            Some(ImageState::Failed(epoch) | ImageState::Evicted(epoch)) => {
                *epoch == self.navigation_epoch
            }
            _ => false,
        }
    }

    fn needs_fetch(&self, url: &str) -> bool {
        if self.scheduled_urls.contains(url) {
            return false;
        }
        match self.images.get(url) {
            None => true,
            Some(ImageState::Failed(epoch) | ImageState::Evicted(epoch)) => {
                *epoch != self.navigation_epoch
            }
            _ => false,
        }
    }

    fn mark_scheduled(&mut self, url: &str) -> Option<u64> {
        if !self.needs_fetch(url) {
            return None;
        }
        self.scheduled_urls.insert(url.to_string());
        Some(self.navigation_epoch)
    }

    fn want(&mut self, url: &str, epoch: u64) -> Vec<(String, u64)> {
        if epoch != self.navigation_epoch {
            return Vec::new();
        }
        self.scheduled_urls.remove(url);
        let can_queue = match self.images.get(url) {
            None => true,
            Some(ImageState::Failed(e) | ImageState::Evicted(e)) => *e != self.navigation_epoch,
            _ => false,
        };
        if can_queue && safe_remote_image_url(url).is_some() {
            self.images.insert(url.to_string(), ImageState::Waiting);
            self.queue.push_back(url.to_string());
        }
        self.start_pending()
    }

    fn finished(
        &mut self,
        url: &str,
        fetch_epoch: u64,
        decoded: Option<Favicon>,
    ) -> Vec<(String, u64)> {
        self.running = self.running.saturating_sub(1);
        match decoded {
            Some(favicon) => {
                let (width, height) = (favicon.image.width(), favicon.image.height());
                let image = favicon_to_render_image(favicon);
                self.images.insert(
                    url.to_string(),
                    ImageState::Ready(CachedImage {
                        image,
                        width,
                        height,
                    }),
                );
                self.order.push_back(url.to_string());
                self.evict_excess();
            }
            None => {
                if matches!(self.images.get(url), Some(ImageState::Loading)) {
                    self.images
                        .insert(url.to_string(), ImageState::Failed(fetch_epoch));
                }
            }
        }
        self.start_pending()
    }

    fn start_pending(&mut self) -> Vec<(String, u64)> {
        let mut started = Vec::new();
        let epoch = self.navigation_epoch;
        while self.running < MAX_IN_FLIGHT_IMAGES
            && let Some(url) = self.queue.pop_front()
        {
            self.images.insert(url.clone(), ImageState::Loading);
            self.running += 1;
            started.push((url, epoch));
        }
        started
    }

    fn evict_excess(&mut self) {
        let epoch = self.navigation_epoch;
        while self.order.len() > MAX_CACHED_IMAGES {
            if let Some(oldest) = self.order.pop_front()
                && matches!(self.images.get(&oldest), Some(ImageState::Ready(_)))
            {
                self.images.insert(oldest, ImageState::Evicted(epoch));
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn insert_test_image(&mut self, url: &str, favicon: Favicon) {
        let (width, height) = (favicon.image.width(), favicon.image.height());
        let image = favicon_to_render_image(favicon);
        self.images.insert(
            url.to_string(),
            ImageState::Ready(CachedImage {
                image,
                width,
                height,
            }),
        );
    }
}

pub(crate) fn favicon_to_render_image(favicon: Favicon) -> Arc<RenderImage> {
    let mut pixels = favicon.image;
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new([image::Frame::new(pixels)]))
}

fn fit_dimensions(width: u32, height: u32) -> (f32, f32) {
    let (mut w, mut h) = (width.max(1) as f32, height.max(1) as f32);
    if w > MAX_RENDER_WIDTH {
        let scale = MAX_RENDER_WIDTH / w;
        w *= scale;
        h *= scale;
    }
    if h > MAX_RENDER_HEIGHT {
        let scale = MAX_RENDER_HEIGHT / h;
        w *= scale;
        h *= scale;
    }
    (w.max(1.0), h.max(1.0))
}

fn spawn_image_fetches(urls: Vec<(String, u64)>, cx: &mut App) {
    if !cx
        .try_global::<crate::runtime::Runtime>()
        .is_some_and(crate::runtime::Runtime::has_io_reactor)
    {
        return;
    }
    for (url, fetch_epoch) in urls {
        let fetch_url = url.clone();
        let rx = crate::runtime::Runtime::global(cx).spawn(async move {
            fetch_image_with_limits(&fetch_url, None, ImageLimits::MARKDOWN)
                .await
                .ok()
        });
        cx.spawn(async move |cx| {
            let decoded = rx.await.ok().flatten();
            cx.update(|cx| {
                let next =
                    cx.default_global::<MarkdownMediaState>()
                        .finished(&url, fetch_epoch, decoded);
                spawn_image_fetches(next, cx);
                cx.refresh_windows();
            });
        })
        .detach();
    }
}

fn schedule_remote_image(url: String, cx: &mut App) {
    if !cx
        .try_global::<crate::runtime::Runtime>()
        .is_some_and(crate::runtime::Runtime::has_io_reactor)
    {
        return;
    }
    let state = cx.default_global::<MarkdownMediaState>();
    let Some(epoch) = state.mark_scheduled(&url) else {
        return;
    };
    cx.defer(move |cx| {
        let started = cx.default_global::<MarkdownMediaState>().want(&url, epoch);
        spawn_image_fetches(started, cx);
    });
}

struct SuppressedMedia {
    block: bool,
}

fn media_label(node: &markdown_ast::Node) -> Option<String> {
    match node {
        markdown_ast::Node::Image(image) => Some(format!(
            "Image: {}",
            image.alt.chars().take(200).collect::<String>()
        )),
        markdown_ast::Node::ImageReference(image) => Some(format!(
            "Image: {}",
            image.alt.chars().take(200).collect::<String>()
        )),
        markdown_ast::Node::Html(html) => Some(safe_html_fallback(&html.value)),
        _ => None,
    }
}

fn safe_html_fallback(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("<!--") && trimmed.ends_with("-->") {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "<br>" | "<br/>" | "<br />") {
        return " · ".to_string();
    }
    if matches!(
        lower.as_str(),
        "<sub>"
            | "</sub>"
            | "<sup>"
            | "</sup>"
            | "<strong>"
            | "</strong>"
            | "<em>"
            | "</em>"
            | "<picture>"
            | "</picture>"
    ) || lower.starts_with("<source ")
    {
        return String::new();
    }
    "HTML content omitted".into()
}

impl MarkdownPlugin for SuppressedMedia {
    fn is_block(&self) -> bool {
        self.block
    }
    fn name(&self) -> &str {
        if self.block {
            "buddy-safe-block"
        } else {
            "buddy-safe-inline"
        }
    }
    fn parse(
        &self,
        node: &markdown_ast::Node,
        _: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        media_label(node).map(|label| MarkdownNode::new(self.name(), ()).text(label))
    }
}

fn web_link(value: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(value).ok()?;
    (matches!(parsed.scheme(), "http" | "https")
        && parsed.host_str().is_some()
        && parsed.username().is_empty()
        && parsed.password().is_none())
    .then(|| parsed.to_string())
}

fn base_markdown_view(id: impl Into<ElementId>, source: String) -> impl IntoElement {
    TextView::markdown(id, source)
        .selectable(true)
        .style(TextViewStyle::default().code_block(StyleRefinement::default().pt(px(44.))))
        .code_block_actions(|block, _, cx| {
            let code = block.code();
            h_flex()
                .gap_2()
                .children(block.lang().filter(|lang| !lang.is_empty()).map(|lang| {
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(lang)
                }))
                .child(
                    Button::new(("buddy-copy-code", block.span.map_or(0, |span| span.start)))
                        .small()
                        .label("Copy code")
                        .accessibility_label("Copy code")
                        .tab_stop(true)
                        .disabled(code.is_empty())
                        .on_click(move |_, _, cx| {
                            if !code.is_empty() {
                                // Match Electron's pre/code text, including its final newline.
                                cx.write_to_clipboard(ClipboardItem::new_string(format!(
                                    "{code}\n"
                                )));
                            }
                        }),
                )
        })
        .markdown_extensions(
            MarkdownExtensions::default()
                .plugin(SuppressedMedia { block: true })
                .plugin(SuppressedMedia { block: false })
                .parser_revision(1),
        )
        .on_link_click(|url, _, _, cx| {
            if let Some(url) = web_link(url) {
                cx.open_url(&url);
            }
        })
}

/// Advance the media epoch on navigation or explicit refresh so images evicted
/// to cap RAM on another view can be loaded again when revisited.
pub(crate) fn advance_media_epoch(cx: &mut App) {
    if cx.has_global::<MarkdownMediaState>() {
        cx.global_mut::<MarkdownMediaState>().advance_epoch();
    }
}

/// Render assistant Markdown (Copilot, Crew, Saved Results): expands `:emoji:`
/// shortcodes and renders safe collapsible `<details>/<summary>` sections while
/// strictly suppressing automatic remote image requests (per `NATIVE-COPILOT.md`).
pub(crate) fn response(id: impl Into<ElementId>, source: String) -> AnyElement {
    render_markdown_document(id, source, false)
}

/// Render GitHub Markdown (PR bodies, comments, reviews, issues): expands
/// `:emoji:` shortcodes, renders collapsible `<details>/<summary>` sections, and
/// loads validated public remote images through the SSRF-hardened decoder.
pub(crate) fn github_response(id: impl Into<ElementId>, source: String) -> AnyElement {
    render_markdown_document(id, source, true)
}

fn render_markdown_document(
    id: impl Into<ElementId>,
    source: String,
    allow_remote_images: bool,
) -> AnyElement {
    let element_id: ElementId = id.into();
    let id_key = match &element_id {
        ElementId::Name(name) => name.to_string(),
        other => format!("{other:?}"),
    };
    let blocks = parse_rich_blocks(&source, allow_remote_images);
    if blocks.len() == 1
        && let RichBlock::Markdown(md) = &blocks[0]
    {
        return base_markdown_view(element_id, expand_emoji_shortcodes(md)).into_any_element();
    }
    if blocks.is_empty() {
        return base_markdown_view(element_id, expand_emoji_shortcodes(&source)).into_any_element();
    }
    render_rich_blocks(id_key, blocks, 0, allow_remote_images)
}

fn render_rich_blocks(
    id_key: String,
    blocks: Vec<RichBlock>,
    depth: usize,
    allow_remote_images: bool,
) -> AnyElement {
    let mut container = v_flex().gap_2();
    for (idx, block) in blocks.into_iter().enumerate() {
        match block {
            RichBlock::Markdown(md) => {
                container = container.child(base_markdown_view(
                    format!("{id_key}-b-{depth}-{idx}"),
                    expand_emoji_shortcodes(&md),
                ));
            }
            RichBlock::Image { url, alt, link_url } => {
                container = container.child(render_safe_image(
                    format!("{id_key}-img-{depth}-{idx}"),
                    url,
                    alt,
                    link_url,
                ));
            }
            RichBlock::Details {
                summary,
                body,
                default_open,
            } => {
                let details_key = format!("{id_key}:d:{depth}:{idx}:{summary}");
                container = container.child(render_details_block(
                    format!("{id_key}-details-{depth}-{idx}"),
                    details_key,
                    summary,
                    body,
                    default_open,
                    depth,
                    allow_remote_images,
                ));
            }
        }
    }
    container.into_any_element()
}

fn render_safe_image(id: String, url: String, alt: String, link_url: Option<String>) -> AnyElement {
    SafeMarkdownImage {
        id,
        url,
        alt,
        link_url,
    }
    .into_any_element()
}

#[derive(gpui_kit::IntoElement)]
struct SafeMarkdownImage {
    id: String,
    url: String,
    alt: String,
    link_url: Option<String>,
}

impl gpui_kit::RenderOnce for SafeMarkdownImage {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ready = cx
            .try_global::<MarkdownMediaState>()
            .and_then(|s| s.image(&self.url));
        let open_target = self.link_url.clone().unwrap_or_else(|| self.url.clone());
        let open_label = if self.link_url.is_some() {
            "Open link"
        } else {
            "Open image"
        };
        if let Some((render_image, w, h)) = ready {
            let show_footer = !self.alt.is_empty() || self.link_url.is_some();
            return v_flex()
                .gap_1()
                .child(
                    img(render_image)
                        .w(px(w))
                        .h(px(h))
                        .max_w_full()
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(cx.theme().border),
                )
                .children(show_footer.then(|| {
                    h_flex()
                        .items_center()
                        .gap_2()
                        .children((!self.alt.is_empty()).then(|| {
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(self.alt.clone())
                        }))
                        .child(
                            Button::new(format!("{}-open", self.id))
                                .xsmall()
                                .label(open_label)
                                .on_click(move |_, _, cx| cx.open_url(&open_target)),
                        )
                }))
                .into_any_element();
        }

        let failed = cx
            .try_global::<MarkdownMediaState>()
            .is_some_and(|s| s.is_failed(&self.url));
        if !failed
            && cx
                .try_global::<MarkdownMediaState>()
                .is_none_or(|s| s.needs_fetch(&self.url))
        {
            schedule_remote_image(self.url.clone(), cx);
        }

        let label = if self.alt.is_empty() {
            if failed {
                "Image unavailable".to_string()
            } else {
                "Loading image…".to_string()
            }
        } else if failed {
            format!("Image: {}", self.alt)
        } else {
            format!("Loading image: {}", self.alt)
        };
        h_flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded(px(4.0))
            .bg(cx.theme().secondary)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .child(
                Button::new(format!("{}-open-fallback", self.id))
                    .xsmall()
                    .label(if self.link_url.is_some() {
                        "Open link"
                    } else {
                        "Open"
                    })
                    .on_click(move |_, _, cx| cx.open_url(&open_target)),
            )
            .into_any_element()
    }
}

fn render_details_block(
    id: String,
    details_key: String,
    summary: String,
    body: String,
    default_open: bool,
    depth: usize,
    allow_remote_images: bool,
) -> AnyElement {
    DetailsBlockElement {
        id,
        details_key,
        summary,
        body,
        default_open,
        depth,
        allow_remote_images,
    }
    .into_any_element()
}

#[derive(gpui_kit::IntoElement)]
struct DetailsBlockElement {
    id: String,
    details_key: String,
    summary: String,
    body: String,
    default_open: bool,
    depth: usize,
    allow_remote_images: bool,
}

impl gpui_kit::RenderOnce for DetailsBlockElement {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let open = cx
            .try_global::<MarkdownMediaState>()
            .map_or(self.default_open, |state| {
                state.is_details_open(&self.details_key, self.default_open)
            });
        let toggle_key = self.details_key.clone();
        let default_open = self.default_open;
        let chevron = if open { "▼" } else { "▶" };
        let mut card = v_flex()
            .gap_2()
            .p_2()
            .rounded(px(6.0))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .child(
                h_flex().items_center().child(
                    Button::new(format!("{}-toggle", self.id))
                        .small()
                        .label(format!("{chevron} {}", self.summary))
                        .on_click(move |_, window, cx| {
                            cx.default_global::<MarkdownMediaState>()
                                .toggle_details(toggle_key.clone(), default_open);
                            window.refresh();
                        }),
                ),
            );
        if open && !self.body.trim().is_empty() {
            let body_el = if self.depth < MAX_DETAILS_DEPTH {
                let inner_blocks = parse_rich_blocks(&self.body, self.allow_remote_images);
                if inner_blocks.len() == 1
                    && let RichBlock::Markdown(md) = &inner_blocks[0]
                {
                    base_markdown_view(format!("{}-body", self.id), expand_emoji_shortcodes(md))
                        .into_any_element()
                } else if !inner_blocks.is_empty() {
                    render_rich_blocks(
                        format!("{}-inner", self.id),
                        inner_blocks,
                        self.depth + 1,
                        self.allow_remote_images,
                    )
                } else {
                    base_markdown_view(
                        format!("{}-body", self.id),
                        expand_emoji_shortcodes(&self.body),
                    )
                    .into_any_element()
                }
            } else {
                base_markdown_view(
                    format!("{}-body", self.id),
                    expand_emoji_shortcodes(&self.body),
                )
                .into_any_element()
            };
            card = card.child(div().pl_2().child(body_el));
        }
        card
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emoji_shortcodes_table_is_strictly_sorted() {
        for pair in EMOJI_SHORTCODES.windows(2) {
            assert!(
                pair[0].0 < pair[1].0,
                "EMOJI_SHORTCODES out of order: {:?} >= {:?}",
                pair[0].0,
                pair[1].0
            );
        }
    }

    #[test]
    fn emoji_shortcodes_expand_in_prose_but_not_code_paths_or_urls() {
        let input = "Ship it :rocket: :white_check_mark: (`:rocket:` stays) std::fmt::Display https://example.com:8080/a:rocket:b\n```rust\nlet s = \":rocket:\";\n```\n\n    let indented = \":rocket:\";\n\nDone :tada:";
        let expanded = expand_emoji_shortcodes(input);
        assert!(expanded.contains("Ship it 🚀 ✅ (`:rocket:` stays)"));
        assert!(expanded.contains("std::fmt::Display"));
        assert!(expanded.contains("https://example.com:8080/a:rocket:b"));
        assert!(expanded.contains("let s = \":rocket:\";"));
        assert!(expanded.contains("    let indented = \":rocket:\";"));
        assert!(expanded.ends_with("Done 🎉"));
    }

    #[test]
    fn html_comments_never_extract_images_and_inline_safe_img_tags_preserve_text() {
        let commented = "Café 界 🚀\n<!--\n![tracker](https://example.com/pixel.png)\n<img src=\"https://example.com/pixel2.png\">\n-->\nInline <!-- ![hidden](https://example.com/hidden.png) --> See <img src=\"https://example.com/badge.png\" alt=\"Badge\"> after.";
        let blocks = parse_rich_blocks(commented, true);
        let images: Vec<_> = blocks
            .iter()
            .filter_map(|b| match b {
                RichBlock::Image { url, alt, link_url } => {
                    Some((url.as_str(), alt.as_str(), link_url.as_deref()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            images,
            vec![("https://example.com/badge.png", "Badge", None)]
        );
        assert!(
            blocks
                .iter()
                .any(|b| matches!(b, RichBlock::Markdown(t) if t.contains("See ")))
        );
        assert!(
            blocks
                .iter()
                .any(|b| matches!(b, RichBlock::Markdown(t) if t.contains(" after.")))
        );
    }

    #[test]
    fn quoted_code_fences_linked_images_copilot_suppression_and_unclosed_details() {
        // Quoted fenced code blocks suppress both image extraction and emoji expansion.
        let quoted = "> ```md\n> ![example](https://example.com/quoted.png)\n> :rocket:\n> ```\n";
        assert!(
            parse_rich_blocks(quoted, true)
                .iter()
                .all(|b| !matches!(b, RichBlock::Image { .. }))
        );
        assert!(expand_emoji_shortcodes(quoted).contains(":rocket:"));

        // Linked images preserve their enclosing link URL without splitting `[` / `](...)`.
        let linked = "Status: [![CI](https://example.com/ci.png)](https://ci.example.com/run/9) ok";
        let blocks = parse_rich_blocks(linked, true);
        assert_eq!(
            blocks,
            vec![
                RichBlock::Markdown("Status: ".into()),
                RichBlock::Image {
                    url: "https://example.com/ci.png".into(),
                    alt: "CI".into(),
                    link_url: Some("https://ci.example.com/run/9".into()),
                },
                RichBlock::Markdown(" ok".into()),
            ]
        );

        // Copilot mode (`allow_remote_images = false`) never extracts remote images.
        assert!(
            parse_rich_blocks("![shot](https://example.com/a.png)", false)
                .iter()
                .all(|b| !matches!(b, RichBlock::Image { .. }))
        );

        // Many unclosed `<details>` tags finish in linear time without creating Details blocks.
        let unclosed = "<details>\n".repeat(400);
        let unclosed_blocks = parse_rich_blocks(&unclosed, true);
        assert!(
            unclosed_blocks
                .iter()
                .all(|b| !matches!(b, RichBlock::Details { .. }))
        );
    }

    #[test]
    fn evicted_markdown_images_stay_marked_in_same_epoch_and_reload_after_navigation() {
        use buddy_core::bookmarks::favicon::Format;
        let mut state = MarkdownMediaState::default();
        let make_icon = || Favicon {
            format: Format::Png,
            image: image::RgbaImage::from_pixel(2, 2, image::Rgba([1, 2, 3, 255])),
        };
        for i in 0..=MAX_CACHED_IMAGES {
            let url = format!("https://example.com/img-{i}.png");
            let epoch = state.navigation_epoch;
            state.want(&url, epoch);
            state.finished(&url, epoch, Some(make_icon()));
        }
        let evicted = "https://example.com/img-0.png";
        let epoch0 = state.navigation_epoch;
        // Same epoch: does not refetch in a loop.
        assert!(state.image(evicted).is_none());
        assert!(!state.needs_fetch(evicted));
        assert!(state.is_failed(evicted));
        assert!(state.want(evicted, epoch0).is_empty());

        // Transient failure stays failed in the same epoch and retries after navigation/refresh.
        let flaky = "https://example.com/flaky.png";
        assert_eq!(state.want(flaky, epoch0), vec![(flaky.to_string(), epoch0)]);
        state.finished(flaky, epoch0, None);
        assert!(state.is_failed(flaky));
        assert!(!state.needs_fetch(flaky));

        // Fill in-flight slots + queue extra URLs from the old view.
        for i in 0..(MAX_IN_FLIGHT_IMAGES + 3) {
            let url = format!("https://example.com/old-{i}.png");
            state.want(&url, epoch0);
        }
        assert_eq!(state.queue.len(), 3);

        // After navigation/refresh advances epoch: stale queue is dropped, stale deferred
        // requests are ignored, and both evicted and failed images become retryable.
        state.advance_epoch();
        let epoch1 = state.navigation_epoch;
        assert!(state.queue.is_empty());
        assert!(
            state
                .want("https://example.com/stale.png", epoch0)
                .is_empty()
        );
        assert!(state.needs_fetch(evicted));
        assert!(!state.is_failed(evicted));
        assert!(state.needs_fetch(flaky));
        assert!(!state.is_failed(flaky));

        // Finishing an old in-flight fetch starts the new view's queued image, not old ones.
        state.want(evicted, epoch1);
        let next = state.finished("https://example.com/old-0.png", epoch0, None);
        assert_eq!(next, vec![(evicted.to_string(), epoch1)]);
        // Old-epoch failure does not mark the URL failed in the new epoch.
        assert!(!state.is_failed("https://example.com/old-0.png"));
    }

    #[test]
    fn unicode_angle_brackets_escaped_markers_list_fences_and_balanced_parens_work_safely() {
        // Multibyte UTF-8 immediately after `<` on a line with an image marker must not panic.
        let unicode_line = "See <界> and <🎉> plus ![ok](https://example.com/a_(1).png)";
        let blocks = parse_rich_blocks(unicode_line, true);
        assert_eq!(
            blocks,
            vec![
                RichBlock::Markdown("See <界> and <🎉> plus ".into()),
                RichBlock::Image {
                    url: "https://example.com/a_(1).png".into(),
                    alt: "ok".into(),
                    link_url: None,
                },
            ]
        );

        // Balanced parentheses in linked image destinations stay intact.
        let linked = "[![wiki](https://example.com/Rust_(lang).png)](https://example.com/page_(2))";
        assert_eq!(
            parse_rich_blocks(linked, true),
            vec![RichBlock::Image {
                url: "https://example.com/Rust_(lang).png".into(),
                alt: "wiki".into(),
                link_url: Some("https://example.com/page_(2)".into()),
            }]
        );

        // Backslash-escaped image markers and list-item fenced code blocks stay literal.
        let literal = concat!(
            "Escaped \\![not-img](https://example.com/esc1.png) and \\<img src=\"https://example.com/esc2.png\">\n",
            "- ```markdown\n",
            "  ![in-list-fence](https://example.com/list.png)\n",
            "  ```\n",
            "1. ```html\n",
            "   <img src=\"https://example.com/ordered.png\">\n",
            "   ```\n"
        );
        assert!(
            parse_rich_blocks(literal, true)
                .iter()
                .all(|b| !matches!(b, RichBlock::Image { .. }))
        );
    }

    #[test]
    fn multiline_code_spans_reference_links_and_unterminated_img_tags_are_handled_safely() {
        // Multiline inline code span suppresses image extraction across lines,
        // while a real image after the closing backtick is still extracted.
        let multiline_code = concat!(
            "See `multiline code\n",
            "![in-code](https://example.com/secret.png)\n",
            "<img src=\"https://example.com/secret2.png\">\n",
            "end` and ![after](https://example.com/after.png)\n"
        );
        let images: Vec<_> = parse_rich_blocks(multiline_code, true)
            .into_iter()
            .filter_map(|b| match b {
                RichBlock::Image { url, .. } => Some(url),
                _ => None,
            })
            .collect();
        assert_eq!(images, vec!["https://example.com/after.png"]);

        // Link reference definitions defined below a screenshot stay attached to
        // the Markdown fragment above the screenshot.
        let ref_doc = concat!(
            "Read [the guide][guide] first.\n\n",
            "![shot](https://example.com/shot.png)\n\n",
            "[guide]: https://example.com/guide\n"
        );
        let blocks = parse_rich_blocks(ref_doc, true);
        assert!(matches!(
            &blocks[0],
            RichBlock::Markdown(md)
                if md.contains("[the guide][guide]")
                    && md.contains("[guide]: https://example.com/guide")
        ));

        // Adversarial repeated unterminated `<img` / `![` openers finish in linear time.
        let many_imgs = "<img src=\"x\" ".repeat(10_000);
        assert!(
            parse_rich_blocks(&many_imgs, true)
                .iter()
                .all(|b| !matches!(b, RichBlock::Image { .. }))
        );
        let many_open_imgs_with_gt = format!("{} >", "<img ".repeat(10_000));
        assert!(
            parse_rich_blocks(&many_open_imgs_with_gt, true)
                .iter()
                .all(|b| !matches!(b, RichBlock::Image { .. }))
        );
        let many_md = "![a](".repeat(10_000);
        assert!(
            parse_rich_blocks(&many_md, true)
                .iter()
                .all(|b| !matches!(b, RichBlock::Image { .. }))
        );
    }

    #[test]
    fn gfm_tables_selective_ref_defs_inline_details_and_unquoted_img_attrs_work() {
        // Images inside GFM tables stay inside the single table block so pipes do not shatter.
        let table = concat!(
            "| Col | Shot | Note |\n",
            "| --- | :---: | --- |\n",
            "| A | ![x](https://example.com/x.png) | ok |\n",
            "| B | none | still table |\n"
        );
        let table_blocks = parse_rich_blocks(table, true);
        assert_eq!(table_blocks.len(), 1);
        assert!(matches!(&table_blocks[0], RichBlock::Markdown(md) if md.contains("| B | none |")));

        // Reference definitions are selectively attached and bounded linearly (never quadratic).
        let mut big = String::new();
        for i in 0..500 {
            big.push_str(&format!("a![i](https://example.com/{i}.png)"));
        }
        big.push_str("\n\n");
        for i in 0..200 {
            big.push_str(&format!("[unused-{i}]: https://example.com/u/{i}\n"));
        }
        let big_blocks = parse_rich_blocks(&big, true);
        let total_md_len: usize = big_blocks
            .iter()
            .map(|b| match b {
                RichBlock::Markdown(m) => m.len(),
                _ => 0,
            })
            .sum();
        assert!(total_md_len < big.len() * 2);

        // Reference-style image does not swallow a following ordinary link.
        let ref_img_then_link = "![Build][badge] [Docs](https://example.com/docs)";
        assert!(
            parse_rich_blocks(ref_img_then_link, true)
                .iter()
                .all(|b| !matches!(b, RichBlock::Image { .. }))
        );

        // Unquoted HTML `<img src=https://...>` preserves the full URL including slashes.
        let unquoted_img = "<img src=https://example.com/a/b.png alt=Demo/>";
        assert_eq!(
            parse_rich_blocks(unquoted_img, true),
            vec![RichBlock::Image {
                url: "https://example.com/a/b.png".into(),
                alt: "Demo".into(),
                link_url: None,
            }]
        );

        // Inline-code `<details>` mention does not break a later real disclosure,
        // and trailing text after `</details>` on the same line is preserved.
        let details_md = concat!(
            "Use `<details>` in prose.\n\n",
            "<details>\n<summary>Real</summary>\n\nInside\n</details> Follow-up note.\n"
        );
        let d_blocks = parse_rich_blocks(details_md, true);
        assert!(
            d_blocks
                .iter()
                .any(|b| matches!(b, RichBlock::Details { summary, .. } if summary == "Real"))
        );
        assert!(
            d_blocks
                .iter()
                .any(|b| matches!(b, RichBlock::Markdown(m) if m.contains("Follow-up note.")))
        );
    }

    #[test]
    fn only_explicit_web_links_can_open() {
        for value in [
            "file:///private",
            "javascript:alert(1)",
            "data:text/plain,private",
            "command:run",
            "https://user:secret@example.com",
        ] {
            assert!(web_link(value).is_none());
        }
        assert_eq!(
            web_link("https://github.com/owner/repo"),
            Some("https://github.com/owner/repo".into())
        );
    }

    #[test]
    fn safe_remote_images_accept_public_https_and_reject_unsafe_protocols_and_internal_hosts() {
        assert_eq!(
            safe_remote_image_url("https://github.com/user-attachments/assets/abc-123"),
            Some("https://github.com/user-attachments/assets/abc-123".into())
        );
        for unsafe_url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:image/png;base64,iVBORw0KGgo=",
            "http://127.0.0.1:8080/secret.png",
            "http://localhost/secret.png",
            "http://169.254.169.254/latest/meta-data",
            "http://10.0.0.1/internal.png",
            "https://user:pass@example.com/img.png",
        ] {
            assert!(
                safe_remote_image_url(unsafe_url).is_none(),
                "expected rejection for {unsafe_url}"
            );
        }
    }

    #[test]
    fn parse_rich_blocks_extracts_details_and_safe_images_while_keeping_unsafe_html_suppressed() {
        let md = "Intro :rocket:\n\n![Screenshot](https://example.com/shot.png)\n\n![Bad](javascript:alert(1))\n\n<details>\n<summary><strong>1 open issue</strong></summary>\n\n- Fixed item\n</details>\n\n<script>alert(1)</script>";
        let blocks = parse_rich_blocks(md, true);
        assert_eq!(blocks.len(), 5);
        assert!(matches!(&blocks[0], RichBlock::Markdown(t) if t.contains("Intro :rocket:")));
        assert_eq!(
            blocks[1],
            RichBlock::Image {
                url: "https://example.com/shot.png".into(),
                alt: "Screenshot".into(),
                link_url: None,
            }
        );
        // Unsafe image stays inside Markdown so SuppressedMedia replaces it safely.
        assert!(matches!(&blocks[2], RichBlock::Markdown(t) if t.contains("javascript:alert(1)")));
        assert_eq!(
            blocks[3],
            RichBlock::Details {
                summary: "1 open issue".into(),
                body: "- Fixed item".into(),
                default_open: false,
            }
        );
        // Raw <script> stays inside Markdown where SuppressedMedia omits HTML.
        assert!(matches!(&blocks[4], RichBlock::Markdown(t) if t.contains("<script>")));
    }

    #[test]
    fn remote_images_and_raw_html_inside_textview_become_literal_labels() {
        let image = markdown_ast::Node::Image(markdown_ast::Image {
            alt: "Synthetic 界".into(),
            url: "https://private.invalid/tracker".into(),
            title: None,
            position: None,
        });
        assert_eq!(media_label(&image), Some("Image: Synthetic 界".into()));
        let html = markdown_ast::Node::Html(markdown_ast::Html {
            value: "<script>alert(1)</script>".into(),
            position: None,
        });
        assert_eq!(media_label(&html), Some("HTML content omitted".into()));
    }

    #[gpui_kit::test]
    fn details_block_toggles_open_and_closed_and_renders_cached_image(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use buddy_core::bookmarks::favicon::Format;
        use gpui_kit::AppContext as _;
        use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};

        let source = "Check :white_check_mark:\n\n![Demo shot](https://example.com/demo.png)\n\n<details>\n<summary><strong>Hidden notes</strong></summary>\n\n```rust\nlet x = 1;\n```\n</details>";
        let (handle, _) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                crate::theme::install(&buddy_core::config::AppConfig::default(), cx);
                let mut state = MarkdownMediaState::default();
                state.insert_test_image(
                    "https://example.com/demo.png",
                    Favicon {
                        format: Format::Png,
                        image: image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 128, 255, 255])),
                    },
                );
                cx.set_global(state);
                gpui_kit::open_window(Default::default(), cx, move |_window, cx| {
                    cx.new(|_| {
                        struct Host(String);
                        impl gpui_kit::Render for Host {
                            fn render(
                                &mut self,
                                _: &mut Window,
                                _: &mut gpui_kit::Context<Self>,
                            ) -> impl IntoElement {
                                github_response("md-rich-test", self.0.clone())
                            }
                        }
                        Host(source.to_string())
                    })
                })
            }))
            .unwrap();

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            // Image rendered (Open image button present), details initially collapsed (no Copy code button yet).
            assert!(!window.find_all_by_label("Open image").is_empty());
            assert!(!window.find_all_by_label("▶ Hidden notes").is_empty());
            assert!(window.find_all_by_label("Copy code").is_empty());

            // Click summary to expand <details>.
            window.click("md-rich-test-details-0-2-toggle", cx);
            window.render_frame(cx);
            assert!(!window.find_all_by_label("▼ Hidden notes").is_empty());
            assert_eq!(window.find_all_by_label("Copy code").len(), 1);

            // Click again to collapse <details>.
            window.click("md-rich-test-details-0-2-toggle", cx);
            window.render_frame(cx);
            assert!(!window.find_all_by_label("▶ Hidden notes").is_empty());
            assert!(window.find_all_by_label("Copy code").is_empty());
        })
        .unwrap();
    }
}
