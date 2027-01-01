use super::*;

fn setup(cx: &mut gpui_kit::TestAppContext) -> Entity<UsageView> {
    let (_, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            let config = buddy_core::config::AppConfig::default();
            crate::theme::install(&config, cx);
            cx.set_global(Settings::new(config));
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| UsageView::new(window, cx))
            })
        }))
        .unwrap();
    view
}
fn pool(used: i64) -> UsagePool {
    UsagePool {
        used,
        allotment: 100,
        overage_count: 0,
        reset_at: "2026-11-01T00:00:00Z".parse().unwrap(),
    }
}
fn seed(view: &mut UsageView) {
    view.pool = Some(pool(10));
    view.billing = Some(BillingSnapshot {
        usage: Default::default(),
        personal_used: None,
        budget_amount: Some(100.0),
        budget_unavailable: false,
        prevent_further_usage: false,
        fetched_at: Timestamp::now(),
        year: 2026,
        month: 10,
    });
    view.codex = Some(UsageSnapshot {
        plan_type: Some("synthetic".into()),
        windows: Vec::new(),
        fetched_at: 1,
    });
    view.history = Some(Page {
        page: Vec::new(),
        continue_cursor: "owned-cursor".into(),
        is_done: true,
        page_status: None,
    });
    view.history_period = Some((2026, 9));
    view.busy = true;
}

#[gpui_kit::test]
fn failed_provider_refreshes_remove_old_live_values_without_erasing_selected_history(
    cx: &mut gpui_kit::TestAppContext,
) {
    let view = setup(cx);
    cx.update(|cx| {
        view.update(cx, |view, _| {
            seed(view);
            view.finish_refresh(Ok((
                None,
                Some(Err("unavailable".into())),
                Some(Err("billing unavailable".into())),
                None,
            )));
            assert!(
                view.pool.is_none() && view.billing.is_none() && view.error.is_some() && !view.busy
            );
            assert_eq!(view.history_period, Some((2026, 9)));
            assert!(view.history.is_some());
            view.finish_refresh(Ok((
                Some(Err(codex_usage::FetchError::Unavailable)),
                None,
                None,
                None,
            )));
            assert!(view.codex.is_none() && view.error.is_some());
        })
    });
}

#[gpui_kit::test]
fn a_partial_refresh_only_exposes_the_successful_new_value(cx: &mut gpui_kit::TestAppContext) {
    let view = setup(cx);
    cx.update(|cx| {
        view.update(cx, |view, _| {
            seed(view);
            view.finish_refresh(Ok((
                None,
                Some(Ok(pool(25))),
                Some(Err("billing unavailable".into())),
                None,
            )));
            assert_eq!(view.pool.as_ref().unwrap().used, 25);
            assert!(view.billing.is_none() && view.error.is_some());
            assert_eq!(view.history_period, Some((2026, 9)));
        })
    });
}

#[gpui_kit::test]
fn a_dropped_usage_worker_removes_live_values_and_unlocks_refresh(
    cx: &mut gpui_kit::TestAppContext,
) {
    let view = setup(cx);
    let (sender, receiver) = futures::channel::oneshot::channel::<RefreshReply>();
    drop(sender);
    let result = futures::executor::block_on(receiver);
    cx.update(|cx| {
        view.update(cx, |view, _| {
            seed(view);
            view.finish_refresh(result);
            assert!(view.pool.is_none() && view.billing.is_none() && view.codex.is_none());
            assert!(!view.busy && view.error.is_some() && view.history.is_some());
        })
    });
}

#[gpui_kit::test]
fn each_usage_card_opens_electrons_settings_link_only_with_its_data(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::test::TestWindowExt as _;
    for (copilot, link, url) in [
        (true, "copilot-usage-github-settings", COPILOT_SETTINGS_URL),
        (false, "codex-usage-settings", CODEX_USAGE_SETTINGS_URL),
    ] {
        let (handle, view) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                let config = buddy_core::config::AppConfig::default();
                crate::theme::install(&config, cx);
                cx.set_global(Settings::new(config));
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| UsageView::new(window, cx))
                })
            }))
            .unwrap();
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("copilot-usage-github-settings").is_none());
            assert!(window.try_find("codex-usage-settings").is_none());
            view.update(cx, |view, cx| {
                seed(view);
                view.busy = false;
                if copilot {
                    view.codex = None;
                } else {
                    view.pool = None;
                }
                cx.notify();
            });
            window.render_frame(cx);
            let other = if copilot {
                "codex-usage-settings"
            } else {
                "copilot-usage-github-settings"
            };
            assert!(window.try_find(other).is_none());
            window.click(link, cx);
        });
        assert_eq!(visual.opened_url().as_deref(), Some(url));
    }
}

