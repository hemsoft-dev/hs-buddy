//! `tabsOpened` for explicit view opens across the native shell, matching
//! Electron's `openTab` callback (`useAppSessionStats.ts` `trackViewOpen`),
//! including the Dashboard opened at launch, activity-bar direct views
//! (Dashboard, Bookmarks, Ralph, Terminal, Tempo), dashboard/status targets,
//! GitHub handoffs, Copilot/Automation/Todoist/Ralph/Crew/Insights view opens,
//! and folder opens. Tab switches, Back and Forward, restored tabs, refreshes,
//! and assistant panel toggles are not opens.
//!
//! Without the global nothing is sent, so view tests never reach Convex.
use std::rc::Rc;

use gpui_kit::{App, Global};

use crate::runtime::Runtime;

pub(crate) struct ViewOpens(pub Rc<dyn Fn(&App)>);

impl Global for ViewOpens {}

/// The app's recorder: one content-free increment per open, never replayed.
pub(crate) fn install(cx: &mut App) {
    cx.set_global(ViewOpens(Rc::new(|cx| {
        let url = buddy_core::convex_data::convex_url();
        Runtime::global(cx).spawn_detached(async move {
            if buddy_core::stats::tab_activity::record(&url).await.is_err() {
                log::debug!("A view open was not confirmed; it will not be replayed");
            }
        });
    })));
}

pub(crate) fn record(cx: &App) {
    if let Some(ViewOpens(record)) = cx.try_global::<ViewOpens>() {
        record(cx);
    }
}
