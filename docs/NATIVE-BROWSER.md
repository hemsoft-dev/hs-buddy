# Native embedded browser

Bookmarks in Buddy Native open as tabs inside the Bookmarks section, beside the
bookmark list: click a card, or its Open in tab button (Open externally sends it to
the system browser instead). Each tab shows the page on the operating system's own web engine:
WebView2 on Windows, WKWebView on macOS, and WebKitGTK on Linux under X11.

## Tabs

The tab strip starts with Bookmarks (the list) followed by one tab per open page.
The Bookmarks sidebar remains visible and toggleable alongside active browser tabs so you
can open another bookmark or jump back to a category without leaving the tab strip.
A tab's toolbar has history-aware Back and Forward buttons, a Stop/Reload toggle
(Stop loading while a load is active, Reload or Try again otherwise), the page address,
a Find in page toggle (`Ctrl+F` / `Cmd+F`), zoom out, the zoom level, zoom in, and Open
externally. Closing a tab selects its neighbor; closing the last one returns to the list.
Up to 20 tabs can be open, as many as a restart restores; opening another asks you to close
one first.

Open tabs, their titles, the selected tab (or the list) and the zoom level are saved in the
configuration (`native.browser`) and restored at the next start. A tab follows its page's
address, including route changes a page makes without loading a new document
(`history.pushState`, `#` links); Buddy reads it once a second. A restored tab
starts its page only when it is first shown. Cookies and site storage live in the
app's own profile, `browser-profile` beside the configuration file, so an isolated
`BUDDY_CONFIG_PATH` run never touches the real one. Electron's
`persist:browser` cookies don't carry over: the engines differ.

The tabs are buttons, so Tab reaches them and Enter or Space selects one. As in
Electron, Ctrl+Tab and Ctrl+Shift+Tab move to the next or previous tab (the
bookmark list included) and Ctrl+F4 closes the selected page. These shortcuts work
both when Buddy has focus and when a loaded web page has focus: WebKitGTK on
Linux X11, WebView2 `AcceleratorKeyPressed` on Windows, and a local AppKit keyDown
monitor on macOS forward Buddy's claimed shortcuts back to Buddy while leaving
all other page input untouched.

Alt+= or Alt++ zooms the shown page in and Alt+- zooms it out, the same 10% step as
the toolbar buttons; on macOS the keys are Option+= and Option+-. As in Electron,
which listens on its window while a page tab is mounted, the keys work wherever
Buddy has the keyboard while a page tab is shown, except in the terminal, whose
shell keeps Alt keys. A page that has the keyboard keeps them, as an Electron
webview does, and with the bookmark list or another section shown they reach the
focused field (Option+= still types ≠). So do they on a tab with no page to zoom (a
refused address, or no engine on this system), whose zoom stays as it was and isn't
saved. A bookmark opened from the list leaves the keyboard with the browser, so the
keys work at once, as Electron's window listener does. Electron has no reset key,
and neither does Buddy.

The zoom the keys and buttons set is saved, and each page records the zoom its
engine last took. The toolbar shows the selected page's own zoom (the saved one on a
tab without a page), so it never shows a zoom the page doesn't have. A step starts
from the zoom the toolbar shows and is saved only once the selected page takes it;
if its engine refuses, nothing changes and the tab says why. Pages kept in
background tabs get the new zoom too, and a refusal there blocks nothing. Whenever a
tab is shown and its page's zoom differs from the saved one, the page is asked
again: if it refuses, the toolbar keeps the page's zoom and the tab says why; once
it takes the zoom, that refusal goes. A zoom refusal has its own row beside any
other notice, so it never replaces a notice's offer, such as a refused pop-up's
Open externally.

## What a page may do

The rules are stricter than Electron's embedded tab and match its in-app browser
window. They live in `rust/crates/buddy-core/src/browser.rs`:

- Only `http` and `https` pages load. `file:`, `data:`, `javascript:`, custom
  schemes and `about:` pages other than `blank`/`srcdoc` are refused. A `mailto:`
  link is offered to the mail app with a button; it never opens by itself.
- Local and private addresses are refused by default: `localhost`, `.local`,
  `.internal`, `.home.arpa`, single-label names, loopback, private, link-local
  and carrier-grade NAT ranges (which includes Tailscale), multicast, and IPv4
  written as IPv6. When you directly open a bookmarked localhost, private LAN,
  or Tailscale host, Buddy offers an explicit **Trust `<host>` & open** opt-in
  button, pins that host to its approved IP addresses, and persists the entry in
  `native.browser.trusted_hosts` (reversible from the toolbar's **Trusted local**
  control). Trust is scoped strictly to the single tab opened on that host:
  untrusted public tabs can never navigate, redirect, or iframe to a trusted
  internal host, trusted tabs cannot pivot to any other internal host or rebind
  to a different private IP, and link-local / cloud metadata ranges
  (`169.254.0.0/16`, `fd00:ec2::254`, `fe80::/10`, `0.0.0.0`, multicast) are
  never trustable.