fn account(username: &str, org: &str, provider: UsageProvider) -> GitHubAccount {
    GitHubAccount {
        username: username.into(),
        org: org.into(),
        repo_root: None,
        usage_provider: Some(provider),
        extra: Default::default(),
    }
}

#[gpui_kit::test]
fn switching_accounts_restores_cached_snapshots_without_clearing_and_fetches_uncached(
    cx: &mut gpui_kit::TestAppContext,
) {
    let view = setup(cx);
    let mut config = buddy_core::config::AppConfig::default();
    config.github.accounts = vec![
        account("alice", "org-a", UsageProvider::Copilot),
        account("bob", "org-b", UsageProvider::Copilot),
        account("carol", "org-c", UsageProvider::Codex),
    ];
    cx.update(|cx| {
        cx.set_global(Settings::new(config.clone()));
        view.update(cx, |view, cx| {
            view.config = config.github.clone();
            view.selected = 0;
            view.pool = Some(pool(12));
            view.account_snapshots.insert(
                0,
                CachedAccountUsage {
                    pool: Some(pool(12)),
                    billing: None,
                    codex: None,
                    error: None,
                    fetched_at: None,
                },
            );
            view.account_snapshots.insert(
                1,
                CachedAccountUsage {
                    pool: Some(pool(48)),
                    billing: None,
                    codex: None,
                    error: Some("billing partial".into()),
                    fetched_at: None,
                },
            );

            // Switching to a cached account restores its snapshot immediately without wiping cache.
            view.select_account(1, cx);
            assert_eq!(view.selected, 1);
            assert_eq!(view.pool.as_ref().map(|p| p.used), Some(48));
            assert_eq!(view.error.as_deref(), Some("billing partial"));
            assert_eq!(view.account_snapshots.len(), 2);
            assert!(!view.busy);

            // Switching back to account 0 restores its cached snapshot too.
            view.select_account(0, cx);
            assert_eq!(view.selected, 0);
            assert_eq!(view.pool.as_ref().map(|p| p.used), Some(12));
            assert!(view.error.is_none());

            // Switching to an uncached account clears live values and would refresh when Runtime exists.
            view.select_account(2, cx);
            assert_eq!(view.selected, 2);
            assert!(view.pool.is_none() && view.billing.is_none() && view.codex.is_none());
            assert_eq!(view.account_snapshots.len(), 2);
        });
    });
}

