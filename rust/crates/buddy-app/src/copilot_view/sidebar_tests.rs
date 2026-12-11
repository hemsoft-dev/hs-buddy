//! Electron's sidebar "Recent Results" section (`CopilotSidebar.tsx`).
use super::*;
use buddy_core::copilot_backend::ActiveCounts;
use buddy_core::copilot_results::summaries::{ResultSummary, parse_results};
use gpui_kit::test::TestWindowExt as _;

/// `(prompt, status, category, prTitle, createdAt)`, newest first as the
/// backend returns them.
fn rows(values: &[(&str, &str, &str, Option<&str>, f64)]) -> Vec<ResultSummary> {
    let page: Vec<_> = values
        .iter()
        .enumerate()
        .map(|(index, (prompt, status, category, title, created))| {
            let mut row = serde_json::json!({"_id": format!("result-{index}"),
                "promptPreview": prompt, "status": status, "categoryLabel": category,
                "createdAt": created, "hasOutput": false});
            if let Some(title) = title {
                row["prTitle"] = serde_json::json!(title);
            }
            row
        })
        .collect();
    let wire = serde_json::json!({"page": page, "isDone": true, "continueCursor": ""});
    parse_results(&serde_json::to_vec(&wire).unwrap())
        .unwrap()
        .rows
}

struct Host(Entity<CopilotView>);
impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.0.update(cx, |view, cx| view.sidebar(cx))
    }
}

fn open(cx: &mut gpui_kit::TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<CopilotView>) {
    let copilot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let capture = copilot.clone();
    let (handle, _) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            let config = buddy_core::config::AppConfig::default();
            crate::theme::install(&config, cx);
            cx.set_global(crate::settings::Settings::new(config));
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                let view = cx.new(|cx| CopilotView::new(window, cx));
                *capture.borrow_mut() = Some(view.clone());
                cx.new(|_| Host(view))
            })
        }))
        .unwrap();
    let view = copilot.borrow_mut().take().unwrap();
    (handle, view)
}

fn load(view: &Entity<CopilotView>, rows: Vec<ResultSummary>, cx: &mut gpui_kit::TestAppContext) {
    cx.update(|cx| {
        let chat = view.read(cx).chat.clone();
        chat.update(cx, |chat, cx| {
            chat.recent_mut()
                .apply(Some(recent::fetched(rows, Some(ActiveCounts::default()))));
            cx.emit(chat::ChatEvent::RecentChanged);
        });
    });
    cx.run_until_parked();
}

#[test]
fn labels_follow_electron_for_reviews_and_prompts() {
    let now = recent::now_ms();
    let forty = "y".repeat(40);
    let long = "z".repeat(41);
    let sample = rows(&[
        (
            "Review prompt",
            "completed",
            "pr-review",
            Some("Fix the build"),
            now,
        ),
        ("Review prompt", "failed", "pr-review", None, now - 90_000.0),
        ("Review prompt", "running", "pr-review", Some(""), now),
        (
            &forty,
            "pending",
            "general",
            Some("Not a review"),
            now - 2.0 * 3_600_000.0,
        ),
        (
            &long,
            "completed",
            "general",
            None,
            now - (26.0 * 3_600_000.0),
        ),
    ]);
    let labels: Vec<_> = sample.iter().map(recent::sidebar_label).collect();
    assert_eq!(
        labels,
        [
            "PR Review: Fix the build".to_string(),
            "PR Review: Untitled".into(),
            "PR Review: Untitled".into(),
            forty.clone(),
            format!("{}…", "z".repeat(40)),
        ]
    );
    // The accessible name adds the status the icon shows (PR #1028 round 4).
    let names: Vec<_> = sample
        .iter()
        .map(|row| recent::accessible_name(row, now))
        .collect();
    assert_eq!(
        names,
        [
            "PR Review: Fix the build, completed, just now".to_string(),
            "PR Review: Untitled, failed, 1 minute ago".into(),
            "PR Review: Untitled, running, just now".into(),
            format!("{forty}, pending, 2 hours ago"),
            format!("{}…, completed, 1 day and 2 hours ago", "z".repeat(40)),
        ]
    );
    // formatDistanceToNow: two units at most, "just now" under a minute.
    let ages: Vec<_> = sample.iter().map(|row| recent::age(row, now)).collect();
    assert_eq!(
        ages,
        [
            "just now",
            "1 minute ago",
            "just now",
            "2 hours ago",
            "1 day and 2 hours ago"
        ]
    );
    use buddy_core::copilot_results::Status;
    use gpui_kit::assets::IconName;
    let icons: Vec<_> = [
        Status::Pending,
        Status::Running,
        Status::Completed,
        Status::Failed,
        Status::Unknown,
    ]
    .into_iter()
    .map(|status| recent::status_icon(status).map(|icon| format!("{icon:?}")))
    .collect();
    let expected: Vec<_> = [
        Some(IconName::Clock),
        Some(IconName::LoaderCircle),
        Some(IconName::CircleCheck),
        Some(IconName::CircleX),
        None,
    ]
    .into_iter()
    .map(|icon| icon.map(|icon| format!("{icon:?}")))
    .collect();
    assert_eq!(icons, expected);
}