- Every navigation, in the page or in a frame, including a link click or a
  redirect, is decided before the engine sends any request: the scheme and host
  check, then a DNS lookup. If any address the name resolves to is internal, the
  navigation is refused and the tab says why, so a public name pointing at the
  local network can't reach it. The engines ask synchronously (and WebKit doesn't
  say which frame is navigating), so the lookup runs right there, given up after
  3 seconds and remembered for 60 seconds per host. A bookmark or restored tab is
  looked up in the background before it loads, so its own navigation finds the
  answer waiting.
- Frames get the same decision. WebView2 reports frame navigations through a
  separate event, which Buddy registers itself; if it can't, the page isn't
  shown at all.
- A load that hasn't finished after 30 seconds (an engine may report no failed
  connection at all) ends with a notice offering to open the page in your
  browser; a load that finishes later clears it.
- Popups, downloads and every permission request (camera, microphone, location,
  notifications and the rest) are refused, and the tab says what was refused.
  Downloads have no Electron equivalent; the download notice's Open externally
  button (or the toolbar's) is the way to download. A refused pop-up's notice
  offers its address the same way, when the policy admits it.
- Pages get no bridge to the app: no IPC handler, no preload or startup scripts
  injected into documents, no developer tools, and no script-initiated clipboard
  reads (`with_clipboard(false)` stays off on every platform). User-initiated
  copy/cut/paste, safe right-click context menu commands (Back, Forward, Reload,
  Copy, Cut, Paste, Select All, Copy Link, Copy Image; DevTools, Save As, View
  Source, Print, Share, and Open in New Window/Tab are stripped on WebView2),
  and in-page `Ctrl+F` / `Cmd+F` search are enabled while Buddy's claimed
  tab/window shortcuts stay forwarded to Buddy and unsafe browser shortcuts
  (`F12`, `Ctrl+Shift+I/J/C`, `Ctrl+U/S/O/P/N/T/W`) are suppressed. Buddy's
  `Find in page` bar invokes `window.find` in the page's main world with the
  JSON-encoded query text only when the user explicitly searches, so a page that
  overrides `window.find` could observe or alter find queries. Credentials stay
  in the app process; the engines run their pages in their own sandboxed
  processes.

## Platform notes

- **Windows.** GPUI draws through DirectComposition, whose layer covers child
  windows, so Buddy Native starts GPUI without it
  (`GPUI_DISABLE_DIRECT_COMPOSITION=1`, unless already set). Pages need the
  Microsoft Edge WebView2 Runtime, which Windows 11 includes. Without it a tab
  explains that and offers the system browser. WebView2 won't create pages on a
  secondary desktop made with `CreateDesktop` (`0x80070578`, invalid window
  handle), so the browser qualification runs on the runner's own desktop.
- **macOS.** The page draws above the GPUI content. Website data is kept in a
  persistent store keyed from the profile folder.
- **Linux.** Pages are embedded only under X11. Buddy initializes GTK itself and
  drives its event loop from the app. A page is created already visible when
  its tab is showing: WebKitGTK pages created hidden and shown later could stay
  black. On Wayland, `wry 0.57` (`webkitgtk::InnerWebView::new_as_child`)
  delegates unconditionally to X11 and rejects `RawWindowHandle::Wayland` with
  `Error::UnsupportedWindowHandle` because GTK3/WebKitGTK has no cross-process
  Wayland child-surface embedding protocol equivalent to X11 `XReparentWindow`
  (tracked upstream at <https://github.com/tauri-apps/wry/issues/1197>). Buddy
  automatically opens validated pages in the system browser once per tab opened
  in the current session on Wayland (restored tabs from previous sessions wait
  for a manual click) and shows a clear notice with the tracking link and an
  Open externally button. The `.deb` depends on `libwebkit2gtk-4.1-0`,
  `libjavascriptcoregtk-4.1-0`, `libsoup-3.0-0` and `libgtk-3-0t64`; building
  needs `libwebkit2gtk-4.1-dev` and `libgtk-3-dev`.
  When the pointer enters a page, a capture-phase GTK motion controller queues a GPUI pointer update
  after the GTK pump using the current X11 pointer position. This clears Buddy hover and cancels visible or pending
  tooltips without taking pointer input away from the page.
  X11 sends keys to the window under the pointer, so while the pointer rests
  over a page its keys reach the page's GTK window. That window hands Buddy's
  own shortcuts back to Buddy: every app-wide binding (Ctrl+Q, F11, zoom) and the
  tab shortcuts. Every other key, such as typing or Ctrl+C, stays with the page,
  even typing meant for one of Buddy's fields while the pointer rests there.

A page is a native view above the window, so Buddy hides it whenever something
drawn by Buddy would sit under it: another tab, another section, an open menu or a
dialog. Toast notifications can be covered while a page is shown.

## Qualification

For installed-app runs, `BUDDY_BROWSER_TEST_ORIGIN=http://127.0.0.1:<port>/` admits
exactly that loopback origin, and `BUDDY_BROWSER_AUDIT_FILE=<path>` appends one
JSON line per refusal (kind, origin only, reason). Both are honored only when
`BUDDY_CONFIG_PATH` is set.

From `rust/`:

```bash
cargo test -p buddy-core browser
cargo test -p buddy-app browser_view
```

The view tests use a fake engine and resolver and check page start, visibility
across tabs, sections, menus and dialogs, the DNS refusals before a load, the tab
shortcuts, the engine pump stopping with the last page, the no-engine fallback,
session restore (the list selection included) and placement on resize.
