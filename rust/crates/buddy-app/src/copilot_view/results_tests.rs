use super::*;
use gpui_kit::test::TestWindowExt as _;

fn setup(cx: &mut gpui_kit::TestAppContext) -> Entity<ResultsView> {
    let (_, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&buddy_core::config::AppConfig::default(), cx);
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| ResultsView::new(window, cx))
            })
        }))
        .unwrap();
    view
}
fn dropped() -> futures::channel::oneshot::Receiver<()> {
    let (sender, receiver) = futures::channel::oneshot::channel();
    drop(sender);
    receiver
}

#[gpui_kit::test]
fn a_panicked_worker_channel_unlocks_each_operation_and_preserves_unconfirmed_deletion(
    cx: &mut gpui_kit::TestAppContext,
) {
    let view = setup(cx);
    for kind in 0..3 {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.list_loading = kind == 0;
                view.detail_loading = kind == 1;
                view.write_loading = kind == 2;
                view.list_error = None;
                view.detail_error = None;
                view.selected_id = Some("owned-result".into());
                let loading = match kind {
                    0 => Loading::List(view.list_ticket),
                    1 => Loading::Detail(view.detail_ticket),
                    _ => Loading::Delete,
                };
                view.receive(cx, loading, dropped(), |_, _, _| {
                    panic!("A dropped worker cannot complete successfully")
                });
            })
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(!view.busy());
            assert!(view.selected_id.as_deref() == Some("owned-result"));
            if kind == 0 {
                assert!(view.list_error.is_some());
            } else {
                assert!(view.detail_error.is_some());
            }
            if kind == 2 {
                assert!(view.detail_error.as_ref().unwrap().contains("unconfirmed"));
                assert!(!view.delete_confirm);
            }
        });
    }
}

#[gpui_kit::test]
fn an_old_dropped_worker_cannot_unlock_a_new_request(cx: &mut gpui_kit::TestAppContext) {
    let view = setup(cx);
    for detail in [false, true] {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.list_loading = !detail;
                view.detail_loading = detail;
                view.list_error = None;
                view.detail_error = None;
                let old = uuid::Uuid::new_v4();
                let loading = if detail {
                    Loading::Detail(old)
                } else {
                    Loading::List(old)
                };
                view.receive(cx, loading, dropped(), |_, _, _| {
                    panic!("A dropped worker cannot complete successfully")
                });
            })
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(view.busy() && view.list_error.is_none() && view.detail_error.is_none());
        });
    }
}

const PR: &str = "https://github.com/owner/repo/pull/7";

fn summaries(rows: serde_json::Value) -> Vec<ResultSummary> {
    let page = serde_json::json!({"page": rows, "isDone": true, "continueCursor": ""});
    buddy_core::copilot_results::summaries::parse_results(&serde_json::to_vec(&page).unwrap())
        .ok()
        .unwrap()
        .rows
}

fn saved(category: &str) -> SavedResult {
    let record = serde_json::json!({"_id": "review-result", "prompt": "Review prompt",
        "status": "completed", "result": "Answer", "category": category,
        "metadata": {"prUrl": PR, "owner": "owner"}, "createdAt": 1});
    buddy_core::copilot_results::parse_detail(&serde_json::to_vec(&record).unwrap())
        .ok()
        .flatten()
        .unwrap()
}

fn window(cx: &mut gpui_kit::TestAppContext) -> (Entity<ResultsView>, gpui_kit::VisualTestContext) {
    let (handle, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&buddy_core::config::AppConfig::default(), cx);
            cx.set_global(crate::settings::Settings::new(
                buddy_core::config::AppConfig::default(),
            ));
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| ResultsView::new(window, cx))
            })
        }))
        .unwrap();
    let visual = gpui_kit::VisualTestContext::from_window(handle, cx);
    (view, visual)
}