#[gpui_kit::test]
fn activate_auto_loads_usage_and_enterprise_and_refresh_all_reloads_enterprise(
    cx: &mut gpui_kit::TestAppContext,
) {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let temp = tempfile::tempdir().unwrap();
    let metrics_path = temp.path().join("enterprise-metrics.json");
    std::fs::write(
        &metrics_path,
        r#"{"Enterprise":"Acme","Organization":"org-a","Users":[{"User":"first-member","grossQuantity":10,"grossAmount":0.5,"netAmount":0.25,"topModel":"gpt-4.1"}]}"#,
    )
    .unwrap();

    let mut config = buddy_core::config::AppConfig::default();
    config.github.accounts = vec![
        account("alice", "org-a", UsageProvider::Copilot),
        account("bob", "org-b", UsageProvider::Copilot),
    ];
    let fetch_calls = Arc::new(AtomicUsize::new(0));
    let fetch_calls_clone = fetch_calls.clone();

    let (handle, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&config, cx);
            cx.set_global(Settings::new(config.clone()));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            let path = metrics_path.clone();
            let calls = fetch_calls_clone.clone();
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let mut view = UsageView::new(window, cx);
                    view.test_fetcher = Some(Arc::new(move |_, index| {
                        calls.fetch_add(1, Ordering::SeqCst);
                        CachedAccountUsage {
                            pool: Some(pool(((index + 1) * 15) as i64)),
                            billing: None,
                            codex: None,
                            error: None,
                            fetched_at: None,
                        }
                    }));
                    view.enterprise.update(cx, |enterprise, cx| {
                        enterprise.set_test_path(&path, window, cx);
                    });
                    view
                })
            })
        }))
        .unwrap();
    let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);

    // Initial activate auto-loads all configured accounts and enterprise metrics.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.activate(cx);
            assert!(view.busy, "activate should auto-start usage refresh");
            assert!(
                view.enterprise.read(cx).is_busy(),
                "activate should auto-start enterprise metrics load"
            );
        });
    });
    visual.run_until_parked();

    visual.update(|_, cx| {
        let u = view.read(cx);
        assert!(!u.busy);
        assert_eq!(fetch_calls.load(Ordering::SeqCst), 2);
        assert_eq!(u.account_snapshots.len(), 2);
        assert_eq!(u.pool.as_ref().map(|p| p.used), Some(15));
        assert_eq!(u.enterprise.read(cx).user_logins(), vec!["first-member"]);
        assert!(u.enterprise.read(cx).error_text().is_none());
    });

    // Switching to cached account 1 restores its snapshot with zero additional fetch.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.select_account(1, cx);
            assert_eq!(view.selected, 1);
            assert_eq!(view.pool.as_ref().map(|p| p.used), Some(30));
            assert!(!view.busy);
        });
    });
    assert_eq!(fetch_calls.load(Ordering::SeqCst), 2);

    // Re-entering activate while data is loaded does not wipe or restart fetches.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.activate(cx);
            assert!(!view.busy);
            assert_eq!(view.pool.as_ref().map(|p| p.used), Some(30));
            assert_eq!(view.account_snapshots.len(), 2);
        });
    });
    assert_eq!(fetch_calls.load(Ordering::SeqCst), 2);

    // Removing account 0's cached snapshot and switching back triggers a targeted fetch for it.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.account_snapshots.remove(&0);
            view.select_account(0, cx);
            assert!(view.busy);
        });
    });
    visual.run_until_parked();
    assert_eq!(fetch_calls.load(Ordering::SeqCst), 3);
    visual.update(|_, cx| {
        let u = view.read(cx);
        assert!(!u.busy);
        assert_eq!(u.pool.as_ref().map(|p| p.used), Some(15));
        assert_eq!(u.account_snapshots.len(), 2);
    });

    // Update the metrics file on disk and trigger Refresh all accounts.
    std::fs::write(
        &metrics_path,
        r#"{"Enterprise":"Acme","Organization":"org-a","Users":[{"User":"updated-member","grossQuantity":25,"grossAmount":1.0,"netAmount":0.5,"topModel":"gpt-4.1"}]}"#,
    )
    .unwrap();

    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.refresh_all(cx);
            assert!(view.busy);
            assert!(view.enterprise.read(cx).is_busy());
        });
    });
    visual.run_until_parked();

    visual.update(|_, cx| {
        let u = view.read(cx);
        assert!(!u.busy);
        assert_eq!(fetch_calls.load(Ordering::SeqCst), 5);
        assert_eq!(u.enterprise.read(cx).user_logins(), vec!["updated-member"]);
    });
}

#[gpui_kit::test]
fn activate_stays_quiet_when_default_enterprise_metrics_file_is_absent(
    cx: &mut gpui_kit::TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let missing_path = temp.path().join("does-not-exist.json");
    let config = buddy_core::config::AppConfig::default();

    let (handle, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&config, cx);
            cx.set_global(Settings::new(config.clone()));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            let path = missing_path.clone();
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let view = UsageView::new(window, cx);
                    view.enterprise.update(cx, |enterprise, cx| {
                        enterprise.set_test_path(&path, window, cx);
                    });
                    view
                })
            })
        }))
        .unwrap();
    let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);

    visual.update(|_, cx| {
        view.update(cx, |view, cx| view.activate(cx));
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        let ent = view.read(cx).enterprise.read(cx);
        assert!(ent.user_logins().is_empty());
        assert!(ent.error_text().is_none());
    });
}