#[gpui_kit::test]
fn the_section_starts_collapsed_and_lists_the_fifteen_newest_once_opened(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (handle, view) = open(cx);
    let now = recent::now_ms();
    let many: Vec<_> = (0..17)
        .map(|index| {
            (
                "Synthetic prompt",
                "completed",
                "general",
                None,
                now - f64::from(index) * 60_000.0,
            )
        })
        .collect();
    load(&view, rows(&many), cx);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // Electron opens only the Prompt section at first.
        assert_eq!(
            window.find("copilot-sidebar-recent").label(),
            Some("Recent Results, collapsed")
        );
        assert!(
            window
                .try_find(("copilot-sidebar-result", 0usize))
                .is_none()
        );
        window.click("copilot-sidebar-recent", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("copilot-sidebar-recent").label(),
            Some("Recent Results, expanded")
        );
        assert_eq!(
            window.find(("copilot-sidebar-result", 14usize)).label(),
            Some("Synthetic prompt, completed, 14 minutes ago")
        );
        assert!(
            window
                .try_find(("copilot-sidebar-result", 15usize))
                .is_none()
        );
    })
    .unwrap();
    // The backend's newest-first order is kept, and the prompt box still lists ten.
    cx.update(|cx| {
        let chat = view.read(cx).chat.clone();
        let chat = chat.read(cx);
        let ids: Vec<_> = chat
            .recent()
            .rows
            .iter()
            .map(|row| row.id.clone())
            .collect();
        assert_eq!(ids.len(), 15);
        assert_eq!(ids[0], "result-0");
        assert_eq!(ids[14], "result-14");
        assert_eq!(chat.recent().prompt_rows().count(), 10);
    });
    // Clicking the header again collapses it.
    cx.update_window(handle, |_, window, cx| {
        window.click("copilot-sidebar-recent", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find(("copilot-sidebar-result", 0usize))
                .is_none()
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn an_empty_or_failed_read_says_so_and_a_clicked_row_opens_its_result(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (handle, view) = open(cx);
    cx.update(|cx| view.update(cx, |view, cx| view.toggle_recent(cx)));
    load(&view, Vec::new(), cx);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find(("copilot-sidebar-result", 0usize))
                .is_none()
        );
        // Plain GPUI text has no accessibility node; the note has one.
        let empty = window.find("copilot-sidebar-empty");
        assert_eq!(empty.role(), Some(gpui_kit::Role::Status));
        assert_eq!(empty.label(), Some("No results yet"));
    })
    .unwrap();
    cx.update(|cx| {
        let chat = view.read(cx).chat.clone();
        let chat = chat.read(cx);
        assert!(chat.recent().rows.is_empty());
        assert!(!chat.recent().unavailable);
    });
    let now = recent::now_ms();
    load(
        &view,
        rows(&[
            ("Newest", "running", "general", None, now),
            (
                "Review prompt",
                "completed",
                "pr-review",
                Some("Fix the build"),
                now,
            ),
        ]),
        cx,
    );
    // A failed read keeps the rows it had and says the list is stale.
    cx.update(|cx| {
        let chat = view.read(cx).chat.clone();
        chat.update(cx, |chat, _| chat.recent_mut().apply(None));
        assert!(chat.read(cx).recent().unavailable);
        assert_eq!(chat.read(cx).recent().rows.len(), 2);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let stale = window.find("copilot-sidebar-not-refreshed");
        assert_eq!(stale.role(), Some(gpui_kit::Role::Status));
        assert_eq!(
            stale.label(),
            Some("Recent results could not be refreshed.")
        );
        assert_eq!(
            window.find(("copilot-sidebar-result", 0usize)).label(),
            Some("Newest, running, just now")
        );
        window.click(("copilot-sidebar-result", 1usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(view.pane == Pane::Results);
        assert_eq!(view.results.read(cx).pending_open(), Some("result-1"));
    });
}

#[gpui_kit::test]
fn fresh_rows_with_an_unknown_active_count_are_shown_as_fresh(cx: &mut gpui_kit::TestAppContext) {
    let (handle, view) = open(cx);
    cx.update(|cx| view.update(cx, |view, cx| view.toggle_recent(cx)));
    let now = recent::now_ms();
    let apply = |fetched: recent::Fetched, cx: &mut gpui_kit::TestAppContext| {
        cx.update(|cx| {
            let chat = view.read(cx).chat.clone();
            chat.update(cx, |chat, cx| {
                chat.recent_mut().apply(Some(fetched));
                cx.emit(chat::ChatEvent::RecentChanged);
            });
        });
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("copilot-sidebar-not-refreshed").is_some()
        })
        .unwrap()
    };
    // The history read succeeded and only the count failed: the rows are
    // fresh, nothing says otherwise, and no count is shown.
    let stale = apply(
        recent::fetched(rows(&[("Newest", "running", "general", None, now)]), None),
        cx,
    );
    assert!(!stale);
    cx.update(|cx| {
        let chat = view.read(cx).chat.clone();
        let chat = chat.read(cx);
        assert_eq!(chat.recent().rows.len(), 1);
        assert!(!chat.recent().unavailable);
        assert_eq!(chat.recent().badge(), None);
    });
    // A failed history read keeps the rows and says they were not refreshed.
    let stale = apply(
        recent::failed_rows(Some(ActiveCounts {
            pending: 0,
            running: 1,
        })),
        cx,
    );
    assert!(stale);
    cx.update(|cx| {
        let chat = view.read(cx).chat.clone();
        assert_eq!(chat.read(cx).recent().rows.len(), 1);
        assert_eq!(chat.read(cx).recent().badge().as_deref(), Some("1 active"));
    });
}