#[gpui_kit::test]
fn a_pr_review_row_opens_its_pull_request_without_opening_the_result(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (view, mut visual) = window(cx);
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.initialized = true;
            view.rows = summaries(serde_json::json!([
                {"_id": "general", "promptPreview": "General", "status": "completed",
                    "categoryLabel": "general", "prUrl": PR, "createdAt": 2, "hasOutput": true},
                {"_id": "review", "promptPreview": "Review", "status": "completed",
                    "categoryLabel": "pr-review", "prUrl": PR, "createdAt": 1, "hasOutput": true},
            ]));
            cx.notify();
        })
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find(("copilot-saved-row-open-pr", 0usize))
                .is_none()
        );
        window.click(("copilot-saved-row-open-pr", 1usize), cx);
    });
    assert_eq!(visual.opened_url().as_deref(), Some(PR));
    visual.update(|_, cx| {
        let view = view.read(cx);
        assert!(view.selected_id.is_none() && !view.detail_loading);
    });
}

#[gpui_kit::test]
fn the_detail_header_opens_the_reviewed_pull_request_only_for_a_pr_review(
    cx: &mut gpui_kit::TestAppContext,
) {
    // The test platform keeps the last opened URL, so the absent case runs first.
    for (category, offered) in [("general", false), ("pr-review", true)] {
        let (view, mut visual) = window(cx);
        visual.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.selected_id = Some("review-result".into());
                view.selected = Some(saved(category));
                cx.notify();
            })
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert_eq!(window.try_find("copilot-saved-open-pr").is_some(), offered);
            if offered {
                window.click("copilot-saved-open-pr", cx);
            }
        });
        assert_eq!(visual.opened_url().as_deref(), offered.then_some(PR));
    }
}

fn saved_result(status: &str, metadata: serde_json::Value, model: Option<&str>) -> SavedResult {
    let mut value = serde_json::json!({"_id": "saved-result", "prompt": "Saved prompt 界",
        "status": status, "category": "code-analysis", "metadata": metadata,
        "createdAt": 1_792_152_000_000.0});
    if let Some(model) = model {
        value["model"] = model.into();
    }
    buddy_core::copilot_results::parse_detail(&serde_json::to_vec(&value).unwrap())
        .unwrap()
        .unwrap()
}

#[test]
fn a_re_run_uses_the_saved_account_and_model_then_falls_back_to_settings() {
    let saved = saved_result(
        "completed",
        serde_json::json!({"ghAccount": "saved-account"}),
        Some("saved-model"),
    );
    let context = rerun::test_identity(&saved, None).unwrap();
    assert_eq!(
        (context.account.as_str(), context.model.as_str()),
        ("saved-account", "saved-model")
    );
    assert!(context.review.is_none());
    let bare = saved_result("failed", serde_json::json!({}), None);
    assert!(rerun::test_identity(&bare, None).is_err());
    let mut config = buddy_core::config::AppConfig::default();
    config.copilot.gh_account = "settings-account".into();
    config.copilot.model = "settings-model".into();
    let context = rerun::test_identity(&bare, Some(&config)).unwrap();
    assert_eq!(
        (context.account.as_str(), context.model.as_str()),
        ("settings-account", "settings-model")
    );
    config.copilot.gh_account = " ".into();
    assert!(rerun::test_identity(&bare, Some(&config)).is_err());
}

/// A real handle whose driver never runs. Nothing is started or written.
fn idle_run(
    temp: &tempfile::TempDir,
) -> Result<
    (
        buddy_core::copilot_assistant::RunHandle,
        std::future::Ready<()>,
    ),
    buddy_core::copilot_runs::Failure,
> {
    buddy_core::copilot_assistant::start(buddy_core::copilot_assistant::RunOptions {
        context: buddy_core::copilot_runs::Context {
            account: "synthetic-account".into(),
            model: "gpt-4.1".into(),
            review: None,
        },
        prompt: "Synthetic test".into(),
        saved: false,
        review: None,
        backend: None,
        executable: temp.path().join("never-start.exe"),
        owned_directory: temp.path().join("must-remain-absent"),
    })
    .map(|(run, _driver)| (run, std::future::ready(())))
}