#[gpui_kit::test]
fn stale_codex_fallback_shows_only_for_primary_codex_account(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;

    let mut config = buddy_core::config::AppConfig::default();
    config.github.accounts = vec![
        account("copilot-user", "org-a", UsageProvider::Copilot),
        account("primary-codex", "org-b", UsageProvider::Codex),
        account("secondary-codex", "org-c", UsageProvider::Codex),
    ];
    let (handle, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&config, cx);
            cx.set_global(Settings::new(config.clone()));
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| UsageView::new(window, cx))
            })
        }))
        .unwrap();
    let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);

    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.config = config.github.clone();
            view.last_codex = Some(UsageSnapshot {
                plan_type: Some("pro".into()),
                windows: Vec::new(),
                fetched_at: 1,
            });
            view.account_snapshots.insert(
                0,
                CachedAccountUsage {
                    pool: None,
                    billing: None,
                    codex: None,
                    error: Some("Copilot billing error".into()),
                    fetched_at: None,
                },
            );
            view.account_snapshots.insert(
                1,
                CachedAccountUsage {
                    pool: None,
                    billing: None,
                    codex: None,
                    error: Some("Codex refresh error".into()),
                    fetched_at: None,
                },
            );
            view.account_snapshots.insert(
                2,
                CachedAccountUsage {
                    pool: None,
                    billing: None,
                    codex: None,
                    error: Some("Secondary Codex error".into()),
                    fetched_at: None,
                },
            );
            view.selected = 0;
            view.error = Some("Copilot billing error".into());
            cx.notify();
        });
        window.render_frame(cx);
        assert!(
            window.try_find("copilot-usage-codex-stale").is_none(),
            "Copilot account must not show stale Codex fallback"
        );

        view.update(cx, |view, cx| view.select_account(2, cx));
        window.render_frame(cx);
        assert!(
            window.try_find("copilot-usage-codex-stale").is_none(),
            "Secondary Codex account must not show primary Codex fallback"
        );

        view.update(cx, |view, cx| view.select_account(1, cx));
        window.render_frame(cx);
        assert!(
            window.try_find("copilot-usage-codex-stale").is_some(),
            "Primary Codex account should still show stale Codex fallback on error"
        );
    });
}

#[gpui_kit::test]
fn enterprise_reload_preserves_selected_user_by_login_and_clamps_page(
    cx: &mut gpui_kit::TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let metrics_path = temp.path().join("enterprise-metrics.json");
    let mut users: Vec<serde_json::Value> = (0..25)
        .map(|i| {
            serde_json::json!({
                "User": format!("member-{i:02}"),
                "grossQuantity": (100 - i) as f64,
                "grossAmount": 1.0,
                "netAmount": 0.5,
                "topModel": "gpt-4.1"
            })
        })
        .collect();
    std::fs::write(
        &metrics_path,
        serde_json::json!({"Enterprise":"Acme","Organization":"org-a","Users": users}).to_string(),
    )
    .unwrap();

    let config = buddy_core::config::AppConfig::default();
    let (handle, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&config, cx);
            cx.set_global(Settings::new(config.clone()));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            let path = metrics_path.clone();
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let view = UsageView::new(window, cx);
                    view.enterprise.update(cx, |enterprise, cx| {
                        enterprise.set_test_path(&path, window, cx);
                    });
                    view
                })
            })
        }))
        .unwrap();
    let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);

    visual.update(|_, cx| view.update(cx, |view, cx| view.activate(cx)));
    visual.run_until_parked();

    // Select member-01 (index 1) while on page 1.
    visual.update(|_, cx| {
        let enterprise = view.read(cx).enterprise.clone();
        enterprise.update(cx, |ent, _| ent.select_user_for_test(Some(1), 1));
        assert_eq!(enterprise.read(cx).selected_login(), Some("member-01"));
    });

    // Shrink the export to 3 users and promote member-01 to rank 0.
    users.truncate(3);
    users[1]["grossQuantity"] = serde_json::json!(500.0);
    std::fs::write(
        &metrics_path,
        serde_json::json!({"Enterprise":"Acme","Organization":"org-a","Users": users}).to_string(),
    )
    .unwrap();

    visual.update(|_, cx| {
        let enterprise = view.read(cx).enterprise.clone();
        enterprise.update(cx, |ent, cx| ent.refresh(cx));
    });
    visual.run_until_parked();

    visual.update(|_, cx| {
        let ent = view.read(cx).enterprise.read(cx);
        assert_eq!(ent.selected_login(), Some("member-01"));
        assert_eq!(ent.current_page(), 0);
    });
}