#[gpui_kit::test]
fn a_result_confirmed_gone_after_a_lost_delete_acknowledgment_leaves_recent(
    cx: &mut gpui_kit::TestAppContext,
) {
    // PR #1028 round 4: Convex commits a delete and its answer is lost, so
    // nothing is known yet. The refresh the notice asks for reads no record;
    // that row must not stay listed and open a missing-record error.
    use buddy_core::copilot_backend::Error;
    let (handle, view) = open(cx);
    cx.update(|cx| view.update(cx, |view, cx| view.toggle_recent(cx)));
    let now = recent::now_ms();
    load(
        &view,
        rows(&[
            ("Kept", "completed", "general", None, now),
            ("Deleted", "completed", "general", None, now),
        ]),
        cx,
    );
    let results = cx.update(|cx| view.read(cx).results.clone());
    let listed = |cx: &mut gpui_kit::TestAppContext| -> Vec<String> {
        cx.update(|cx| {
            let chat = view.read(cx).chat.clone();
            let chat = chat.read(cx);
            chat.recent()
                .rows
                .iter()
                .map(|row| row.id.clone())
                .collect()
        })
    };
    cx.update(|cx| {
        results.update(cx, |results, cx| {
            results.removed("result-1".into(), Err(Error::Unavailable), cx)
        })
    });
    cx.run_until_parked();
    assert_eq!(listed(cx), ["result-0", "result-1"]);
    cx.update(|cx| {
        assert!(
            results
                .read(cx)
                .detail_error()
                .is_some_and(|error| error.contains("unconfirmed"))
        )
    });
    // "Refresh this result" finds the record gone.
    cx.update(|cx| {
        results.update(cx, |results, cx| {
            let ticket = results.detail_ticket();
            results.detail_read(ticket, "result-1".into(), Ok(None), cx)
        })
    });
    cx.run_until_parked();
    assert_eq!(listed(cx), ["result-0"]);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find(("copilot-sidebar-result", 0usize)).label(),
            Some("Kept, completed, just now")
        );
        assert!(
            window
                .try_find(("copilot-sidebar-result", 1usize))
                .is_none()
        );
    })
    .unwrap();
    // An acknowledged delete drops its row the same way.
    cx.update(|cx| {
        results.update(cx, |results, cx| {
            results.removed("result-0".into(), Ok(()), cx)
        })
    });
    cx.run_until_parked();
    assert!(listed(cx).is_empty());
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("copilot-sidebar-empty").label(),
            Some("No results yet")
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_read_in_flight_when_a_result_is_deleted_cannot_list_it_again(
    cx: &mut gpui_kit::TestAppContext,
) {
    // PR #1028 round 5: the history read returns before the delete, the
    // count is still pending, and the delete is confirmed. The read's late
    // reply must not restore the row, nor may a failed follow-up read.
    let (handle, view) = open(cx);
    cx.update(|cx| view.update(cx, |view, cx| view.toggle_recent(cx)));
    let now = recent::now_ms();
    let before = rows(&[
        ("Kept", "completed", "general", None, now),
        ("Deleted", "completed", "general", None, now),
    ]);
    load(&view, before.clone(), cx);
    let chat = cx.update(|cx| view.read(cx).chat.clone());
    let results = cx.update(|cx| view.read(cx).results.clone());
    // Both Recent lists: the sidebar's and the prompt box's.
    let listed = |cx: &mut gpui_kit::TestAppContext| -> (Vec<String>, Vec<String>) {
        cx.update(|cx| {
            let recent = chat.read(cx).recent();
            let ids = |rows: &mut dyn Iterator<Item = &ResultSummary>| {
                rows.map(|row| row.id.clone()).collect::<Vec<_>>()
            };
            (ids(&mut recent.rows.iter()), ids(&mut recent.prompt_rows()))
        })
    };
    let arrive = |generation: u64, fetched: recent::Fetched, cx: &mut gpui_kit::TestAppContext| {
        cx.update(|cx| {
            chat.update(cx, |chat, cx| {
                chat.recent_arrived(generation, Some(fetched), cx)
            })
        });
        cx.run_until_parked();
    };
    let in_flight = cx.update(|cx| chat.update(cx, |chat, _| chat.recent_mut().begin()));
    cx.update(|cx| {
        results.update(cx, |results, cx| {
            results.removed("result-1".into(), Ok(()), cx)
        })
    });
    cx.run_until_parked();
    assert_eq!(
        listed(cx),
        (vec!["result-0".into()], vec!["result-0".into()])
    );
    // The old reply, read before the delete, arrives now.
    arrive(
        in_flight,
        recent::fetched(
            before.clone(),
            Some(ActiveCounts {
                pending: 0,
                running: 0,
            }),
        ),
        cx,
    );
    assert_eq!(
        listed(cx),
        (vec!["result-0".into()], vec!["result-0".into()])
    );
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find(("copilot-sidebar-result", 0usize))
                .is_some()
        );
        assert!(
            window
                .try_find(("copilot-sidebar-result", 1usize))
                .is_none()
        );
    })
    .unwrap();
    // The follow-up read fails: the last list stays, without the row.
    let follow_up = cx.update(|cx| chat.update(cx, |chat, _| chat.recent_mut().begin()));
    arrive(follow_up, recent::failed_rows(None), cx);
    assert_eq!(
        listed(cx),
        (vec!["result-0".into()], vec!["result-0".into()])
    );
    cx.update(|cx| assert!(chat.read(cx).recent().unavailable));
    // A normal refresh still applies, rows and count alike.
    let mut fresh = rows(&[
        ("Newer", "running", "general", None, now),
        ("Kept", "completed", "general", None, now),
    ]);
    fresh[0].id = "result-2".into();
    fresh[1].id = "result-0".into();
    let refresh = cx.update(|cx| chat.update(cx, |chat, _| chat.recent_mut().begin()));
    arrive(
        refresh,
        recent::fetched(
            fresh,
            Some(ActiveCounts {
                pending: 0,
                running: 1,
            }),
        ),
        cx,
    );
    let ids = vec!["result-2".to_owned(), "result-0".to_owned()];
    assert_eq!(listed(cx), (ids.clone(), ids));
    cx.update(|cx| {
        let recent = chat.read(cx).recent();
        assert!(!recent.unavailable);
        assert!(!recent.loading);
        assert_eq!(recent.badge().as_deref(), Some("1 active"));
    });
}