#[gpui_kit::test]
fn re_run_and_retry_start_one_saved_run_of_the_same_prompt_bound_to_the_saved_result(
    cx: &mut gpui_kit::TestAppContext,
) {
    let view = setup(cx);
    let window = cx.update(|cx| cx.windows()[0]);
    let shown = |cx: &mut gpui_kit::TestAppContext, id: &'static str| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.try_find(id).is_some()
        })
        .unwrap()
    };
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.selected_id = Some("saved-result".into());
            view.selected = Some(saved_result(
                "completed",
                serde_json::json!({"ghAccount": "saved-account"}),
                Some("saved-model"),
            ));
            cx.notify();
        })
    });
    cx.run_until_parked();
    // Electron's header always offers re-run; Retry belongs to a failed result.
    assert!(shown(cx, "copilot-rerun-saved-prompt"));
    assert!(!shown(cx, "copilot-retry-failed-result"));
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.selected = Some(saved_result(
                "failed",
                serde_json::json!({"ghAccount": "saved-account"}),
                Some("saved-model"),
            ));
            cx.notify();
        })
    });
    cx.run_until_parked();
    assert!(shown(cx, "copilot-retry-failed-result"));

    let temp = tempfile::tempdir().unwrap();
    let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    for _ in 0..2 {
        let calls = calls.clone();
        let temp = &temp;
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.rerun_with(cx, |options, record| {
                    calls.borrow_mut().push((
                        options.prompt.clone(),
                        options.saved,
                        options.context.account.clone(),
                        options.context.model.clone(),
                        options.review.is_none(),
                        record.category,
                        record.rerun_of.clone(),
                    ));
                    idle_run(temp)
                })
            })
        });
        cx.run_until_parked();
    }
    // The second attempt is refused while the first re-run is still busy.
    assert_eq!(
        *calls.borrow(),
        [(
            "Saved prompt 界".to_string(),
            true,
            "saved-account".to_string(),
            "saved-model".to_string(),
            true,
            None,
            Some("saved-result".to_string()),
        )]
    );
    cx.update(|cx| assert!(rerun::test_run(&view.read(cx).rerun).is_some()));
    assert!(shown(cx, "copilot-rerun-cancel"));
}

fn never_started() -> Result<
    (
        buddy_core::copilot_assistant::RunHandle,
        std::future::Ready<()>,
    ),
    buddy_core::copilot_runs::Failure,
> {
    panic!("A re-run without an account cannot start")
}

#[gpui_kit::test]
fn a_re_run_without_an_account_explains_why_and_starts_nothing(cx: &mut gpui_kit::TestAppContext) {
    let view = setup(cx);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.selected_id = Some("saved-result".into());
            view.selected = Some(saved_result("failed", serde_json::json!({}), None));
            view.rerun_with(cx, |_, _| never_started());
            assert!(view.rerun.error.as_ref().unwrap().contains("account"));
            assert!(rerun::test_run(&view.rerun).is_none());
        })
    });
}