#[gpui_kit::test]
fn multi_account_usage_grid_renders_copilot_and_codex_cards_simultaneously(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};

    let mut config = buddy_core::config::AppConfig::default();
    config.github.accounts = vec![
        account("alice", "acme-org", UsageProvider::Copilot),
        account("bob", "beta-org", UsageProvider::Codex),
    ];
    let (handle, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&config, cx);
            cx.set_global(Settings::new(config.clone()));
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| UsageView::new(window, cx))
            })
        }))
        .unwrap();
    let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
    let now = Timestamp::now();
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.config = config.github.clone();
            view.selected = 0;
            view.pool = Some(UsagePool {
                used: 1500,
                allotment: 3900,
                overage_count: 0,
                reset_at: "2027-02-01T00:00:00Z".parse().unwrap(),
            });
            view.billing = Some(BillingSnapshot {
                usage: copilot_usage::ParsedBillingUsage {
                    premium_requests: 1500,
                    gross_cost: 30.0,
                    discount: 15.0,
                    net_cost: 15.0,
                    business_seats: 2.0,
                    seat_plan: "enterprise".into(),
                },
                personal_used: Some(450.0),
                budget_amount: Some(100.0),
                budget_unavailable: false,
                prevent_further_usage: false,
                fetched_at: now,
                year: 2027,
                month: 1,
            });
            view.account_snapshots.insert(
                0,
                CachedAccountUsage {
                    pool: view.pool.clone(),
                    billing: view.billing.clone(),
                    codex: None,
                    error: None,
                    fetched_at: Some(now),
                },
            );
            view.account_snapshots.insert(
                1,
                CachedAccountUsage {
                    pool: None,
                    billing: None,
                    codex: Some(UsageSnapshot {
                        plan_type: Some("pro".into()),
                        windows: vec![codex_usage::UsageWindow {
                            kind: codex_usage::WindowKind::FiveHour,
                            label: "5h window".into(),
                            used_percent: 32.5,
                            remaining_percent: 67.5,
                            projected_percent: 58.0,
                            reset_at: "2027-01-01 23:00 UTC".into(),
                            duration_seconds: 18_000.0,
                            period_start: "2027-01-01 18:00 UTC".into(),
                        }],
                        fetched_at: now.as_millisecond(),
                    }),
                    error: None,
                    fetched_at: Some(now),
                },
            );
            cx.notify();
        });
        window.render_frame(cx);
        // Both Copilot (account 0) and Codex (account 1) cards render simultaneously in the grid.
        assert!(window.try_find("copilot-usage-github-settings").is_some());
        assert!(!window.find_all_by_label("Usage settings").is_empty());
        assert!(!window.find_all_by_label("Selected").is_empty());
        assert!(!window.find_all_by_label("Select").is_empty());
    });
}

#[gpui_kit::test]
fn org_pool_summary_includes_copilot_account_after_same_org_codex_account(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};

    let mut config = buddy_core::config::AppConfig::default();
    // Codex account precedes Copilot account in the same org ("shared-org").
    config.github.accounts = vec![
        account("codex-first", "shared-org", UsageProvider::Codex),
        account("copilot-second", "shared-org", UsageProvider::Copilot),
    ];
    let (handle, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&config, cx);
            cx.set_global(Settings::new(config.clone()));
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| UsageView::new(window, cx))
            })
        }))
        .unwrap();
    let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
    let now = Timestamp::now();
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.config = config.github.clone();
            view.selected = 1;
            let pool = UsagePool {
                used: 900,
                allotment: 3000,
                overage_count: 0,
                reset_at: "2027-02-01T00:00:00Z".parse().unwrap(),
            };
            view.account_snapshots.insert(
                0,
                CachedAccountUsage {
                    pool: None,
                    billing: None,
                    codex: None,
                    error: Some("No Codex login".into()),
                    fetched_at: Some(now),
                },
            );
            view.account_snapshots.insert(
                1,
                CachedAccountUsage {
                    pool: Some(pool.clone()),
                    billing: None,
                    codex: None,
                    error: None,
                    fetched_at: Some(now),
                },
            );
            view.pool = Some(pool);
            cx.notify();
        });
        window.render_frame(cx);
        assert!(
            !window
                .find_all_by_label("Org Pool Summary · 900 / 3000 credits (30%)")
                .is_empty()
        );
    });
}