#[gpui_kit::test]
fn a_pr_review_can_be_re_run_with_opt_in_read_only_repo_tools(cx: &mut gpui_kit::TestAppContext) {
    let view = setup(cx);
    let window = cx.update(|cx| cx.windows()[0]);
    let base = tempfile::tempdir().unwrap();
    let repo_dir = base.path().join("demo-repo");
    std::fs::create_dir(&repo_dir).unwrap();
    let canonical_repo = std::fs::canonicalize(&repo_dir).unwrap();

    let mut cfg = buddy_core::config::AppConfig::default();
    cfg.github.accounts = vec![buddy_core::config::GitHubAccount {
        username: "saved-account".into(),
        org: "demo-org".into(),
        repo_root: Some(base.path().to_string_lossy().into_owned()),
        usage_provider: None,
        extra: Default::default(),
    }];
    cx.update(|cx| {
        cx.set_global(crate::settings::Settings::new(cfg));
    });

    cx.update(|cx| {
        view.update(cx, |view, cx| {
            let mut review = saved_result(
                "failed",
                serde_json::json!({
                    "ghAccount": "saved-account",
                    "owner": "demo-org",
                    "repo": "demo-repo",
                    "prNumber": 7
                }),
                Some("saved-model"),
            );
            review.category = Some("pr-review".into());
            view.selected_id = Some("saved-result".into());
            view.selected = Some(review);
            cx.notify();
        })
    });
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("copilot-rerun-saved-prompt").is_some());
        assert!(window.try_find("copilot-retry-failed-result").is_some());
        assert!(window.try_find("copilot-rerun-allow-tools").is_some());
        // Tools stay off by default until explicitly enabled.
        assert!(window.try_find("copilot-rerun-tools-badge").is_none());
    })
    .unwrap();

    // Default PR review re-run uses ToolPolicy::Disabled.
    let temp = tempfile::tempdir().unwrap();
    let policies = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let policies_a = policies.clone();
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.rerun_with_policy(cx, |_, _, policy| {
                policies_a.borrow_mut().push(policy);
                idle_run(&temp)
            });
            // Clear active run handle so we can test opted-in scoped repo tools next.
            view.rerun = rerun::State::default();
            view.allow_review_tools = true;
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("copilot-rerun-tools-badge").is_some());
    })
    .unwrap();

    let policies_b = policies.clone();
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.rerun_with_policy(cx, |_, _, policy| {
                policies_b.borrow_mut().push(policy);
                idle_run(&temp)
            });
        });
    });
    assert_eq!(
        *policies.borrow(),
        vec![
            buddy_core::copilot_sdk::ToolPolicy::Disabled,
            buddy_core::copilot_sdk::ToolPolicy::ScopedRepo {
                repo_root: canonical_repo,
                read_only: true,
            },
        ]
    );
}

#[gpui_kit::test]
fn saved_results_append_batches_continuously_without_dropping_earlier_rows_or_selection(
    cx: &mut gpui_kit::TestAppContext,
) {
    use buddy_core::copilot_results::summaries::parse_results;
    let view = setup(cx);
    let make_page = |start: usize, count: usize, done: bool, cursor: &str| {
        let rows: Vec<_> = (start..start + count)
            .map(|i| {
                serde_json::json!({
                    "_id": format!("res-{i}"),
                    "promptPreview": format!("Prompt {i}"),
                    "status": "completed",
                    "categoryLabel": "general",
                    "createdAt": 1700000000000.0 - (i as f64 * 1000.0),
                    "hasOutput": true
                })
            })
            .collect();
        let wire = serde_json::json!({
            "page": rows,
            "isDone": done,
            "continueCursor": cursor
        });
        parse_results(&serde_json::to_vec(&wire).unwrap()).unwrap()
    };
    cx.update(|cx| {
        view.update(cx, |view, _| {
            view.apply_history_page(
                HistoryFilter::All,
                make_page(0, 15, false, "c1"),
                LoadMode::Reset,
            );
            view.selected_id = Some("res-2".into());
            // Second batch overlaps res-14 and appends res-15..res-29 without clearing selection.
            view.apply_history_page(
                HistoryFilter::All,
                make_page(14, 16, false, "c2"),
                LoadMode::Append,
            );
            assert_eq!(view.rows.len(), 30);
            assert_eq!(view.rows.first().unwrap().id, "res-0");
            assert_eq!(view.rows.last().unwrap().id, "res-29");
            assert_eq!(view.selected_id.as_deref(), Some("res-2"));
            assert_eq!(view.next.as_deref(), Some("c2"));
            assert!(!view.done);

            // Live refresh updates newest rows without discarding appended older batches, cursor, or selection.
            view.apply_history_page(
                HistoryFilter::All,
                make_page(0, 15, false, "c1-new"),
                LoadMode::LiveRefresh,
            );
            assert_eq!(view.rows.len(), 30);
            assert_eq!(view.rows.last().unwrap().id, "res-29");
            assert_eq!(view.selected_id.as_deref(), Some("res-2"));
            assert_eq!(view.next.as_deref(), Some("c2"));

            // Live refresh prunes rows strictly newer than the refreshed batch's tail that
            // disappeared (deleted or no longer matching filter), while keeping older rows.
            let mut pruned_wire = make_page(0, 15, false, "c1-pruned");
            pruned_wire.rows.retain(|row| row.id != "res-3");
            view.apply_history_page(HistoryFilter::All, pruned_wire, LoadMode::LiveRefresh);
            assert!(!view.rows.iter().any(|row| row.id == "res-3"));
            assert!(view.rows.iter().any(|row| row.id == "res-29"));
            assert_eq!(view.rows.len(), 29);

            // An active row outside the live-refreshed window (14 rows here) does not keep polling.
            assert!(!view.has_active_results());
            view.rows[14].status = Status::Running;
            assert!(!view.has_active_results());
            view.rows[28].status = Status::Running;
            assert!(!view.has_active_results());
            view.rows[0].status = Status::Running;
            assert!(view.has_active_results());

            // When live refresh returns `is_done: true`, it replaces stale appended rows cleanly.
            view.apply_history_page(
                HistoryFilter::All,
                make_page(0, 3, true, "c-done"),
                LoadMode::LiveRefresh,
            );
            assert_eq!(view.rows.len(), 3);
            assert!(!view.loaded_more);
            assert!(view.done);
            assert!(!view.has_active_results());
        });
    });
}

#[test]
fn fetch_history_batch_halves_size_on_split_before_failing_at_one() {
    use buddy_core::copilot_results::summaries::parse_results;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let split_page = || {
        let wire = serde_json::json!({
            "page": [],
            "isDone": false,
            "continueCursor": "c",
            "splitCursor": "split",
            "pageStatus": "SplitRequired"
        });
        parse_results(&serde_json::to_vec(&wire).unwrap()).unwrap()
    };
    let ok_page = |count: u8| {
        let rows: Vec<_> = (0..count)
            .map(|i| {
                serde_json::json!({
                    "_id": format!("r-{i}"),
                    "promptPreview": format!("Prompt {i}"),
                    "status": "completed",
                    "categoryLabel": "general",
                    "createdAt": 1700000000000.0 - f64::from(i),
                    "hasOutput": true
                })
            })
            .collect();
        let wire = serde_json::json!({
            "page": rows,
            "isDone": false,
            "continueCursor": "next"
        });
        parse_results(&serde_json::to_vec(&wire).unwrap()).unwrap()
    };

    let sizes = std::cell::RefCell::new(Vec::new());
    let page = runtime
        .block_on(fetch_history_batch(|size| {
            sizes.borrow_mut().push(size);
            let res = if size > 6 {
                split_page()
            } else {
                ok_page(size)
            };
            async move { Ok(res) }
        }))
        .unwrap();
    assert_eq!(*sizes.borrow(), vec![25, 12, 6]);
    assert_eq!(page.rows.len(), 6);

    let fail_sizes = std::cell::RefCell::new(Vec::new());
    let err = runtime
        .block_on(fetch_history_batch(|size| {
            fail_sizes.borrow_mut().push(size);
            let res = split_page();
            async move { Ok(res) }
        }))
        .err()
        .expect("expected InvalidResponse when size 1 still requires split");
    assert_eq!(*fail_sizes.borrow(), vec![25, 12, 6, 3, 1]);
    assert!(matches!(err, Error::InvalidResponse));
}
